use super::UiState;
use super::controls::{
    AUDIO, Glyph, Help, IMAGE, MARKER, MARKER_LINE, PLAYHEAD, STAGE, TITLE, VIDEO, accent, border,
    draw_glyph, faint, fit, muted, panel, panel_raised, sized_icon_button, surface, text_color,
};
use super::edits::ClipRef;
use super::interaction::{DragPayload, Gesture};
use super::state::{ClipDetail, Storyboard};
use super::waveform::WaveformSlice;
use crate::project::Command;
use crate::timeline::TrackKind;
use creamui::core::layout::{Dimension, Style};
use creamui::core::{Modifiers, Painter, Point, Rect, RgbaImage, TextAlign, Widget};
use creamui::fonts::{FontWeight, LayoutSettings, cached_layout, resolve};
use creamui::{Color, WheelInput};
use std::rc::Rc;
use std::sync::Arc;

pub(super) const HEADER_WIDTH: f32 = 184.0;
pub(super) const RULER_HEIGHT: f32 = 28.0;
const LANE_GAP: f32 = 3.0;
/// How close, in pixels, the pointer must be to a marker to pick it.
const MARKER_REACH: f32 = 6.0;
const CLIP_HEADER: f32 = 17.0;

fn paint_keyframe_marker(
    painter: &mut dyn Painter,
    x: f32,
    bounds: Rect,
    easing: crate::timeline::Easing,
) {
    if bounds.width < 10.0 || bounds.height < 10.0 {
        return;
    }
    let x = x.clamp(bounds.x + 5.0, bounds.x + bounds.width - 5.0);
    let y = bounds.y + bounds.height - 10.0;
    if !easing.is_linear() {
        let radius = if easing == crate::timeline::Easing::Hold {
            0.0
        } else {
            5.0
        };
        painter.fill_rect(
            Rect {
                x: x - 5.0,
                y,
                width: 10.0,
                height: 10.0,
            },
            Color::rgb(24, 24, 28),
            radius,
        );
        painter.fill_rect(
            Rect {
                x: x - 4.0,
                y: y + 1.0,
                width: 8.0,
                height: 8.0,
            },
            Color::rgb(255, 232, 145),
            radius.min(4.0),
        );
        return;
    }
    for (row, width) in [2.0, 4.0, 6.0, 8.0, 10.0, 10.0, 8.0, 6.0, 4.0, 2.0]
        .into_iter()
        .enumerate()
    {
        let rect = Rect {
            x: x - width / 2.0,
            y: y + row as f32,
            width,
            height: 1.0,
        };
        painter.fill_rect(rect, Color::rgb(24, 24, 28), 0.0);
        if width > 2.0 {
            painter.fill_rect(
                Rect {
                    x: rect.x + 1.0,
                    width: width - 2.0,
                    ..rect
                },
                Color::rgb(255, 232, 145),
                0.0,
            );
        }
    }
}

fn header_name(value: &str) -> String {
    let face = resolve("system-ui", FontWeight::Bold);
    let fits = |name: &str| {
        cached_layout(&face, name, 12.0, &LayoutSettings::default())
            .lines
            .first()
            .is_none_or(|line| line.width <= HEADER_WIDTH - 100.0)
    };
    let mut name = value.to_owned();
    if fits(&name) {
        return name;
    }
    while name.pop().is_some() {
        let label = format!("{name}…");
        if fits(&label) {
            return label;
        }
    }
    String::new()
}
/// Ctrl+wheel travel, in pixels, per zoom step.
const ZOOM_TRAVEL: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClipLook {
    Video,
    Image,
    Audio,
    Title,
}

impl ClipLook {
    fn color(self) -> Color {
        match self {
            ClipLook::Video => VIDEO,
            ClipLook::Image => IMAGE,
            ClipLook::Audio => AUDIO,
            ClipLook::Title => TITLE,
        }
    }
}

pub(super) struct LaneClip {
    pub effects: Vec<crate::timeline::effects::EffectKind>,
    pub keyframes: Vec<(u64, crate::timeline::Easing)>,
    pub playback: crate::timeline::Playback,
    pub transition_frames: u64,
    pub transition_out_frames: u64,
    pub clip_id: u64,
    pub start: u64,
    pub duration: u64,
    pub speed: f64,
    pub name: String,
    pub look: ClipLook,
    pub images: Option<Storyboard>,
    pub fallback: Option<Arc<RgbaImage>>,
    pub waveform: Option<WaveformSlice>,
    pub volume: f32,
    pub fade_in_frames: u64,
    pub fade_out_frames: u64,
    pub muted: bool,
    pub linked_audio: bool,
}

pub(super) struct Lane {
    pub track_id: u64,
    pub kind: TrackKind,
    pub label: String,
    pub locked: bool,
    pub hidden: bool,
    pub base: bool,
    pub clips: Vec<LaneClip>,
    /// Another track of this kind exists, so this one may be deleted.
    pub removable: bool,
}

struct EffectChip {
    style: creamui::Style,
    state: UiState,
    target: ClipRef,
    kind: crate::timeline::effects::EffectKind,
}

impl Widget for EffectChip {
    fn style(&self) -> creamui::Style {
        self.style.clone()
    }

    fn paint(&self, _: &mut dyn Painter, _: Rect) {}

    fn blocks_pointer(&self) -> bool {
        true
    }

    fn on_click(&self) -> Option<Rc<dyn Fn()>> {
        let Self {
            state,
            target,
            kind,
            ..
        } = self;
        let state = state.clone();
        let (target, kind) = (*target, *kind);
        Some(Rc::new(move || {
            state.select_detail(target, ClipDetail::Effect(kind))
        }))
    }

    fn on_context_menu(&self) -> Option<Rc<dyn Fn(Point)>> {
        let Self {
            state,
            target,
            kind,
            ..
        } = self;
        let state = state.clone();
        let (target, kind) = (*target, *kind);
        Some(Rc::new(move |point| {
            state.open_effect_menu(target, kind, point)
        }))
    }
}

impl LaneClip {
    fn effect_rect(&self, lane: Rect, geometry: &Geometry) -> Option<Rect> {
        let (left, right) = geometry.clipped_span(
            geometry.x(self.start),
            geometry.x(self.start.saturating_add(self.duration)),
        )?;
        let strip = geometry
            .lanes
            .iter()
            .position(|area| *area == lane)
            .map_or(0.0, |i| geometry.strips[i]);
        (right - left >= 14.0).then_some(Rect {
            x: left + 2.0,
            y: lane.y + lane.height - strip - 22.0,
            width: right - left - 4.0,
            height: 19.0,
        })
    }

    fn effect_chips(&self, area: Rect) -> Vec<(crate::timeline::effects::EffectKind, Rect)> {
        let mut x = area.x + 3.0;
        let mut chips = Vec::new();
        for &kind in &self.effects {
            let width = (kind.label().chars().count() as f32 * 5.4 + 14.0)
                .min(area.x + area.width - x - 2.0);
            if width < 18.0 {
                break;
            }
            chips.push((
                kind,
                Rect {
                    x,
                    y: area.y + 2.0,
                    width,
                    height: 15.0,
                },
            ));
            x += width + 3.0;
        }
        chips
    }

    fn transition_marker(&self, lane: Rect, geometry: &Geometry, out: bool) -> Option<Rect> {
        let frames = if out {
            self.transition_out_frames
        } else {
            self.transition_frames
        };
        if frames == 0 {
            return None;
        }
        let x = geometry.x(if out {
            self.start.saturating_add(self.duration)
        } else {
            self.start
        });
        let left = if out { x + 1.0 } else { x - 17.0 };
        let row = geometry.lanes.iter().position(|area| *area == lane)?;
        let band = geometry.transition_lane(row);
        (left >= geometry.left() && left + 16.0 <= geometry.right()).then_some(Rect {
            x: left,
            y: band.y + 2.0,
            width: 16.0,
            height: 14.0,
        })
    }
}

impl Lane {
    pub(super) fn toggle_help(&self) -> [Help; 2] {
        [
            Help::new(if self.locked {
                "Unlock track"
            } else {
                "Lock track"
            })
            .instance(self.track_id),
            Help::new(match (self.kind, self.hidden) {
                (TrackKind::Audio, true) => "Unmute track",
                (TrackKind::Audio, false) => "Mute track",
                (TrackKind::Video, true) => "Show track",
                (TrackKind::Video, false) => "Hide track",
                (TrackKind::Effects, _) => "Effects track",
            })
            .instance(self.track_id),
        ]
    }

    fn linked(&self) -> bool {
        self.clips.iter().any(|clip| clip.linked_audio)
    }
}

/// Share of a video lane given to the attached audio of its clips.
const AUDIO_SHARE: f32 = 0.36;

/// Relative lane height: video lanes with linked audio grow a sub-lane.
pub(super) fn lane_weight(kind: TrackKind, linked: bool) -> f32 {
    match (kind, linked) {
        (TrackKind::Video, true) => 2.0,
        (TrackKind::Video, false) => 1.3,
        (TrackKind::Audio, _) => 1.0,
        (TrackKind::Effects, _) => 1.0,
    }
}

/// The sequence ruler, track headers and clip lanes, painted as one surface
/// so the playhead and gridlines can cross every track.
pub(super) struct TimelineView {
    pub lanes: Vec<Lane>,
    pub start: u64,
    pub span: u64,
    pub end: u64,
    pub fps: (u32, u32),
    pub playhead: u64,
    /// Marker frames in ascending order.
    pub markers: Vec<u64>,
    pub selected: Vec<ClipRef>,
    /// Where a drag would place clips, and whether that drop is allowed.
    pub ghosts: Vec<Ghost>,
    /// Selected clips are being dragged, so they are drawn faded in place.
    pub dragging: bool,
    /// Rubber-band selection rectangle, relative to this widget.
    pub marquee: Option<Rect>,
    /// Vertical scroll of the track lanes, in pixels.
    pub scroll: f32,
    pub state: UiState,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ghost {
    pub track_id: u64,
    pub start: u64,
    pub duration: u64,
    pub valid: bool,
}

/// Lane and time layout shared by painting, hit-testing and drop targeting.
#[derive(Clone)]
pub(super) struct Geometry {
    left: f32,
    width: f32,
    start: u64,
    span: u64,
    top: f32,
    bottom: f32,
    overflow: f32,
    lanes: Vec<Rect>,
    strips: Vec<f32>,
    add_track: Rect,
}

impl Geometry {
    /// Lays out lanes by `weights` below the ruler; when they cannot all fit
    /// at their minimum height the lanes scroll by `scroll` pixels.
    pub(super) fn new(rect: Rect, weights: &[f32], start: u64, span: u64, scroll: f32) -> Self {
        let top = rect.y + RULER_HEIGHT;
        let viewport = (rect.height - RULER_HEIGHT).max(0.0);
        let add_row = 30.0;
        let available = (viewport - LANE_GAP * (weights.len() as f32 + 1.0) - add_row).max(0.0);
        let total: f32 = weights.iter().sum::<f32>().max(1.0);
        let minimum: f32 = weights.iter().map(|weight| weight * 30.0).sum();
        let heights: Vec<f32> = weights
            .iter()
            .map(|weight| {
                if available >= minimum {
                    (available * weight / total).clamp(weight * 30.0, weight * 62.0)
                } else {
                    weight * 30.0
                }
            })
            .collect();
        let content =
            heights.iter().sum::<f32>() + LANE_GAP * (weights.len() as f32 + 1.0) + add_row;
        let overflow = (content - viewport).max(0.0);
        let mut y = top + LANE_GAP - scroll.clamp(0.0, overflow);
        let lanes: Vec<Rect> = heights
            .iter()
            .map(|height| {
                let lane = Rect {
                    x: rect.x,
                    y,
                    width: rect.width,
                    height: *height,
                };
                y += height + LANE_GAP;
                lane
            })
            .collect();
        let strips = weights
            .iter()
            .zip(&lanes)
            .map(|(weight, lane)| {
                if *weight >= 2.0 {
                    (lane.height * AUDIO_SHARE).round()
                } else {
                    0.0
                }
            })
            .collect();
        Self {
            left: rect.x + HEADER_WIDTH,
            width: (rect.width - HEADER_WIDTH).max(1.0),
            start,
            span: span.max(1),
            top,
            bottom: rect.y + rect.height,
            overflow,
            lanes,
            strips,
            add_track: Rect {
                x: rect.x,
                y: y + 2.0,
                width: HEADER_WIDTH - 6.0,
                height: 24.0,
            },
        }
    }

    pub(super) fn left(&self) -> f32 {
        self.left
    }

    pub(super) fn top(&self) -> f32 {
        self.top
    }

    pub(super) fn clip_visible(&self, index: usize, start: u64, duration: u64) -> bool {
        let lane = self.lanes[index];
        lane.y < self.bottom
            && lane.y + lane.height > self.top
            && self
                .clipped_span(self.x(start), self.x(start.saturating_add(duration)))
                .is_some()
    }

    fn clipped_span(&self, left: f32, right: f32) -> Option<(f32, f32)> {
        let left = left.max(self.left);
        let right = right.min(self.right());
        (right - left >= 1.0).then_some((left, right))
    }

    pub(super) fn x(&self, frame: u64) -> f32 {
        let offset = frame as f64 - self.start as f64;
        self.left + (offset * f64::from(self.width) / self.span as f64) as f32
    }

    pub(super) fn frame(&self, x: f32) -> u64 {
        let progress = ((x - self.left) / self.width).clamp(0.0, 1.0);
        self.start
            .saturating_add((f64::from(progress) * self.span as f64).floor() as u64)
    }

    /// The (possibly negative) frame under `x`, without clamping to the view.
    pub(super) fn frame_at(&self, x: f32) -> f64 {
        self.start as f64 + f64::from(x - self.left) * self.span as f64 / f64::from(self.width)
    }

    /// The marker drawn within a few pixels of `x`, if any.
    pub(super) fn marker_near(&self, markers: &[u64], x: f32) -> Option<u64> {
        markers
            .iter()
            .copied()
            .map(|frame| (frame, (self.x(frame) - x).abs()))
            .filter(|&(_, distance)| distance <= MARKER_REACH)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(frame, _)| frame)
    }

    pub(super) fn pixels_per_frame(&self) -> f32 {
        self.width / self.span as f32
    }

    fn right(&self) -> f32 {
        self.left + self.width
    }

    /// The lane under `y`, if any; lanes scrolled under the ruler don't count.
    pub(super) fn lane_at(&self, y: f32) -> Option<usize> {
        if y < self.top || y > self.bottom {
            return None;
        }
        self.lanes
            .iter()
            .position(|lane| y >= lane.y && y < lane.y + lane.height + LANE_GAP)
    }

    /// The lane whose center is closest to `y`.
    pub(super) fn nearest_lane(&self, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
        (0..self.lanes.len())
            .filter(|index| accept(*index))
            .min_by(|a, b| {
                let distance = |index: usize| {
                    let lane = self.lanes[index];
                    (lane.y + lane.height / 2.0 - y).abs()
                };
                distance(*a).total_cmp(&distance(*b))
            })
    }

    #[cfg(test)]
    pub(super) fn lane_rect(&self, row: usize) -> Rect {
        self.lanes[row]
    }

    pub(super) fn in_lanes(&self, point: Point) -> bool {
        point.x <= self.right() && self.lane_at(point.y).is_some()
    }

    pub(super) fn clip_lane_at(&self, point: Point) -> Option<usize> {
        if point.x < self.left
            || point.x >= self.right()
            || point.y < self.top
            || point.y >= self.bottom
        {
            return None;
        }
        self.lanes
            .iter()
            .position(|lane| point.y >= lane.y + 2.0 && point.y < lane.y + lane.height - 2.0)
    }

    pub(super) fn transition_lane(&self, row: usize) -> Rect {
        let lane = self.lanes[row];
        Rect {
            y: lane.y + lane.height - self.strips[row] - 18.0,
            height: 18.0,
            ..lane
        }
    }
}

/// Chooses a labelled ruler interval at least ~84 px wide, in seconds, and
/// how many minor ticks divide it.
fn tick_spacing(pixels_per_second: f64) -> (f64, u32) {
    [
        1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0,
    ]
    .into_iter()
    .find(|seconds| seconds * pixels_per_second >= 84.0)
    .map_or((3600.0, 4), |seconds| {
        (
            seconds,
            if seconds == 1.0 || (seconds as u64).is_multiple_of(5) {
                5
            } else {
                4
            },
        )
    })
}

/// Aligns a thin line to the physical pixel grid so it stays crisp.
fn snap(painter: &dyn Painter, value: f32) -> f32 {
    let scale = painter.scale_factor().max(1.0);
    (value * scale).round() / scale
}

fn ruler_label(seconds: f64) -> String {
    let total = seconds.round() as u64;
    if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, total / 60 % 60, total % 60)
    } else {
        format!("{:02}:{:02}", total / 60, total % 60)
    }
}

type HitLane = (u64, Vec<(u64, u64, u64)>);

fn trim_hit(x: f32, left: f32, right: f32) -> Option<bool> {
    let threshold = 6.0_f32.min((right - left) / 4.0);
    if x >= left && x <= left + threshold {
        Some(true)
    } else if x <= right && x >= right - threshold {
        Some(false)
    } else {
        None
    }
}

/// The clip under `point`: `None` outside the lanes, `Some(None)` on a gap.
fn hit(geometry: &Geometry, lanes: &[HitLane], point: Point) -> Option<Option<ClipRef>> {
    if point.x < geometry.left || point.y < geometry.top {
        return None;
    }
    let ((track_id, clips), _) = lanes
        .iter()
        .zip(&geometry.lanes)
        .find(|(_, rect)| point.y >= rect.y && point.y < rect.y + rect.height)?;
    let frame = geometry.frame(point.x);
    Some(
        clips
            .iter()
            .find(|(_, start, duration)| frame >= *start && frame - start < *duration)
            .map(|(clip_id, _, _)| (*track_id, *clip_id)),
    )
}

/// Clips overlapping `area` (in the geometry's coordinates).
fn clips_in(geometry: &Geometry, lanes: &[HitLane], area: Rect) -> Vec<ClipRef> {
    let (first, last) = (geometry.frame(area.x), geometry.frame(area.x + area.width));
    lanes
        .iter()
        .zip(&geometry.lanes)
        .filter(|(_, lane)| lane.y < area.y + area.height && area.y < lane.y + lane.height)
        .flat_map(|((track_id, clips), _)| {
            clips
                .iter()
                .filter(move |(_, start, duration)| *start <= last && first < start + duration)
                .map(move |(clip_id, _, _)| (*track_id, *clip_id))
        })
        .collect()
}

/// The delete button shown in a track header while it is hovered.
fn header_button(lane: Rect) -> Rect {
    Rect {
        x: lane.x + HEADER_WIDTH - 30.0,
        y: lane.y + 5.0,
        width: 20.0,
        height: 20.0,
    }
}

fn local(rect: Rect) -> Rect {
    Rect {
        x: 0.0,
        y: 0.0,
        ..rect
    }
}

impl TimelineView {
    fn timed_effects(&self) -> Vec<crate::timeline::effects::TimedEffect> {
        let editor = self.state.editor.borrow();
        let draft = self.state.trim_draft.get();
        editor
            .project()
            .timed_effects()
            .iter()
            .map(|effect| {
                if let Some(crate::project::Command::SetTimedEffect {
                    id,
                    effect: Some(draft),
                }) = &draft
                    && *id == effect.id
                {
                    draft.as_ref().clone()
                } else {
                    effect.clone()
                }
            })
            .collect()
    }

    fn paint_effect_lane(&self, painter: &mut dyn Painter, geometry: &Geometry, lane: Rect) {
        let effects = self.timed_effects();
        if effects.is_empty() {
            painter.fill_text(
                Rect {
                    x: geometry.left + 12.0,
                    width: geometry.width - 24.0,
                    ..lane
                },
                "Drag video or sound effects here",
                muted(),
                11.0,
                TextAlign::Start,
            );
        }
        let selected = self.state.selected_timed_effect.get();
        let draw = |painter: &mut dyn Painter, effect: &crate::timeline::effects::TimedEffect| {
            let Some((left, right)) = geometry.clipped_span(
                geometry.x(effect.start_frame),
                geometry.x(effect.start_frame.saturating_add(effect.duration_frames)),
            ) else {
                return;
            };
            let rect = Rect {
                x: left,
                y: lane.y + 3.0,
                width: right - left,
                height: lane.height - 6.0,
            };
            let active = selected == Some(effect.id);
            painter.fill_rect(
                rect,
                TITLE.mix(panel(), if active { 0.45 } else { 0.7 }),
                4.0,
            );
            painter.stroke_rect(
                rect,
                if active { accent() } else { TITLE },
                if active { 2.0 } else { 1.0 },
                4.0,
            );
            painter.fill_text(
                Rect {
                    x: rect.x + 6.0,
                    width: (rect.width - 12.0).max(0.0),
                    ..rect
                },
                &fit(effect.settings.kind().label(), rect.width - 12.0, 10.0),
                text_color(),
                10.0,
                TextAlign::Start,
            );
        };
        for effect in &effects {
            draw(painter, effect);
        }
    }
    fn weights(&self) -> Vec<f32> {
        self.lanes
            .iter()
            .map(|lane| lane_weight(lane.kind, lane.linked()))
            .collect()
    }

    pub(super) fn geometry(&self, rect: Rect) -> Geometry {
        Geometry::new(rect, &self.weights(), self.start, self.span, self.scroll)
    }

    fn hit_lanes(&self) -> Vec<HitLane> {
        self.lanes
            .iter()
            .map(|lane| {
                (
                    lane.track_id,
                    lane.clips
                        .iter()
                        .filter(|_| !lane.locked)
                        .map(|clip| (clip.clip_id, clip.start, clip.duration))
                        .collect(),
                )
            })
            .collect()
    }

    fn paint_ruler(&self, painter: &mut dyn Painter, rect: Rect, geometry: &Geometry) {
        let ruler = Rect {
            x: geometry.left,
            y: rect.y,
            width: geometry.width,
            height: RULER_HEIGHT,
        };
        painter.fill_rect(ruler, panel_raised(), 0.0);
        painter.fill_text(
            Rect {
                x: rect.x + 12.0,
                y: rect.y,
                width: HEADER_WIDTH - 12.0,
                height: RULER_HEIGHT,
            },
            "TRACKS",
            faint(),
            10.0,
            TextAlign::Start,
        );
        let fps = f64::from(self.fps.0) / f64::from(self.fps.1.max(1));
        let pixels_per_second = f64::from(geometry.width) * fps / self.span.max(1) as f64;
        let (major, divisions) = tick_spacing(pixels_per_second);
        let minor = major / f64::from(divisions);
        let first = (self.start as f64 / fps / minor).floor() as u64;
        let last = ((self.start + self.span) as f64 / fps / minor).ceil() as u64;
        let bottom = rect.y + RULER_HEIGHT;
        let lanes_bottom = geometry
            .lanes
            .last()
            .map_or(bottom, |lane| lane.y + lane.height);
        for index in first..=last {
            let seconds = index as f64 * minor;
            let x = snap(painter, geometry.x((seconds * fps).round() as u64));
            if x < geometry.left - 0.5 || x > geometry.right() + 0.5 {
                continue;
            }
            let is_major = index % u64::from(divisions) == 0;
            painter.fill_rect(
                Rect {
                    x,
                    y: bottom - if is_major { 9.0 } else { 4.0 },
                    width: 1.0,
                    height: if is_major { 9.0 } else { 4.0 },
                },
                if is_major { muted() } else { faint() },
                0.0,
            );
            if is_major {
                painter.fill_rect(
                    Rect {
                        x,
                        y: bottom,
                        width: 1.0,
                        height: lanes_bottom - bottom,
                    },
                    Color::rgba(255, 255, 255, 9),
                    0.0,
                );
                if x + 44.0 <= geometry.right() + 4.0 {
                    painter.fill_text(
                        Rect {
                            x: x + 4.0,
                            y: rect.y + 3.0,
                            width: 48.0,
                            height: 14.0,
                        },
                        &ruler_label(seconds),
                        muted(),
                        10.0,
                        TextAlign::Start,
                    );
                }
            }
        }
        painter.fill_rect(
            Rect {
                x: rect.x,
                y: bottom,
                width: rect.width,
                height: 1.0,
            },
            border(),
            0.0,
        );
    }

    fn paint_header(&self, painter: &mut dyn Painter, lane: &Lane, rect: Rect, strip: f32) {
        let color = match lane.kind {
            TrackKind::Video => VIDEO,
            TrackKind::Audio => AUDIO,
            TrackKind::Effects => TITLE,
        };
        let header = Rect {
            width: HEADER_WIDTH - 6.0,
            ..rect
        };
        painter.fill_rect(header, panel_raised(), 5.0);
        painter.fill_rect(
            Rect {
                width: 3.0,
                ..header
            },
            color,
            1.5,
        );
        let picture = Rect {
            height: header.height - strip,
            ..header
        };
        painter.fill_text_font(
            Rect {
                x: header.x + 12.0,
                y: picture.y + 7.0,
                width: HEADER_WIDTH - 100.0,
                height: 15.0,
            },
            &header_name(&lane.label),
            text_color(),
            12.0,
            TextAlign::Start,
            Some("system-ui"),
            true,
            false,
        );
        if lane.kind == TrackKind::Video && picture.height >= 38.0 {
            painter.fill_text(
                Rect {
                    x: header.x + 126.0,
                    y: picture.y + 26.0,
                    width: 46.0,
                    height: 11.0,
                },
                if lane.base { "BASE" } else { "ABOVE" },
                color.mix(muted(), 0.3),
                9.0,
                TextAlign::Start,
            );
        }
        if picture.height >= 38.0 && lane.kind == TrackKind::Audio {
            painter.fill_text(
                Rect {
                    x: header.x + 12.0,
                    y: picture.y + 26.0,
                    width: 58.0,
                    height: 11.0,
                },
                &match lane.clips.len() {
                    0 => "Empty".to_owned(),
                    1 => "1 clip".to_owned(),
                    count => format!("{count} clips"),
                },
                faint(),
                10.0,
                TextAlign::Start,
            );
        }
        if strip > 0.0 {
            let band = Rect {
                y: picture.y + picture.height,
                height: strip,
                ..header
            };
            painter.fill_rect(
                Rect {
                    x: band.x + 6.0,
                    width: band.width - 12.0,
                    height: 1.0,
                    ..band
                },
                surface(),
                0.0,
            );
            painter.fill_rect(
                Rect {
                    width: 3.0,
                    y: band.y + 2.0,
                    height: band.height - 4.0,
                    ..band
                },
                AUDIO,
                1.5,
            );
            let side = (strip - 8.0).clamp(8.0, 13.0);
            draw_glyph(
                painter,
                Glyph::Link,
                Rect {
                    x: band.x + 13.0,
                    y: band.y + (band.height - side) / 2.0,
                    width: side,
                    height: side,
                },
                AUDIO.mix(muted(), 0.3),
            );
            painter.fill_text(
                Rect {
                    x: band.x + 34.0,
                    width: band.width - 40.0,
                    ..band
                },
                "Linked audio",
                AUDIO.mix(muted(), 0.45),
                10.0,
                TextAlign::Start,
            );
        }
        if lane.removable && painter.hovered(header) {
            let button = header_button(rect);
            let on_button = painter.hovered(button);
            if on_button {
                painter.fill_rect(button, surface(), 5.0);
            }
            draw_glyph(
                painter,
                Glyph::Trash,
                Rect {
                    x: button.x + 3.0,
                    y: button.y + 3.0,
                    width: 14.0,
                    height: 14.0,
                },
                if on_button { PLAYHEAD } else { muted() },
            );
        }
    }

    fn paint_add_track(&self, painter: &mut dyn Painter, button: Rect) {
        let hovered = painter.hovered(button);
        painter.fill_rect(
            button,
            if hovered { surface() } else { panel_raised() },
            5.0,
        );
        painter.stroke_rect(button, border(), 1.0, 5.0);
        draw_glyph(
            painter,
            Glyph::Plus,
            Rect {
                x: button.x + 10.0,
                y: button.y + 5.0,
                width: 14.0,
                height: 14.0,
            },
            if hovered { accent() } else { muted() },
        );
        painter.fill_text(
            Rect {
                x: button.x + 30.0,
                width: button.width - 34.0,
                ..button
            },
            "Add track",
            if hovered { text_color() } else { muted() },
            11.0,
            TextAlign::Start,
        );
    }

    fn paint_clip(
        &self,
        painter: &mut dyn Painter,
        clip: &LaneClip,
        lane: Rect,
        geometry: &Geometry,
        selected: bool,
        strip: f32,
    ) {
        let linked = clip.linked_audio && strip > 0.0;
        let x = geometry.x(clip.start);
        let end = geometry.x(clip.start.saturating_add(clip.duration));
        let Some((left, right)) = geometry.clipped_span(x, end) else {
            return;
        };
        let full = Rect {
            x,
            y: lane.y + 2.0,
            width: end - x,
            height: lane.height - strip - if linked { 2.0 } else { 4.0 },
        };
        let body = Rect {
            x: left,
            width: (right - left).max(2.0),
            ..full
        };
        let base = clip.look.color();
        let tone = if clip.muted { 0.8 } else { 0.66 };
        painter.push_clip_rounded(body, 4.0);
        painter.fill_rect(
            body,
            base.mix(panel(), if selected { tone - 0.12 } else { tone }),
            4.0,
        );
        let content = Rect {
            y: body.y + CLIP_HEADER,
            height: (body.height - CLIP_HEADER).max(0.0),
            ..body
        };
        let images = clip
            .images
            .as_deref()
            .filter(|images| !images.is_empty())
            .map(Vec::as_slice)
            .or_else(|| clip.fallback.as_ref().map(std::slice::from_ref));
        match clip.look {
            ClipLook::Video | ClipLook::Image if content.height > 6.0 => {
                if let Some(images) = images {
                    let aspect = images[0].width() as f32 / images[0].height().max(1) as f32;
                    let tile = (content.height * aspect).max(8.0);
                    let first = ((body.x - full.x) / tile).floor().max(0.0) as usize;
                    let mut index = first;
                    loop {
                        let x = snap(painter, full.x + index as f32 * tile);
                        if x >= right {
                            break;
                        }
                        let center = (index as f32 + 0.5) * tile / full.width.max(1.0);
                        let image = &images
                            [((center * images.len() as f32) as usize).min(images.len() - 1)];
                        painter.draw_image(
                            Rect {
                                x,
                                width: tile,
                                ..content
                            },
                            image,
                            None,
                        );
                        if index > first {
                            painter.fill_rect(
                                Rect {
                                    x,
                                    width: 1.0,
                                    ..content
                                },
                                Color::rgba(0, 0, 0, 120),
                                0.0,
                            );
                        }
                        index += 1;
                    }
                }
                if clip.images.as_ref().is_some_and(|images| images.is_empty())
                    && content.width >= 65.0
                    && content.height >= 14.0
                {
                    painter.fill_text(
                        Rect {
                            x: content.x + 5.0,
                            width: content.width - 10.0,
                            ..content
                        },
                        "No preview",
                        muted(),
                        10.0,
                        TextAlign::Start,
                    );
                }
            }
            ClipLook::Audio if content.height > 6.0 => {
                self.paint_clip_audio(painter, clip, full, content, 1.0);
                if clip.muted && content.height >= 16.0 && body.width >= 60.0 {
                    draw_glyph(
                        painter,
                        Glyph::Mute,
                        Rect {
                            x: content.x + 6.0,
                            y: content.y + (content.height - 14.0) / 2.0,
                            width: 14.0,
                            height: 14.0,
                        },
                        text_color(),
                    );
                }
            }
            ClipLook::Title if content.height > 14.0 && body.width >= 24.0 => {
                let side = content.height.min(22.0) - 4.0;
                draw_glyph(
                    painter,
                    Glyph::Title,
                    Rect {
                        x: body.x + 6.0,
                        y: content.y + (content.height - side) / 2.0,
                        width: side,
                        height: side,
                    },
                    base.mix(text_color(), 0.5),
                );
            }
            _ => {}
        }
        for (frame, easing) in &clip.keyframes {
            let x = geometry.x(*frame);
            if x >= left && x < right {
                paint_keyframe_marker(painter, x, content, *easing);
            }
        }
        for (frames, out) in [
            (clip.transition_frames, false),
            (clip.transition_out_frames, true),
        ] {
            if frames == 0 || content.height <= 0.0 {
                continue;
            }
            let frames = frames.min(clip.duration);
            let start = if out {
                geometry.x(clip.start.saturating_add(clip.duration - frames))
            } else {
                full.x
            };
            let end = if out {
                full.x + full.width
            } else {
                geometry.x(clip.start.saturating_add(frames))
            };
            let width = (end - start).max(1.0);
            for x in (start.max(left).floor() as i32)..(end.min(right).ceil() as i32) {
                let progress = ((x as f32 - start) / width).clamp(0.0, 1.0);
                let height = if out { progress } else { 1.0 - progress } * content.height;
                painter.fill_rect(
                    Rect {
                        x: x as f32,
                        y: content.y + content.height - height,
                        width: 1.0,
                        height,
                    },
                    Color::rgba(255, 255, 255, 40),
                    0.0,
                );
            }
            painter.stroke_line(
                Point {
                    x: start,
                    y: content.y + if out { content.height } else { 0.0 },
                },
                Point {
                    x: end,
                    y: content.y + if out { 0.0 } else { content.height },
                },
                Color::rgba(255, 255, 255, 190),
                1.0,
            );
        }
        painter.fill_rect(
            Rect {
                height: CLIP_HEADER.min(body.height),
                ..body
            },
            base.mix(STAGE, if selected { 0.2 } else { 0.42 }),
            0.0,
        );
        let badge = (clip.speed != 1.0).then(|| format!("{}x", clip.speed));
        let badge_width = if badge.is_some() {
            36.0_f32.min((body.width - 12.0).max(0.0))
        } else {
            0.0
        };
        if let Some(badge) = badge
            && badge_width >= 24.0
        {
            let rect = Rect {
                x: body.x + body.width - badge_width - 4.0,
                y: body.y + 2.0,
                width: badge_width,
                height: CLIP_HEADER - 4.0,
            };
            painter.fill_rect(rect, STAGE, 3.0);
            painter.fill_text(rect, &badge, text_color(), 9.0, TextAlign::Center);
        }
        let playback_badge = match clip.playback {
            crate::timeline::Playback::Forward => None,
            crate::timeline::Playback::Reverse => Some(Glyph::Reverse),
            crate::timeline::Playback::Freeze => Some(Glyph::Freeze),
        }
        .filter(|_| body.width >= 28.0);
        if let Some(glyph) = playback_badge {
            draw_glyph(
                painter,
                glyph,
                Rect {
                    x: body.x + 5.0,
                    y: body.y + 2.0,
                    width: 14.0,
                    height: 14.0,
                },
                text_color(),
            );
        }
        let inset = if playback_badge.is_some() { 24.0 } else { 6.0 };
        let label_space = body.width - inset - 6.0 - badge_width;
        let duration = format!(
            "{:.1}s",
            clip.duration as f64 * f64::from(self.fps.1) / f64::from(self.fps.0.max(1))
        );
        let show_duration = label_space >= 120.0;
        painter.fill_text(
            Rect {
                x: body.x + inset,
                y: body.y + 1.0,
                width: label_space.max(0.0),
                height: CLIP_HEADER - 2.0,
            },
            &fit(
                &clip.name,
                label_space - if show_duration { 44.0 } else { 0.0 },
                10.0,
            ),
            text_color(),
            10.0,
            TextAlign::Start,
        );
        if show_duration {
            painter.fill_text(
                Rect {
                    x: body.x + body.width - 50.0 - badge_width,
                    y: body.y + 1.0,
                    width: 44.0,
                    height: CLIP_HEADER - 2.0,
                },
                &duration,
                text_color().mix(base, 0.4),
                10.0,
                TextAlign::End,
            );
        }
        painter.pop_clip();
        let effect_drag = matches!(
            self.state.drag.get().map(|drag| drag.payload),
            Some(DragPayload::Effect(_))
        );
        if (!clip.effects.is_empty() || effect_drag && clip.look != ClipLook::Title)
            && let Some(area) = clip.effect_rect(lane, geometry)
        {
            painter.fill_rect(area, panel(), 3.0);
            if effect_drag {
                painter.stroke_rect(area, accent(), 1.0, 3.0);
            }
            for (kind, chip) in clip.effect_chips(area) {
                let active = self
                    .state
                    .selected_detail
                    .get()
                    .is_some_and(|((_, id), detail)| {
                        id == clip.clip_id && detail == ClipDetail::Effect(kind)
                    });
                painter.fill_rect(chip, if active { accent() } else { surface() }, 3.0);
                painter.fill_text(
                    chip,
                    &fit(kind.label(), chip.width - 8.0, 9.0),
                    text_color(),
                    9.0,
                    TextAlign::Center,
                );
            }
        }
        let outline = if linked {
            let sound = Rect {
                y: body.y + body.height,
                height: strip - 2.0,
                ..body
            };
            self.paint_linked_audio(painter, clip, full, sound, selected);
            Rect {
                height: body.height + sound.height,
                ..body
            }
        } else {
            body
        };
        if clip.playback != crate::timeline::Playback::Freeze
            && (matches!(clip.look, ClipLook::Audio) || linked)
        {
            let sound = if linked {
                Rect {
                    y: body.y + body.height,
                    height: strip - 2.0,
                    ..full
                }
            } else {
                full
            };
            painter.push_clip_rounded(outline, 4.0);
            for (frames, incoming) in [(clip.fade_in_frames, true), (clip.fade_out_frames, false)] {
                let width = full.width * frames as f32 / clip.duration.max(1) as f32;
                if width <= 0.0 {
                    continue;
                }
                let left = if incoming {
                    sound.x
                } else {
                    sound.x + sound.width - width
                };
                let from = left.max(outline.x);
                let until = (left + width).min(outline.x + outline.width);
                for column in 0..(until - from).ceil().max(0.0) as usize {
                    let x = from + column as f32;
                    let progress = ((x - left) / width).clamp(0.0, 1.0);
                    let gain = if incoming { progress } else { 1.0 - progress };
                    let y = sound.y + sound.height * (1.0 - gain);
                    painter.fill_rect(
                        Rect {
                            x,
                            y: sound.y,
                            width: 1.0,
                            height: y - sound.y,
                        },
                        Color::rgba(255, 255, 255, 18),
                        0.0,
                    );
                    painter.fill_rect(
                        Rect {
                            x,
                            y,
                            width: 1.0,
                            height: 1.0,
                        },
                        AUDIO.mix(text_color(), 0.35),
                        0.0,
                    );
                }
            }
            painter.pop_clip();
        }
        painter.stroke_rect(
            outline,
            if selected {
                accent()
            } else {
                base.mix(panel(), 0.3)
            },
            if selected { 2.0 } else { 1.0 },
            4.0,
        );
    }

    fn paint_clip_audio(
        &self,
        painter: &mut dyn Painter,
        clip: &LaneClip,
        full: Rect,
        sound: Rect,
        padding: f32,
    ) {
        if clip.playback == crate::timeline::Playback::Freeze {
            return;
        }
        if let Some(waveform) = &clip.waveform {
            waveform.paint(
                painter,
                full,
                Rect {
                    y: sound.y + padding,
                    height: sound.height - padding * 2.0,
                    ..sound
                },
                clip.volume,
                if clip.muted {
                    AUDIO.mix(panel(), 0.55)
                } else {
                    AUDIO
                },
            );
            return;
        }
        let level = (clip.volume / 2.0).clamp(0.0, 1.0);
        let y = snap(painter, sound.y + (sound.height * (1.0 - level)));
        painter.fill_rect(
            Rect {
                y,
                height: sound.y + sound.height - y,
                ..sound
            },
            AUDIO.mix(panel(), if clip.muted { 0.88 } else { 0.5 }),
            0.0,
        );
        painter.fill_rect(
            Rect {
                y: y - 1.0,
                height: 2.0,
                ..sound
            },
            if clip.muted { muted() } else { AUDIO },
            0.0,
        );
    }

    /// The audio half of a linked clip, drawn under its picture.
    fn paint_linked_audio(
        &self,
        painter: &mut dyn Painter,
        clip: &LaneClip,
        full: Rect,
        sound: Rect,
        selected: bool,
    ) {
        painter.push_clip_rounded(sound, 4.0);
        if clip.playback == crate::timeline::Playback::Freeze {
            painter.fill_rect(sound, panel(), 0.0);
            painter.pop_clip();
            return;
        }
        let tone = if clip.muted {
            0.82
        } else if selected {
            0.56
        } else {
            0.66
        };
        painter.fill_rect(sound, AUDIO.mix(panel(), tone), 0.0);
        self.paint_clip_audio(painter, clip, full, sound, 2.0);
        painter.fill_rect(
            Rect {
                height: 1.0,
                ..sound
            },
            Color::rgba(0, 0, 0, 120),
            0.0,
        );
        if sound.width >= 30.0 && sound.height >= 10.0 {
            let side = (sound.height - 6.0).min(12.0);
            draw_glyph(
                painter,
                if clip.muted { Glyph::Mute } else { Glyph::Link },
                Rect {
                    x: sound.x + 5.0,
                    y: sound.y + (sound.height - side) / 2.0,
                    width: side,
                    height: side,
                },
                text_color().mix(AUDIO, 0.3),
            );
        }
        painter.pop_clip();
    }

    fn paint_ghosts(&self, painter: &mut dyn Painter, geometry: &Geometry) {
        for ghost in &self.ghosts {
            let Some(lane) = self
                .lanes
                .iter()
                .position(|lane| lane.track_id == ghost.track_id)
                .map(|index| geometry.lanes[index])
            else {
                continue;
            };
            let x = geometry.x(ghost.start).max(geometry.left);
            let right = geometry
                .x(ghost.start.saturating_add(ghost.duration))
                .min(geometry.right());
            if right <= x {
                continue;
            }
            let color = if ghost.valid { accent() } else { PLAYHEAD };
            let body = Rect {
                x,
                y: lane.y + 2.0,
                width: right - x,
                height: lane.height - 4.0,
            };
            painter.fill_rect(body, Color::rgba(color.r, color.g, color.b, 46), 4.0);
            painter.stroke_rect(body, color, 2.0, 4.0);
        }
        if let Some(ghost) = self.ghosts.iter().min_by_key(|ghost| ghost.start)
            && ghost.start >= self.start
            && let Some(first) = geometry.lanes.first()
            && let Some(last) = geometry.lanes.last()
        {
            let x = snap(painter, geometry.x(ghost.start));
            painter.fill_rect(
                Rect {
                    x,
                    y: first.y,
                    width: 1.0,
                    height: last.y + last.height - first.y,
                },
                Color::rgba(255, 255, 255, 90),
                0.0,
            );
        }
    }

    fn paint_markers(&self, painter: &mut dyn Painter, rect: Rect, geometry: &Geometry) {
        let ruler_bottom = rect.y + RULER_HEIGHT;
        let bottom = geometry
            .lanes
            .last()
            .map_or(ruler_bottom, |lane| lane.y + lane.height);
        let end = self.start.saturating_add(self.span);
        for (index, &frame) in self.markers.iter().enumerate() {
            if frame < self.start || frame >= end {
                continue;
            }
            let x = snap(painter, geometry.x(frame));
            painter.fill_rect(
                Rect {
                    x,
                    y: ruler_bottom,
                    width: 1.0,
                    height: bottom - ruler_bottom,
                },
                MARKER_LINE,
                0.0,
            );
            painter.fill_rect(
                Rect {
                    x,
                    y: rect.y + 16.0,
                    width: 1.0,
                    height: RULER_HEIGHT - 16.0,
                },
                MARKER,
                0.0,
            );
            painter.fill_rect(
                Rect {
                    x: x - 4.0,
                    y: rect.y + 15.0,
                    width: 8.0,
                    height: 8.0,
                },
                MARKER,
                2.0,
            );
            if x + 22.0 <= geometry.right() {
                painter.fill_text(
                    Rect {
                        x: x + 6.0,
                        y: rect.y + 14.0,
                        width: 20.0,
                        height: 12.0,
                    },
                    &(index + 1).to_string(),
                    MARKER,
                    9.0,
                    TextAlign::Start,
                );
            }
        }
    }

    fn paint_playhead(&self, painter: &mut dyn Painter, rect: Rect, geometry: &Geometry) {
        if self.playhead < self.start || self.playhead >= self.start.saturating_add(self.span) {
            return;
        }
        let x = snap(painter, geometry.x(self.playhead));
        let bottom = geometry
            .lanes
            .last()
            .map_or(rect.y + rect.height, |lane| lane.y + lane.height);
        painter.fill_rect(
            Rect {
                x: x - 1.0,
                y: rect.y + 12.0,
                width: 2.0,
                height: bottom - rect.y - 12.0,
            },
            PLAYHEAD,
            0.0,
        );
        painter.fill_rect(
            Rect {
                x: x - 6.0,
                y: rect.y + 2.0,
                width: 12.0,
                height: 12.0,
            },
            PLAYHEAD,
            2.5,
        );
        let step = 1.0 / painter.scale_factor().max(1.0);
        let mut y = 0.0;
        while y < 6.0 {
            let half = 6.0 - y;
            painter.fill_rect(
                Rect {
                    x: x - half,
                    y: rect.y + 14.0 + y,
                    width: half * 2.0,
                    height: step,
                },
                PLAYHEAD,
                0.0,
            );
            y += step;
        }
    }
}

impl Widget for TimelineView {
    fn children(&mut self) -> Vec<creamui::core::BoxedWidget> {
        let rect = self.state.timeline_rect.get();
        let geometry = self.geometry(local(rect));
        let mut children: Vec<creamui::core::BoxedWidget> = Vec::new();
        for (lane, area) in self.lanes.iter().zip(&geometry.lanes) {
            for clip in &lane.clips {
                if let Some(strip) = clip.effect_rect(*area, &geometry) {
                    for (kind, chip) in clip.effect_chips(strip) {
                        if chip.y < RULER_HEIGHT || chip.y + chip.height > rect.height {
                            continue;
                        }
                        children.push(Box::new(EffectChip {
                            style: super::controls::Layer::at(
                                chip.x,
                                chip.y,
                                chip.width,
                                chip.height,
                            ),
                            state: self.state.clone(),
                            target: (lane.track_id, clip.clip_id),
                            kind,
                        }));
                    }
                }
                for out in [false, true] {
                    if let Some(marker) = clip.transition_marker(*area, &geometry, out) {
                        if marker.y < RULER_HEIGHT || marker.y + marker.height > rect.height {
                            continue;
                        }
                        let state = self.state.clone();
                        let target = (lane.track_id, clip.clip_id);
                        children.push(Box::new(super::controls::Layer {
                            style: super::controls::Layer::at(
                                marker.x,
                                marker.y,
                                marker.width,
                                marker.height,
                            ),
                            on_click: Some(Rc::new(move || {
                                state.select_detail(target, ClipDetail::Transition(out))
                            })),
                            children: Vec::new(),
                        }));
                    }
                }
            }
            if lane.kind == TrackKind::Effects
                || area.y < RULER_HEIGHT
                || area.y + 27.0 > rect.height
            {
                continue;
            }
            let id = lane.track_id;
            let locked = lane.locked;
            let hidden = lane.hidden;
            let audio = lane.kind == TrackKind::Audio;
            let [lock_help, visibility_help] = lane.toggle_help();
            let lock = sized_icon_button(
                Glyph::Lock,
                lock_help,
                22.0,
                true,
                locked,
                &self.state,
                move |state| {
                    state.edit(crate::project::edit::Command::SetTrackLocked {
                        track_id: id,
                        locked: !locked,
                    });
                },
            );
            let visibility = sized_icon_button(
                if audio {
                    if hidden { Glyph::Mute } else { Glyph::Volume }
                } else if hidden {
                    Glyph::EyeOff
                } else {
                    Glyph::Eye
                },
                visibility_help,
                22.0,
                true,
                hidden,
                &self.state,
                move |state| {
                    state.edit(crate::project::edit::Command::SetTrackHidden {
                        track_id: id,
                        hidden: !hidden,
                    });
                },
            );
            children.push(Box::new(super::controls::Layer {
                style: super::controls::Layer::at(100.0, area.y + 5.0, 50.0, 22.0),
                on_click: None,
                children: vec![Box::new(
                    creamui::widgets::layout::Flex::row()
                        .gap(4.0)
                        .child(lock)
                        .child(visibility),
                )],
            }));
        }
        children
    }

    fn on_double_click_at(&self) -> Option<Rc<dyn Fn(Point)>> {
        let state = self.state.clone();
        let weights = self.weights();
        let ids: Vec<_> = self.lanes.iter().map(|lane| lane.track_id).collect();
        let (start, span, scroll) = (self.start, self.span, self.scroll);
        Some(Rc::new(move |point| {
            let rect = state.timeline_rect.get();
            let geometry = Geometry::new(local(rect), &weights, start, span, scroll);
            if (12.0..HEADER_WIDTH - 100.0).contains(&point.x)
                && let Some(index) = geometry.lane_at(point.y)
                && point.y < geometry.lanes[index].y + 25.0
            {
                state.begin_track_rename(ids[index]);
            }
        }))
    }

    fn style(&self) -> creamui::Style {
        Style {
            size: creamui::core::layout::Size {
                width: Dimension::Percent(1.0),
                height: Dimension::Percent(1.0),
            },
            flex_grow: 1.0,
            min_size: creamui::core::layout::Size {
                width: Dimension::Length(0.0),
                height: Dimension::Length(0.0),
            },
            ..Default::default()
        }
        .into()
    }

    fn paint(&self, painter: &mut dyn Painter, rect: Rect) {
        let geometry = self.geometry(rect);
        painter.push_clip(rect);
        for (lane, lane_rect) in self.lanes.iter().zip(&geometry.lanes) {
            painter.fill_rect(
                Rect {
                    x: geometry.left,
                    width: geometry.width,
                    ..*lane_rect
                },
                if lane.kind == TrackKind::Video {
                    Color::rgb(17, 19, 24)
                } else {
                    Color::rgb(15, 18, 20)
                },
                3.0,
            );
        }
        let end_x = geometry.x(self.end).max(geometry.left);
        if end_x < geometry.right()
            && let (Some(first), Some(last)) = (geometry.lanes.first(), geometry.lanes.last())
        {
            painter.fill_rect(
                Rect {
                    x: end_x,
                    y: first.y,
                    width: geometry.right() - end_x,
                    height: last.y + last.height - first.y,
                },
                Color::rgba(0, 0, 0, 70),
                0.0,
            );
        }
        self.paint_ruler(painter, rect, &geometry);
        painter.push_clip(Rect {
            y: geometry.top,
            height: (geometry.bottom - geometry.top).max(0.0),
            ..rect
        });
        for ((lane, lane_rect), strip) in
            self.lanes.iter().zip(&geometry.lanes).zip(&geometry.strips)
        {
            let strip = *strip;
            if strip > 0.0 {
                painter.fill_rect(
                    Rect {
                        x: geometry.left,
                        y: lane_rect.y + lane_rect.height - strip,
                        width: geometry.width,
                        height: strip,
                    },
                    Color::rgb(14, 19, 18),
                    0.0,
                );
            }
            self.paint_header(painter, lane, *lane_rect, strip);
            if lane.kind == TrackKind::Effects {
                self.paint_effect_lane(painter, &geometry, *lane_rect);
                continue;
            }
            if lane.clips.is_empty() && lane_rect.height >= 20.0 {
                painter.fill_text(
                    Rect {
                        x: geometry.left + 12.0,
                        width: geometry.width - 24.0,
                        ..*lane_rect
                    },
                    if lane.kind == TrackKind::Video {
                        "Add video, stills or titles"
                    } else {
                        "Audio from sources lands here"
                    },
                    Color::rgb(58, 64, 74),
                    11.0,
                    TextAlign::Start,
                );
            }
            for clip in &lane.clips {
                let selected = self.selected.contains(&(lane.track_id, clip.clip_id));
                self.paint_clip(painter, clip, *lane_rect, &geometry, selected, strip);
                if selected && self.dragging {
                    let x = geometry.x(clip.start).max(geometry.left);
                    let right = geometry
                        .x(clip.start.saturating_add(clip.duration))
                        .min(geometry.right());
                    if right > x {
                        painter.fill_rect(
                            Rect {
                                x,
                                y: lane_rect.y + 2.0,
                                width: right - x,
                                height: lane_rect.height - 4.0,
                            },
                            Color::rgba(10, 12, 15, 160),
                            4.0,
                        );
                    }
                }
            }
            if lane.kind == TrackKind::Video {
                let row = geometry
                    .lanes
                    .iter()
                    .position(|area| area == lane_rect)
                    .unwrap();
                let band = geometry.transition_lane(row);
                let area = Rect {
                    x: geometry.left,
                    width: geometry.width,
                    ..band
                };
                painter.fill_rect(area, Color::rgba(17, 19, 25, 210), 0.0);
                painter.fill_rect(
                    Rect {
                        height: 1.0,
                        ..area
                    },
                    TITLE.mix(panel(), 0.5),
                    0.0,
                );
                painter.fill_text(
                    Rect {
                        x: band.x + 12.0,
                        width: HEADER_WIDTH - 22.0,
                        ..band
                    },
                    "Transitions",
                    TITLE.mix(muted(), 0.35),
                    9.0,
                    TextAlign::Start,
                );
                for clip in &lane.clips {
                    for out in [false, true] {
                        if let Some(marker) = clip.transition_marker(*lane_rect, &geometry, out) {
                            let active = self.state.selected_detail.get()
                                == Some((
                                    (lane.track_id, clip.clip_id),
                                    ClipDetail::Transition(out),
                                ));
                            painter.fill_rect(marker, if active { accent() } else { STAGE }, 3.0);
                            painter.fill_text(
                                marker,
                                if out { "↗" } else { "↘" },
                                text_color(),
                                10.0,
                                TextAlign::Center,
                            );
                        }
                    }
                }
            }
            if lane.hidden || lane.locked {
                painter.fill_rect(
                    Rect {
                        x: geometry.left,
                        width: geometry.width,
                        ..*lane_rect
                    },
                    Color::rgba(10, 12, 15, 110),
                    3.0,
                );
                if lane.locked {
                    let mut x = geometry.left;
                    while x < geometry.right() {
                        painter.fill_rect(
                            Rect {
                                x,
                                y: lane_rect.y + lane_rect.height - 3.0,
                                width: 8.0,
                                height: 2.0,
                            },
                            Color::rgba(180, 190, 200, 35),
                            0.0,
                        );
                        x += 16.0;
                    }
                }
            }
        }
        if geometry.add_track.y < geometry.bottom {
            self.paint_add_track(painter, geometry.add_track);
        }
        if geometry.overflow > 0.0 {
            let track = geometry.bottom - geometry.top - 4.0;
            let content = track + geometry.overflow;
            let thumb = (track * track / content).max(18.0);
            let offset =
                self.scroll.clamp(0.0, geometry.overflow) / geometry.overflow * (track - thumb);
            painter.fill_rect(
                Rect {
                    x: geometry.left - 5.0,
                    y: geometry.top + 2.0 + offset,
                    width: 3.0,
                    height: thumb,
                },
                surface(),
                1.5,
            );
        }
        self.paint_ghosts(painter, &geometry);
        if let Some(marquee) = self.marquee {
            let area = Rect {
                x: rect.x + marquee.x,
                y: rect.y + marquee.y,
                ..marquee
            };
            painter.fill_rect(area, Color::rgba(92, 208, 190, 28), 2.0);
            painter.stroke_rect(area, accent(), 1.0, 2.0);
        }
        painter.pop_clip();
        self.paint_markers(painter, rect, &geometry);
        self.paint_playhead(painter, rect, &geometry);
        painter.fill_rect(
            Rect {
                x: snap(painter, geometry.left) - 1.0,
                y: rect.y,
                width: 1.0,
                height: rect.height,
            },
            surface(),
            0.0,
        );
        painter.pop_clip();
    }

    fn reports_layout(&self) -> bool {
        true
    }

    fn on_layout(&self, rect: Rect) -> bool {
        if self.state.timeline_rect.replace(rect) != rect {
            self.state.queue_storyboards();
            return true;
        }
        false
    }

    fn on_pointer_move(&self) -> Option<Rc<dyn Fn(Point, Modifiers)>> {
        let state = self.state.clone();
        let weights = self.weights();
        let lanes = self.hit_lanes();
        let (start, span, scroll) = (self.start, self.span, self.scroll);
        Some(Rc::new(move |position, modifiers| {
            state.modifiers.set(modifiers);
            let rect = state.timeline_rect.get();
            let geometry = Geometry::new(local(rect), &weights, start, span, scroll);
            let edge = hit(&geometry, &lanes, position)
                .flatten()
                .and_then(|clip| {
                    lanes
                        .iter()
                        .find(|lane| lane.0 == clip.0)
                        .and_then(|lane| lane.1.iter().find(|item| item.0 == clip.1))
                })
                .and_then(|item| {
                    trim_hit(position.x, geometry.x(item.1), geometry.x(item.1 + item.2))
                });
            if state.trim_hover.peek() != edge.is_some() {
                state.trim_hover.set(edge.is_some());
            }
        }))
    }

    fn cursor_icon(&self) -> Option<creamui::core::CursorIcon> {
        if self.state.trim_hover.get()
            || matches!(*self.state.gesture.borrow(), Gesture::Trim { .. })
        {
            Some(creamui::core::CursorIcon::ResizeHorizontal)
        } else {
            None
        }
    }

    fn on_drag_start(&self) -> Option<Rc<dyn Fn(Point, Rect)>> {
        let state = self.state.clone();
        let weights = self.weights();
        let lanes = self.hit_lanes();
        let removable: Vec<_> = self
            .lanes
            .iter()
            .map(|lane| (lane.track_id, lane.removable))
            .collect();
        let (start, span, scroll) = (self.start, self.span, self.scroll);
        Some(Rc::new(move |position, rect| {
            let geometry = Geometry::new(local(rect), &weights, start, span, scroll);
            if position.x < geometry.left {
                *state.gesture.borrow_mut() = Gesture::Idle;
                if geometry.add_track.contains(position) {
                    state.open_tracks_menu();
                } else if let Some(index) = geometry.lane_at(position.y)
                    && removable[index].1
                    && header_button(geometry.lanes[index]).contains(position)
                {
                    state.remove_track(removable[index].0);
                }
                return;
            }
            state.timeline_monitor_switch.set(Some(false));
            if let Some(row) = geometry.clip_lane_at(position)
                && removable[row].0 == crate::timeline::EFFECTS_TRACK_ID
            {
                let frame = geometry.frame_at(position.x);
                let effect = state
                    .editor
                    .borrow()
                    .project()
                    .timed_effects()
                    .iter()
                    .rev()
                    .find(|effect| {
                        frame >= effect.start_frame as f64
                            && frame
                                < effect.start_frame.saturating_add(effect.duration_frames) as f64
                    })
                    .map(|effect| (effect.id, effect.start_frame, effect.duration_frames));
                let gesture = if let Some((id, start, duration)) = effect {
                    state.select_timed_effect(id);
                    Gesture::TimedEffect {
                        id,
                        press_frame: geometry.frame(position.x),
                        edge: trim_hit(position.x, geometry.x(start), geometry.x(start + duration)),
                    }
                } else {
                    state.select_clip(None);
                    Gesture::Idle
                };
                *state.gesture.borrow_mut() = gesture;
                return;
            }
            let window = Point {
                x: rect.x + position.x,
                y: rect.y + position.y,
            };
            let gesture = if position.x < geometry.left {
                Gesture::Idle
            } else if position.y < RULER_HEIGHT {
                Gesture::Scrub
            } else {
                match hit(&geometry, &lanes, position) {
                    Some(Some(clip)) => {
                        let modifiers = state.modifiers.get();
                        if modifiers.ctrl {
                            state.toggle_clip(clip);
                        } else if modifiers.shift {
                            state.extend_selection(clip);
                        } else if state.selected.peek().contains(&clip) {
                            let mut selection = state.selected.peek();
                            selection.retain(|item| *item != clip);
                            selection.push(clip);
                            state.select_clips(selection);
                        } else {
                            state.select_clip(Some(clip));
                        }
                        if state.selected.peek().contains(&clip) {
                            let edge = lanes
                                .iter()
                                .find(|lane| lane.0 == clip.0)
                                .and_then(|lane| lane.1.iter().find(|item| item.0 == clip.1))
                                .and_then(|item| {
                                    trim_hit(
                                        position.x,
                                        geometry.x(item.1),
                                        geometry.x(item.1 + item.2),
                                    )
                                });
                            if let Some(left) = edge {
                                *state.gesture.borrow_mut() = Gesture::Trim { anchor: clip, left };
                                return;
                            }
                            Gesture::Clip {
                                anchor: clip,
                                grab: geometry.frame_at(position.x),
                                origin: window,
                                click: (!modifiers.ctrl && !modifiers.shift)
                                    .then(|| geometry.frame(position.x)),
                            }
                        } else {
                            Gesture::Idle
                        }
                    }
                    Some(None) => {
                        let modifiers = state.modifiers.get();
                        Gesture::Marquee {
                            origin: position,
                            base: if modifiers.ctrl || modifiers.shift {
                                state.selected.peek()
                            } else {
                                Vec::new()
                            },
                            frame: geometry.frame(position.x),
                        }
                    }
                    None => Gesture::Idle,
                }
            };
            *state.gesture.borrow_mut() = gesture;
        }))
    }

    fn on_drag(&self) -> Option<Rc<dyn Fn(Point, Rect)>> {
        let state = self.state.clone();
        let weights = self.weights();
        let lanes = self.hit_lanes();
        let markers = self.markers.clone();
        let (start, span, end, scroll) = (self.start, self.span, self.end, self.scroll);
        Some(Rc::new(move |position, rect| {
            let geometry = Geometry::new(local(rect), &weights, start, span, scroll);
            let gesture = state.gesture.borrow().clone();
            match gesture {
                Gesture::TimedEffect {
                    id,
                    press_frame,
                    edge,
                } => {
                    let effect = state
                        .editor
                        .borrow()
                        .project()
                        .timed_effects()
                        .iter()
                        .find(|effect| effect.id == id)
                        .cloned();
                    let Some(mut effect) = effect else { return };
                    let previous = (effect.start_frame, effect.duration_frames);
                    let frame = geometry.frame(position.x);
                    let moved = |boundary: u64| {
                        boundary
                            .saturating_add(frame.saturating_sub(press_frame))
                            .saturating_sub(press_frame.saturating_sub(frame))
                    };
                    let end = effect.start_frame + effect.duration_frames;
                    match edge {
                        Some(true) => {
                            effect.start_frame = moved(effect.start_frame).min(end - 1);
                            effect.duration_frames = end - effect.start_frame;
                        }
                        Some(false) => {
                            effect.duration_frames =
                                moved(end).saturating_sub(effect.start_frame).max(1)
                        }
                        None => {
                            effect.start_frame =
                                moved(effect.start_frame).min(u64::MAX - effect.duration_frames)
                        }
                    }
                    state.trim_draft.set(
                        (previous != (effect.start_frame, effect.duration_frames)).then(|| {
                            crate::project::Command::SetTimedEffect {
                                id,
                                effect: Some(Box::new(effect)),
                            }
                        }),
                    );
                }
                Gesture::Trim { anchor, left } => {
                    let editor = state.editor.borrow();
                    let frame = geometry.frame(position.x);
                    let tolerance = (geometry.frame_at(position.x + 8.0)
                        - geometry.frame_at(position.x))
                    .ceil() as i64;
                    let adjustment = super::edits::snap(
                        editor.project(),
                        &[anchor],
                        &[frame as i64],
                        state.program.position.peek(),
                        tolerance,
                    );
                    let draft = crate::project::edit::trim_edge(
                        editor.project(),
                        anchor.0,
                        anchor.1,
                        left,
                        frame.saturating_add_signed(adjustment),
                    );
                    state.trim_draft.set(draft.filter(|command| {
                        let Command::Trim {
                            start_frame,
                            source_start_frame,
                            duration_frames,
                            ..
                        } = command
                        else {
                            return false;
                        };
                        editor
                            .project()
                            .tracks()
                            .iter()
                            .find(|track| track.id == anchor.0)
                            .and_then(|track| track.clips.iter().find(|clip| clip.id == anchor.1))
                            .is_some_and(|clip| {
                                (
                                    clip.start_frame,
                                    clip.source_start_frame,
                                    clip.duration_frames,
                                ) != (*start_frame, *source_start_frame, *duration_frames)
                            })
                    }));
                }
                Gesture::Scrub if end > 0 => {
                    let frame = geometry
                        .marker_near(&markers, position.x)
                        .unwrap_or_else(|| geometry.frame(position.x))
                        .min(end - 1);
                    if state.program.position.peek() != frame {
                        state.seek(frame);
                    }
                }
                Gesture::Clip { .. } => {
                    state.drag_pointer(Point {
                        x: rect.x + position.x,
                        y: rect.y + position.y,
                    });
                    if state.drag.peek().is_some() {
                        if position.x > rect.width - 24.0 {
                            state.scroll_timeline(1);
                        } else if position.x < geometry.left + 24.0 {
                            state.scroll_timeline(-1);
                        }
                    }
                }
                Gesture::Marquee { origin, base, .. } => {
                    if state.marquee.peek().is_none()
                        && (position.x - origin.x).hypot(position.y - origin.y) < 4.0
                    {
                        return;
                    }
                    let x = origin.x.min(position.x).max(geometry.left);
                    let y = origin.y.min(position.y).max(RULER_HEIGHT);
                    let area = Rect {
                        x,
                        y,
                        width: (origin.x.max(position.x).min(rect.width) - x).max(0.0),
                        height: (origin.y.max(position.y).min(rect.height) - y).max(0.0),
                    };
                    state.marquee.set(Some(area));
                    let mut selection = base;
                    selection.extend(clips_in(&geometry, &lanes, area));
                    state.select_clips(selection);
                }
                _ => {}
            }
        }))
    }

    fn on_drag_end(&self) -> Option<Rc<dyn Fn()>> {
        let state = self.state.clone();
        Some(Rc::new(move || {
            let gesture = std::mem::take(&mut *state.gesture.borrow_mut());
            match gesture {
                Gesture::Trim { .. } | Gesture::TimedEffect { .. } => {
                    if let Some(command) = state.trim_draft.peek() {
                        state.edit(command);
                    }
                    state.trim_draft.set(None);
                }
                Gesture::Clip { click, .. } => {
                    if state.drag.peek().is_some() {
                        state.finish_drag();
                    } else if let Some(frame) = click {
                        state.seek(frame);
                    }
                }
                Gesture::Marquee { base, frame, .. } => {
                    if state.marquee.peek().is_some() {
                        state.marquee.set(None);
                    } else if base.is_empty() {
                        state.select_clip(None);
                        state.seek(frame);
                    }
                }
                _ => {}
            }
            if state.timeline_monitor_switch.take() == Some(true) {
                state.show_monitor(super::state::PlaybackMonitor::Program);
            }
        }))
    }

    fn on_context_menu(&self) -> Option<Rc<dyn Fn(Point)>> {
        let state = self.state.clone();
        Some(Rc::new(move |point| state.open_timeline_menu(point)))
    }

    fn on_wheel(&self) -> Option<Rc<dyn Fn(WheelInput)>> {
        let state = self.state.clone();
        let weights = self.weights();
        let (start, span, scroll) = (self.start, self.span, self.scroll);
        Some(Rc::new(move |input| {
            let geometry = Geometry::new(state.timeline_rect.get(), &weights, start, span, scroll);
            if input.modifiers.ctrl {
                let travel = state.zoom_travel.get() + input.delta.y + input.delta.x;
                if travel.abs() < ZOOM_TRAVEL {
                    state.zoom_travel.set(travel);
                    return;
                }
                state.zoom_travel.set(0.0);
                let pointer = state.pointer.get();
                let fraction =
                    f64::from((pointer.x - geometry.left) / geometry.width).clamp(0.0, 1.0);
                let anchor = geometry.frame_at(pointer.x).max(0.0).round() as u64;
                let zoom = state.timeline_zoom.peek();
                state.zoom_timeline_around(
                    if travel > 0.0 {
                        zoom + 1
                    } else {
                        zoom.saturating_sub(1)
                    },
                    anchor,
                    fraction,
                );
                return;
            }
            let (mut horizontal, mut vertical) = (input.delta.x, input.delta.y);
            if input.modifiers.shift && horizontal == 0.0 {
                (horizontal, vertical) = (vertical, 0.0);
            }
            if vertical != 0.0 && geometry.overflow > 0.0 {
                state
                    .track_scroll
                    .set((scroll + vertical).clamp(0.0, geometry.overflow));
                state.queue_storyboards();
            }
            if horizontal != 0.0 {
                let frames = f64::from(horizontal / geometry.pixels_per_frame());
                let frames = if frames.abs() < 1.0 {
                    frames.signum()
                } else {
                    frames.round()
                };
                state.scroll_timeline_frames(frames as i64);
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MarkerPainter(Vec<(Rect, Color)>);

    impl Painter for MarkerPainter {
        fn fill_rect(&mut self, rect: Rect, color: Color, _: f32) {
            self.0.push((rect, color));
        }

        fn stroke_rect(&mut self, _: Rect, _: Color, _: f32, _: f32) {}

        fn fill_text(&mut self, _: Rect, _: &str, _: Color, _: f32, _: TextAlign) {}
    }

    #[test]
    fn filled_keyframe_markers_have_contrasting_outline_and_stay_inside_clip() {
        let bounds = Rect {
            x: 20.0,
            y: 30.0,
            width: 100.0,
            height: 20.0,
        };
        for easing in [
            crate::timeline::Easing::Hold,
            crate::timeline::Easing::EASE_IN_OUT,
        ] {
            let mut painter = MarkerPainter::default();
            paint_keyframe_marker(&mut painter, 20.0, bounds, easing);
            assert_eq!(painter.0.len(), 2);
            assert_eq!(painter.0[0].1, Color::rgb(24, 24, 28));
            assert_eq!(painter.0[1].1, Color::rgb(255, 232, 145));
        }
        for x in [20.0, 70.0, 119.0] {
            let mut painter = MarkerPainter::default();
            paint_keyframe_marker(&mut painter, x, bounds, crate::timeline::Easing::Linear);
            assert_eq!(painter.0.len(), 18);
            assert_eq!(
                painter
                    .0
                    .iter()
                    .filter(|(_, color)| *color == Color::rgb(255, 232, 145))
                    .count(),
                8
            );
            for (rect, _) in painter.0 {
                assert!(rect.x >= bounds.x && rect.x + rect.width <= bounds.x + bounds.width);
                assert!(rect.y >= bounds.y && rect.y + rect.height <= bounds.y + bounds.height);
            }
        }
        for (width, height) in [(0.0, 20.0), (9.0, 20.0), (100.0, 9.0)] {
            let mut painter = MarkerPainter::default();
            paint_keyframe_marker(
                &mut painter,
                20.0,
                Rect {
                    width,
                    height,
                    ..bounds
                },
                crate::timeline::Easing::Linear,
            );
            assert!(painter.0.is_empty());
        }
    }

    #[test]
    fn storyboard_visibility_excludes_subpixel_clips_and_hidden_lanes() {
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: HEADER_WIDTH + 100.0,
            height: 62.0,
        };
        let geometry = Geometry::new(rect, &[1.0, 1.0], 100, 1000, 0.0);
        assert!(!geometry.clip_visible(0, 100, 9));
        assert!(!geometry.clip_visible(0, 80, 25));
        assert!(geometry.clip_visible(0, 90, 30));
        assert!(!geometry.clip_visible(1, 100, 20));

        let scrolled = Geometry::new(rect, &[1.0, 1.0], 100, 1000, 35.0);
        assert!(!scrolled.clip_visible(0, 100, 20));
        assert!(scrolled.clip_visible(1, 100, 20));
    }

    #[test]
    fn edge_hit_keeps_narrow_clip_body_movable() {
        assert_eq!(super::trim_hit(101.0, 100.0, 200.0), Some(true));
        assert_eq!(super::trim_hit(199.0, 100.0, 200.0), Some(false));
        assert_eq!(super::trim_hit(150.0, 100.0, 200.0), None);
        assert_eq!(super::trim_hit(102.0, 100.0, 104.0), None);
        assert_eq!(super::trim_hit(100.5, 100.0, 104.0), Some(true));
        assert_eq!(super::trim_hit(103.5, 100.0, 104.0), Some(false));
        assert_eq!(super::trim_hit(99.0, 100.0, 104.0), None);
    }
    #[test]
    fn ruler_ticks_stay_readable_at_every_zoom() {
        assert_eq!(tick_spacing(300.0), (1.0, 5));
        assert_eq!(tick_spacing(30.0), (5.0, 5));
        assert_eq!(tick_spacing(6.0), (15.0, 5));
        assert_eq!(tick_spacing(0.01), (3600.0, 4));
        assert_eq!(ruler_label(75.0), "01:15");
        assert_eq!(ruler_label(3_725.0), "1:02:05");
    }
}
