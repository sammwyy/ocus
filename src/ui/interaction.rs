//! Pointer gestures, drag and drop, keyboard shortcuts and the clip edits
//! they trigger. Everything here is transient editor state; project changes
//! still go through [`UiState::edit`].

use super::UiState;
use super::controls::Glyph;
use super::edits::{self, ClipRef, CopiedClip};
use super::state::{PlaybackMonitor, SettingsPage, ZOOM_SECONDS};
use super::timeline_view::{Geometry, Ghost, lane_weight};
use crate::media::MediaKind;
use crate::project::interchange::Format;
use crate::project::{Command, Project};
use crate::settings::VideoTrackOrder;
use crate::timeline::effects::{
    EffectCategory, EffectKind, TimedEffect, TimedEffectSettings, compatible,
};
use crate::timeline::{
    ClipContent, EFFECTS_TRACK_ID, Playback, SlideDirection, TrackKind, Transition, TransitionKind,
};
use creamui::core::{Key, Modifiers, Point};
use creamui::platform::Key as PlatformKey;
use creamui::{Shortcut, ShortcutScope, WindowHandle};
use std::path::PathBuf;

/// A pointer press being tracked until release.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Gesture {
    #[default]
    Idle,
    Scrub,
    Trim {
        anchor: ClipRef,
        left: bool,
    },
    TimedEffect {
        id: u64,
        press_frame: u64,
        edge: Option<bool>,
    },
    /// Pressed on a selected clip; becomes a move once the pointer travels.
    /// `click` is the frame to seek to if it is released without moving.
    Clip {
        anchor: ClipRef,
        grab: f64,
        origin: Point,
        click: Option<u64>,
    },
    /// Pressed on empty track space; becomes a rubber band once it travels.
    Marquee {
        origin: Point,
        base: Vec<ClipRef>,
        frame: u64,
    },
    /// Pressed on a media bin item.
    Media {
        id: u64,
        origin: Point,
    },
    Effect {
        kind: EffectKind,
        origin: Point,
    },
    Transition {
        kind: TransitionKind,
        origin: Point,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DragPayload {
    Media(u64),
    Effect(EffectKind),
    Transition(TransitionKind),
    /// The selection, grabbed at `grab` frames on the anchor clip's track.
    Clips {
        anchor: ClipRef,
        grab: f64,
    },
}

/// An active drag; `pointer` is in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DragState {
    pub payload: DragPayload,
    pub pointer: Point,
}

enum DropAction {
    Transition {
        target: ClipRef,
        kind: TransitionKind,
        out: bool,
    },
    ApplyEffect {
        target: ClipRef,
        kind: EffectKind,
    },
    InsertTimedEffect {
        kind: EffectKind,
        start: u64,
    },
    Insert {
        media_id: u64,
        placement: (u64, u64),
    },
    Replace {
        command: Box<Command>,
        selection: Vec<ClipRef>,
    },
    Nothing,
}

pub(super) struct DropPlan {
    pub ghosts: Vec<Ghost>,
    pub label: String,
    pub valid: bool,
    action: DropAction,
}

const DRAG_THRESHOLD: f32 = 4.0;
const SNAP_PIXELS: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Undo,
    Redo,
    Delete,
    RippleDelete,
    SelectAll,
    Escape,
    Copy,
    Cut,
    Paste,
    Duplicate,
    Split,
    ReverseClip,
    FreezeFrame,
    PlayPause,
    PlayPauseLastMonitor,
    SwitchMonitor,
    StepBack,
    StepForward,
    SecondBack,
    SecondForward,
    ToStart,
    ToEnd,
    NudgeLeft,
    NudgeRight,
    ZoomIn,
    ZoomOut,
    AddTitle,
    ToggleMarker,
    PreviousMarker,
    NextMarker,
    New,
    Open,
    Save,
    SaveAs,
    Import,
    Export,
    MenuUp,
    MenuDown,
    MenuActivate,
}

fn with(key: Key, ctrl: bool, shift: bool, alt: bool) -> Shortcut {
    let mut shortcut = if ctrl {
        Shortcut::primary(key)
    } else {
        Shortcut::new(key, Modifiers::default())
    };
    shortcut.modifiers.shift = shift;
    shortcut.modifiers.alt = alt;
    shortcut
}

const KEY_BINDINGS: &[(Key, bool, bool, Action)] = &[
    (Key::Up, false, false, Action::MenuUp),
    (Key::Down, false, false, Action::MenuDown),
    (Key::Enter, false, false, Action::MenuActivate),
    (Key::Char('z'), true, false, Action::Undo),
    (Key::Char('z'), true, true, Action::Redo),
    (Key::Char('y'), true, false, Action::Redo),
    (Key::Delete, false, false, Action::Delete),
    (Key::Backspace, false, false, Action::Delete),
    (Key::Delete, false, true, Action::RippleDelete),
    (Key::Backspace, false, true, Action::RippleDelete),
    (Key::Char('a'), true, false, Action::SelectAll),
    (Key::Escape, false, false, Action::Escape),
    (Key::Char('c'), true, false, Action::Copy),
    (Key::Char('x'), true, false, Action::Cut),
    (Key::Char('v'), true, false, Action::Paste),
    (Key::Char('d'), true, false, Action::Duplicate),
    (Key::Char('k'), true, false, Action::Split),
    (Key::Char('s'), false, false, Action::Split),
    (Key::Char('r'), false, true, Action::ReverseClip),
    (Key::Char('f'), false, true, Action::FreezeFrame),
    (Key::Char(' '), false, false, Action::PlayPauseLastMonitor),
    (Key::Char('k'), false, false, Action::PlayPause),
    (Key::Char('p'), true, true, Action::SwitchMonitor),
    (Key::Left, false, false, Action::StepBack),
    (Key::Right, false, false, Action::StepForward),
    (Key::Left, false, true, Action::SecondBack),
    (Key::Right, false, true, Action::SecondForward),
    (Key::Home, false, false, Action::ToStart),
    (Key::End, false, false, Action::ToEnd),
    (Key::Left, false, false, Action::NudgeLeft),
    (Key::Right, false, false, Action::NudgeRight),
    (Key::Char('='), false, false, Action::ZoomIn),
    (Key::Char('+'), false, false, Action::ZoomIn),
    (Key::Char('+'), false, true, Action::ZoomIn),
    (Key::Char('-'), false, false, Action::ZoomOut),
    (Key::Char('t'), false, false, Action::AddTitle),
    (Key::Char('m'), false, false, Action::ToggleMarker),
    (Key::Char('m'), true, true, Action::PreviousMarker),
    (Key::Char('m'), false, true, Action::NextMarker),
    (Key::Char('n'), true, false, Action::New),
    (Key::Char('o'), true, false, Action::Open),
    (Key::Char('s'), true, false, Action::Save),
    (Key::Char('s'), true, true, Action::SaveAs),
    (Key::Char('i'), true, false, Action::Import),
    (Key::Char('e'), true, false, Action::Export),
];

/// Every keyboard shortcut. They are inactive while a text field has focus.
pub(crate) fn shortcuts() -> Vec<(Shortcut, Action)> {
    KEY_BINDINGS
        .iter()
        .map(|&(key, ctrl, shift, action)| {
            let alt = matches!(action, Action::NudgeLeft | Action::NudgeRight);
            (with(key, ctrl, shift, alt), action)
        })
        .collect()
}

impl Action {
    fn shortcut_group(self) -> &'static str {
        match self {
            Self::PlayPause
            | Self::PlayPauseLastMonitor
            | Self::SwitchMonitor
            | Self::StepBack
            | Self::StepForward
            | Self::SecondBack
            | Self::SecondForward
            | Self::ToStart
            | Self::ToEnd
            | Self::PreviousMarker
            | Self::NextMarker => "Playback",
            Self::Undo
            | Self::Redo
            | Self::Delete
            | Self::RippleDelete
            | Self::SelectAll
            | Self::Escape
            | Self::Copy
            | Self::Cut
            | Self::Paste
            | Self::Duplicate
            | Self::Split
            | Self::ReverseClip
            | Self::FreezeFrame
            | Self::AddTitle
            | Self::ToggleMarker => "Editing",
            Self::MenuUp | Self::MenuDown | Self::MenuActivate => "Editing",
            Self::NudgeLeft | Self::NudgeRight | Self::ZoomIn | Self::ZoomOut => "Timeline",
            Self::New | Self::Open | Self::Save | Self::SaveAs | Self::Import | Self::Export => {
                "File"
            }
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::MenuUp => "Previous menu item",
            Self::MenuDown => "Next menu item",
            Self::MenuActivate => "Activate menu item",
            Self::Redo => "Redo",
            Self::Delete => "Remove selection",
            Self::RippleDelete => "Ripple delete",
            Self::SelectAll => "Select all",
            Self::Escape => "Clear / close",
            Self::Copy => "Copy",
            Self::Cut => "Cut",
            Self::Paste => "Paste",
            Self::Duplicate => "Duplicate",
            Self::Split => "Split at playhead",
            Self::ReverseClip => "Reverse clip",
            Self::FreezeFrame => "Add freeze frame",
            Self::PlayPause => "Play / pause",
            Self::PlayPauseLastMonitor => "Play / pause last used monitor",
            Self::SwitchMonitor => "Switch Source / Program tab",
            Self::StepBack => "Previous frame",
            Self::StepForward => "Next frame",
            Self::SecondBack => "Back one second",
            Self::SecondForward => "Forward one second",
            Self::ToStart => "Go to start",
            Self::ToEnd => "Go to end",
            Self::NudgeLeft => "Nudge left",
            Self::NudgeRight => "Nudge right",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::AddTitle => "Add title",
            Self::ToggleMarker => "Add / remove marker",
            Self::PreviousMarker => "Previous marker",
            Self::NextMarker => "Next marker",
            Self::New => "New project",
            Self::Open => "Open project",
            Self::Save => "Save project",
            Self::SaveAs => "Save project as",
            Self::Import => "Import media",
            Self::Export => "Export",
        }
    }
}

fn shortcut_label(shortcut: &Shortcut) -> String {
    let key = match shortcut.key {
        Key::Char(' ') => "Space".into(),
        Key::Char(c) => c.to_uppercase().to_string(),
        Key::Left => "←".into(),
        Key::Right => "→".into(),
        Key::Delete => "Del".into(),
        Key::Backspace => "Bksp".into(),
        Key::Escape => "Esc".into(),
        Key::Home => "Home".into(),
        Key::End => "End".into(),
        key => format!("{key:?}"),
    };
    format!(
        "{}{}{}{key}",
        if shortcut.modifiers.logo {
            "Cmd "
        } else if shortcut.modifiers.ctrl {
            "Ctrl "
        } else {
            ""
        },
        if shortcut.modifiers.shift {
            "Shift "
        } else {
            ""
        },
        if shortcut.modifiers.alt { "Alt " } else { "" },
    )
}

pub(super) struct ShortcutHelp {
    pub title: &'static str,
    pub bindings: Vec<(String, &'static str)>,
}

pub(super) fn shortcut_help() -> Vec<ShortcutHelp> {
    let mut groups: Vec<(Action, Vec<String>)> = Vec::new();
    for (shortcut, action) in shortcuts() {
        let label = shortcut_label(&shortcut);
        if let Some((_, keys)) = groups.iter_mut().find(|(group, _)| *group == action) {
            keys.push(label);
        } else {
            groups.push((action, vec![label]));
        }
    }
    ["Playback", "Editing", "Timeline", "File"]
        .into_iter()
        .map(|title| ShortcutHelp {
            title,
            bindings: groups
                .iter()
                .filter(|(action, _)| action.shortcut_group() == title)
                .map(|(action, keys)| (keys.join(" / "), action.description()))
                .collect(),
        })
        .collect()
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

impl UiState {
    pub(super) fn playback_reason(
        &self,
        target: ClipRef,
        playback: Playback,
    ) -> Option<&'static str> {
        let editor = self.editor.borrow();
        let project = editor.project();
        let track = project.tracks().iter().find(|t| t.id == target.0)?;
        if track.locked {
            return Some("Unlock the track to change clip playback");
        }
        let clip = track.clips.iter().find(|c| c.id == target.1)?;
        let ClipContent::Media { media_id } = clip.content else {
            return Some("Titles use normal playback");
        };
        let media = project.media().iter().find(|m| m.id == media_id)?;
        match playback {
            Playback::Reverse if media.kind == MediaKind::Image => {
                Some("Still images cannot be reversed")
            }
            Playback::Freeze if track.kind == TrackKind::Audio => {
                Some("Audio clips cannot be frozen; select a video clip")
            }
            Playback::Freeze if media.kind != MediaKind::Video => {
                Some("Still images already hold a single frame")
            }
            _ => None,
        }
    }

    pub(super) fn set_playback(&self, target: ClipRef, playback: Playback) {
        if let Some(reason) = self.playback_reason(target, playback) {
            self.status.set(reason.into());
            return;
        }
        let same = self
            .editor
            .borrow()
            .project()
            .tracks()
            .iter()
            .find(|t| t.id == target.0)
            .and_then(|t| t.clips.iter().find(|c| c.id == target.1))
            .is_some_and(|c| c.playback == playback);
        if !same {
            self.edit(Command::SetPlayback {
                track_id: target.0,
                clip_id: target.1,
                playback,
            });
        }
    }

    pub(super) fn reverse_clip(&self, target: ClipRef) {
        let playback = self
            .editor
            .borrow()
            .project()
            .tracks()
            .iter()
            .find(|t| t.id == target.0)
            .and_then(|t| t.clips.iter().find(|c| c.id == target.1))
            .map(|c| c.playback);
        if let Some(playback) = playback {
            self.set_playback(
                target,
                if playback == Playback::Reverse {
                    Playback::Forward
                } else {
                    Playback::Reverse
                },
            );
        }
    }

    pub(super) fn can_freeze_frame(&self, target: ClipRef) -> bool {
        if self.playback_reason(target, Playback::Freeze).is_some() {
            return false;
        }
        let frame = self.program.position.peek();
        self.editor
            .borrow()
            .project()
            .tracks()
            .iter()
            .find(|t| t.id == target.0)
            .and_then(|t| t.clips.iter().find(|c| c.id == target.1))
            .is_some_and(|c| frame >= c.start_frame && frame - c.start_frame < c.duration_frames)
    }

    pub(super) fn freeze_frame(&self, target: ClipRef) {
        if !self.can_freeze_frame(target) {
            return;
        }
        let frame = self.program.position.peek();
        let command =
            crate::project::freeze_at(self.editor.borrow().project(), target.0, target.1, frame);
        if let Some(command) = command {
            let selected = if let Command::ReplaceTracks(tracks) = &command {
                tracks
                    .iter()
                    .find(|t| t.id == target.0)
                    .and_then(|t| t.clips.iter().find(|c| c.start_frame == frame))
                    .map(|c| (target.0, c.id))
            } else {
                None
            };
            if self.edit(command) {
                self.select_clip(selected);
            }
        }
    }

    /// Wires window-level file drops, modifier tracking and shortcuts.
    pub(super) fn install_input(&self, window: &WindowHandle) {
        let state = self.clone();
        window.on_files_dropped_at(move |paths, point| state.drop_files(paths, point));
        let state = self.clone();
        window.on_pointer_moved(move |point| {
            state.pointer.set(point);
            state.preview_chroma_drag(point);
        });
        let state = self.clone();
        window.on_keyboard_input(move |event, held| {
            let mut modifiers = Modifiers {
                ctrl: held.ctrl,
                shift: held.shift,
                alt: held.alt,
                logo: held.logo,
            };
            match event.key {
                PlatformKey::Control => modifiers.ctrl = event.pressed,
                PlatformKey::Shift => modifiers.shift = event.pressed,
                PlatformKey::Alt => modifiers.alt = event.pressed,
                PlatformKey::Super => modifiers.logo = event.pressed,
                _ => {}
            }
            state.modifiers.set(modifiers);
            false
        });
        for (shortcut, action) in shortcuts() {
            let state = self.clone();
            window.register_shortcut(shortcut, ShortcutScope::WithoutTextInput, move || {
                state.run(action)
            });
        }
    }

    pub fn run(&self, action: Action) {
        if self.navigate_menu(action) {
            return;
        }
        if action == Action::Escape {
            let controllers: Vec<_> = self
                .tooltips
                .borrow()
                .values()
                .map(|tooltip| tooltip.controller.clone())
                .collect();
            creamui::reactive::batch(|| {
                for controller in controllers {
                    controller.hover(false);
                    controller.focus(false);
                }
            });
        }
        if self.rename_track.peek().is_some() {
            if action == Action::Escape {
                self.rename_track.set(None);
            }
            return;
        }
        if self.settings_modal.peek() {
            if action == Action::Escape {
                self.close_settings();
            }
            return;
        }
        if self.edl_rate_prompt.peek().is_some() {
            if action == Action::Escape {
                self.cancel_edl_rate_prompt();
            }
            return;
        }
        if self.export_modal.peek() {
            if action == Action::Escape {
                self.close_export_dialog();
            }
            return;
        }
        if self.export_queue_modal.peek() {
            match action {
                Action::Escape => self.close_export_queue(),
                Action::Export => self.export_dialog(),
                _ => {}
            }
            return;
        }
        let busy = self.busy.peek();
        let second = self.frames_per_second_step();
        let frame = self.program.position.peek();
        let last = self.sequence_end().saturating_sub(1);
        match action {
            Action::MenuUp | Action::MenuDown | Action::MenuActivate => {}
            Action::Undo if !busy => self.undo(),
            Action::Redo if !busy => self.redo(),
            Action::Delete if !busy => {
                if let Some(id) = self.selected_timed_effect.peek() {
                    self.remove_timed_effect(id);
                } else {
                    self.delete_selection(false);
                }
            }
            Action::RippleDelete if !busy => self.delete_selection(true),
            Action::SelectAll => self.select_all(),
            Action::Escape => {
                if self.cancel_numeric_drag() {
                    return;
                }
                if self.mask_drag.peek().is_some() {
                    self.cancel_mask_drag();
                } else if self.menu.peek().is_some() {
                    self.close_menu();
                } else if self.drag.peek().is_some()
                    || matches!(
                        *self.gesture.borrow(),
                        Gesture::Trim { .. } | Gesture::TimedEffect { .. }
                    )
                {
                    self.cancel_drag();
                } else if self.title_gesture.borrow().is_some()
                    || self.chroma_preview.peek().is_some()
                {
                    self.clear_title_gesture();
                } else {
                    self.select_clip(None);
                }
            }
            Action::Copy => {
                self.copy_selection();
            }
            Action::Cut if !busy => {
                if self.copy_selection() {
                    self.delete_selection(false);
                }
            }
            Action::Paste if !busy => self.paste(None),
            Action::Duplicate if !busy => self.duplicate_selection(),
            Action::Split if !busy => self.split_at_playhead(),
            Action::ReverseClip if !busy => {
                if let Some(target) = self.primary_clip() {
                    self.reverse_clip(target);
                }
            }
            Action::FreezeFrame if !busy => {
                if let Some(target) = self.primary_clip() {
                    self.freeze_frame(target);
                }
            }
            Action::PlayPause => self.toggle_playback_monitor(if self.source.playing.peek() {
                PlaybackMonitor::Source
            } else {
                PlaybackMonitor::Program
            }),
            Action::PlayPauseLastMonitor => self.toggle_last_playback_monitor(),
            Action::SwitchMonitor => self.show_monitor(match self.visible_monitor.peek() {
                PlaybackMonitor::Program => PlaybackMonitor::Source,
                PlaybackMonitor::Source => PlaybackMonitor::Program,
            }),
            Action::StepBack => self.seek(frame.saturating_sub(1)),
            Action::StepForward => self.seek((frame + 1).min(last)),
            Action::SecondBack => self.seek(frame.saturating_sub(second)),
            Action::SecondForward => self.seek((frame + second).min(last)),
            Action::ToStart => self.seek(0),
            Action::ToEnd => self.seek(last),
            Action::NudgeLeft if !busy => self.nudge_selection(-1),
            Action::NudgeRight if !busy => self.nudge_selection(1),
            Action::ZoomIn => self.zoom_timeline(self.timeline_zoom.peek().saturating_sub(1)),
            Action::ZoomOut => self.zoom_timeline(self.timeline_zoom.peek() + 1),
            Action::AddTitle if !busy => {
                self.add_title();
            }
            Action::ToggleMarker if !busy => self.toggle_marker(),
            Action::PreviousMarker => self.jump_to_marker(false),
            Action::NextMarker => self.jump_to_marker(true),
            Action::New => self.new_project(),
            Action::Open => self.open_dialog(),
            Action::Save => self.save(),
            Action::SaveAs => self.save_as_dialog(),
            Action::Import => self.import_dialog(),
            Action::Export if self.sequence_end() > 0 => self.quick_export(),
            _ => {}
        }
    }

    pub fn add_title(&self) -> bool {
        self.add_title_at(None)
    }

    pub fn add_title_at(&self, placement: Option<(u64, u64)>) -> bool {
        let placement = if placement.is_none() {
            let editor = self.editor.borrow();
            let project = editor.project();
            let frame = self.program.position.peek();
            let duration = u64::from(project.settings().frame_rate.numerator).saturating_mul(3)
                / u64::from(project.settings().frame_rate.denominator);
            let end = frame.saturating_add(duration);
            let top_footage = project
                .tracks()
                .iter()
                .enumerate()
                .filter(|(_, track)| {
                    track.kind == TrackKind::Video
                        && track.clips.iter().any(|clip| {
                            matches!(clip.content, ClipContent::Media { .. })
                                && clip.start_frame <= frame
                                && frame - clip.start_frame < clip.duration_frames
                        })
                })
                .map(|(index, _)| index)
                .max();
            if let Some(top) = top_footage {
                if let Some(track) = project.tracks().iter().skip(top + 1).find(|track| {
                    !track.locked
                        && track.kind == TrackKind::Video
                        && track.clips.iter().all(|clip| {
                            clip.start_frame >= end
                                || clip.start_frame.saturating_add(clip.duration_frames) <= frame
                        })
                }) {
                    Some((track.id, frame))
                } else {
                    let Some((mut tracks, track_id)) = edits::add_track(project, TrackKind::Video)
                    else {
                        self.status.set("Cannot add an overlay track".into());
                        return false;
                    };
                    let Some((_, mut clip)) = edits::title_clip(project, None) else {
                        return false;
                    };
                    clip.start_frame = frame;
                    let id = clip.id;
                    tracks
                        .iter_mut()
                        .find(|track| track.id == track_id)
                        .unwrap()
                        .clips
                        .push(clip);
                    drop(editor);
                    if self.edit(Command::ReplaceTracks(tracks)) {
                        self.select_clip(Some((track_id, id)));
                        self.focus_frame(frame);
                        return true;
                    }
                    return false;
                }
            } else {
                None
            }
        } else {
            placement
        };
        let title = edits::title_clip(self.editor.borrow().project(), placement);
        let Some((track_id, clip)) = title else {
            return false;
        };
        let (id, start) = (clip.id, clip.start_frame);
        if self.edit(Command::InsertClip {
            track_id,
            clip: Box::new(clip),
        }) {
            self.select_clip(Some((track_id, id)));
            self.focus_frame(start);
            true
        } else {
            false
        }
    }

    pub fn delete_selection(&self, ripple: bool) {
        let selection = self.selected.peek();
        if selection.is_empty() {
            return;
        }
        let tracks = {
            let editor = self.editor.borrow();
            if ripple {
                edits::ripple_remove_clips(editor.project(), &selection)
            } else {
                Some(edits::remove_clips(editor.project(), &selection))
            }
        };
        match tracks {
            Some(tracks) => {
                if self.edit(Command::ReplaceTracks(tracks)) {
                    self.select_clip(None);
                }
            }
            None => self
                .status
                .set("Cannot ripple delete this selection".into()),
        }
    }

    fn copy_selection(&self) -> bool {
        let editor = self.editor.borrow();
        let selection = self.selected.peek();
        let mut copied: Vec<_> = editor
            .project()
            .tracks()
            .iter()
            .flat_map(|track| {
                track
                    .clips
                    .iter()
                    .filter(|clip| selection.contains(&(track.id, clip.id)))
                    .map(|clip| CopiedClip {
                        track_id: track.id,
                        track_kind: track.kind,
                        clip: clip.clone(),
                    })
            })
            .collect();
        drop(editor);
        if copied.is_empty() {
            return false;
        }
        copied.sort_by_key(|copied| copied.clip.start_frame);
        self.status.set(match copied.len() {
            1 => "Copied 1 clip".into(),
            count => format!("Copied {count} clips"),
        });
        *self.clipboard.borrow_mut() = copied;
        true
    }

    /// Pastes the clipboard at `at`, or at the playhead.
    fn paste(&self, at: Option<u64>) {
        let clips = self.clipboard.borrow().clone();
        if clips.is_empty() {
            return;
        }
        let at = at.unwrap_or_else(|| self.program.position.peek());
        let plan = edits::paste_clips(self.editor.borrow().project(), &clips, at);
        match plan {
            Some(plan) => {
                if self.edit(Command::ReplaceTracks(plan.tracks)) {
                    self.select_clips(plan.selection);
                }
            }
            None => self
                .status
                .set("Not enough room on those tracks to paste here".into()),
        }
    }

    fn duplicate_selection(&self) {
        let saved = self.clipboard.borrow().clone();
        if self.copy_selection() {
            let end = self
                .clipboard
                .borrow()
                .iter()
                .map(|copied| copied.clip.start_frame + copied.clip.duration_frames)
                .max();
            self.paste(end);
        }
        *self.clipboard.borrow_mut() = saved;
    }

    /// Selected editable clips under the playhead, or every editable clip there if none are.
    pub fn split_targets(&self) -> Vec<ClipRef> {
        let editor = self.editor.borrow();
        let mut under = edits::clips_at(editor.project(), self.program.position.peek());
        under.retain(|(track_id, _)| {
            editor
                .project()
                .tracks()
                .iter()
                .any(|track| track.id == *track_id && !track.locked)
        });
        let selection = self.selected.peek();
        let selected: Vec<_> = under
            .iter()
            .copied()
            .filter(|clip| selection.contains(clip))
            .collect();
        if selected.is_empty() && selection.is_empty() {
            under
        } else {
            selected
        }
    }

    /// Adds a marker at the playhead, or removes the one already there.
    pub fn toggle_marker(&self) {
        let frame = self.program.position.peek();
        let exists = self
            .editor
            .borrow()
            .project()
            .markers()
            .iter()
            .any(|marker| marker.frame == frame);
        if exists {
            self.edit(Command::RemoveMarker(frame));
        } else {
            self.edit(Command::AddMarker(frame));
        }
    }

    fn jump_to_marker(&self, forward: bool) {
        let at = self.program.position.peek();
        let target = {
            let editor = self.editor.borrow();
            let mut frames = editor.project().markers().iter().map(|marker| marker.frame);
            if forward {
                frames.find(|&frame| frame > at)
            } else {
                frames.rev().find(|&frame| frame < at)
            }
        };
        match target {
            Some(frame) => self.seek(frame),
            None => self.status.set(
                if forward {
                    "There is no marker after the playhead"
                } else {
                    "There is no marker before the playhead"
                }
                .into(),
            ),
        }
    }

    pub fn split_at_playhead(&self) {
        let targets = self.split_targets();
        let at = self.program.position.peek();
        let tracks = edits::split_clips(self.editor.borrow().project(), &targets, at);
        match tracks {
            Some(tracks) => {
                self.edit(Command::ReplaceTracks(tracks));
            }
            None => self
                .status
                .set("Place the playhead inside a clip to split it".into()),
        }
    }

    fn nudge_selection(&self, delta: i64) {
        let selection = self.selected.peek();
        let Some(anchor) = selection.last().copied() else {
            return;
        };
        let plan = edits::move_clips(
            self.editor.borrow().project(),
            &selection,
            anchor.0,
            0,
            delta,
        );
        match plan {
            Some(plan) => {
                if self.edit(Command::ReplaceTracks(plan.tracks)) {
                    self.select_clips(plan.selection);
                }
            }
            None => self.status.set("No room to nudge the selection".into()),
        }
    }

    pub fn begin_media_drag(&self, id: u64, point: Point) {
        *self.gesture.borrow_mut() = Gesture::Media { id, origin: point };
    }

    pub fn begin_effect_drag(&self, kind: EffectKind, point: Point) {
        for instance in [0, 1] {
            let tooltip = self
                .tooltips
                .borrow()
                .get(&(kind.description(), instance))
                .map(|tooltip| tooltip.controller.clone());
            if let Some(tooltip) = tooltip {
                tooltip.hover(false);
                tooltip.focus(false);
            }
        }
        *self.gesture.borrow_mut() = Gesture::Effect {
            kind,
            origin: point,
        };
    }

    pub fn click_gallery_effect(&self, kind: EffectKind) {
        if kind.is_timed() {
            self.status
                .set("Drag the effect onto the Effects track".into());
            return;
        }
        let target = self.selected.peek().last().copied();
        if let Some(target) = target.filter(|target| {
            !self.busy.peek()
                && self
                    .editor
                    .borrow()
                    .project()
                    .can_apply_effect(kind, target.0, target.1)
                    .is_ok()
        }) {
            self.apply_effect(target, kind);
        } else {
            self.status.set("Select a clip or drag onto one".into());
        }
    }

    pub fn begin_transition_drag(&self, kind: TransitionKind, origin: Point) {
        *self.gesture.borrow_mut() = Gesture::Transition { kind, origin };
    }

    pub(super) fn select_timed_effect(&self, id: u64) {
        creamui::reactive::batch(|| {
            self.show_monitor(PlaybackMonitor::Program);
            self.select_clip(None);
            self.selected_media.set(None);
            self.selected_timed_effect.set(Some(id));
            self.sidebar.set(super::Sidebar::Inspector);
        });
    }

    pub(super) fn remove_timed_effect(&self, id: u64) {
        if self.edit(Command::SetTimedEffect { id, effect: None }) {
            self.selected_timed_effect.set(None);
        }
    }

    pub(super) fn insert_timed_effect(&self, kind: EffectKind, start: u64, path: Option<PathBuf>) {
        let duration = self.frames_per_second_step();
        let Some(settings) = TimedEffectSettings::new(kind, path, duration / 2) else {
            return;
        };
        let effect = {
            let editor = self.editor.borrow();
            let project = editor.project();
            let id = project
                .timed_effects()
                .last()
                .map_or(0, |effect| effect.id.saturating_add(1));
            TimedEffect {
                id,
                start_frame: start,
                duration_frames: duration,
                targets: project
                    .tracks()
                    .iter()
                    .filter(|track| settings.accepts(track))
                    .map(|track| track.id)
                    .collect(),
                settings,
            }
        };
        let id = effect.id;
        if self.edit(Command::SetTimedEffect {
            id,
            effect: Some(Box::new(effect)),
        }) {
            self.select_timed_effect(id);
        }
    }

    pub fn end_effect_drag(&self) {
        let gesture = std::mem::take(&mut *self.gesture.borrow_mut());
        if matches!(gesture, Gesture::Effect { .. } | Gesture::Transition { .. })
            && self.drag.peek().is_some()
        {
            self.finish_drag();
        }
    }

    /// Follows the pointer (window coordinates) during a media or clip press,
    /// starting a drag once it has travelled far enough.
    pub fn drag_pointer(&self, point: Point) {
        let payload = match &*self.gesture.borrow() {
            Gesture::Transition { kind, origin } => (self.drag.peek().is_some()
                || distance(*origin, point) >= DRAG_THRESHOLD)
                .then_some(DragPayload::Transition(*kind)),
            Gesture::Effect { kind, origin } => (self.drag.peek().is_some()
                || distance(*origin, point) >= DRAG_THRESHOLD)
                .then_some(DragPayload::Effect(*kind)),
            Gesture::Media { id, origin } => (self.drag.peek().is_some()
                || distance(*origin, point) >= DRAG_THRESHOLD)
                .then_some(DragPayload::Media(*id)),
            Gesture::Clip {
                anchor,
                grab,
                origin,
                ..
            } => (self.drag.peek().is_some() || distance(*origin, point) >= DRAG_THRESHOLD)
                .then_some(DragPayload::Clips {
                    anchor: *anchor,
                    grab: *grab,
                }),
            _ => None,
        };
        if let Some(payload) = payload {
            self.drag.set(Some(DragState {
                payload,
                pointer: point,
            }));
        }
    }

    pub fn end_media_drag(&self) {
        let gesture = std::mem::take(&mut *self.gesture.borrow_mut());
        if matches!(gesture, Gesture::Media { .. }) && self.drag.peek().is_some() {
            self.finish_drag();
        }
    }

    pub fn cancel_drag(&self) {
        self.timeline_monitor_switch.set(None);
        *self.gesture.borrow_mut() = Gesture::Idle;
        self.trim_draft.set(None);
        self.drag.set(None);
        self.marquee.set(None);
    }

    pub(super) fn timeline_track_order(&self, project: &Project) -> Vec<usize> {
        let tracks = project.tracks();
        let mut rows: Vec<_> = (0..tracks.len()).collect();
        if self.settings.get().video_track_order == VideoTrackOrder::Descending {
            let video_rows =
                (0..tracks.len()).filter(|&index| tracks[index].kind == TrackKind::Video);
            for (row, index) in video_rows.clone().zip(video_rows.rev()) {
                rows[row] = index;
            }
        }
        rows
    }

    pub(super) fn timeline_geometry(&self, project: &Project) -> (Geometry, Vec<usize>) {
        let order = self.timeline_track_order(project);
        let mut weights: Vec<_> = order
            .iter()
            .map(|&index| &project.tracks()[index])
            .map(|track| lane_weight(track.kind, track.clips.iter().any(|clip| clip.linked_audio)))
            .collect();
        weights.push(lane_weight(TrackKind::Effects, false));
        let geometry = Geometry::new(
            self.timeline_rect.get(),
            &weights,
            self.timeline_start.peek(),
            self.visible_frames(),
            self.track_scroll.peek(),
        );
        (geometry, order)
    }

    #[cfg(test)]
    pub(super) fn test_lane_center(&self, track_id: u64) -> f32 {
        let editor = self.editor.borrow();
        let project = editor.project();
        let (geometry, order) = self.timeline_geometry(project);
        let row = if track_id == EFFECTS_TRACK_ID {
            order.len()
        } else {
            order
                .iter()
                .position(|&i| project.tracks()[i].id == track_id)
                .unwrap()
        };
        let lane = geometry.lane_rect(row);
        lane.y + lane.height / 2.0
    }

    /// What releasing the current drag would do.
    pub(super) fn drop_plan(&self) -> Option<DropPlan> {
        let drag = self.drag.peek()?;
        let editor = self.editor.borrow();
        let project = editor.project();
        let (geometry, order) = self.timeline_geometry(project);
        let tolerance = (SNAP_PIXELS / geometry.pixels_per_frame()).round() as i64;
        let playhead = self.program.position.peek();
        let pointer_frame = geometry.frame_at(drag.pointer.x);
        let refuse = |label: &str| DropPlan {
            ghosts: Vec::new(),
            label: label.into(),
            valid: false,
            action: DropAction::Nothing,
        };
        match drag.payload {
            DragPayload::Transition(kind) => {
                let Some(lane) = geometry
                    .clip_lane_at(drag.pointer)
                    .filter(|lane| *lane < order.len())
                else {
                    return Some(refuse("Drop beside a cut in the Transitions lane"));
                };
                let track = &project.tracks()[order[lane]];
                if track.kind != TrackKind::Video
                    || !geometry.transition_lane(lane).contains(drag.pointer)
                {
                    return Some(refuse("Drop beside a cut in the Transitions lane"));
                }
                let Some((cut, before, after)) = track
                    .clips
                    .windows(2)
                    .filter_map(|pair| {
                        let cut = geometry.x(pair[1].start_frame);
                        ((drag.pointer.x - cut).abs() <= 28.0
                            && project.can_transition_at(track.id, pair[1].id, false))
                        .then_some((cut, &pair[0], &pair[1]))
                    })
                    .min_by(|left, right| {
                        (left.0 - drag.pointer.x)
                            .abs()
                            .total_cmp(&(right.0 - drag.pointer.x).abs())
                    })
                else {
                    return Some(refuse("Transitions need two adjacent videos"));
                };
                let reason = if self.busy.peek() {
                    Some("Wait for the current task to finish")
                } else if track.locked {
                    Some("Track is locked")
                } else {
                    None
                };
                let out = drag.pointer.x >= cut;
                let clip = if out { before } else { after };
                let name = match kind {
                    TransitionKind::Fade => "Fade",
                    TransitionKind::Dissolve => "Dissolve",
                    TransitionKind::Slide => "Slide",
                };
                Some(DropPlan {
                    ghosts: vec![Ghost {
                        track_id: track.id,
                        start: clip.start_frame,
                        duration: clip.duration_frames,
                        valid: reason.is_none(),
                    }],
                    label: reason.map(str::to_owned).unwrap_or_else(|| {
                        format!("Add {name} {}", if out { "out" } else { "in" })
                    }),
                    valid: reason.is_none(),
                    action: if reason.is_none() {
                        DropAction::Transition {
                            target: (track.id, clip.id),
                            kind,
                            out,
                        }
                    } else {
                        DropAction::Nothing
                    },
                })
            }
            DragPayload::Effect(kind) => {
                if kind.is_timed() {
                    if self.busy.peek() {
                        return Some(refuse("Wait for the current task to finish"));
                    }
                    if geometry.clip_lane_at(drag.pointer) != Some(order.len()) {
                        return Some(refuse("Drop on the Effects track"));
                    }
                    let start = geometry.frame(drag.pointer.x);
                    return Some(DropPlan {
                        ghosts: vec![Ghost {
                            track_id: EFFECTS_TRACK_ID,
                            start,
                            duration: self.frames_per_second_step(),
                            valid: true,
                        }],
                        label: format!("Add {}", kind.label()),
                        valid: true,
                        action: DropAction::InsertTimedEffect { kind, start },
                    });
                }
                let Some(lane) = geometry
                    .clip_lane_at(drag.pointer)
                    .filter(|lane| *lane < order.len())
                else {
                    return Some(refuse("Drop on a clip"));
                };
                let track = &project.tracks()[order[lane]];
                let Some(clip) = track.clips.iter().find(|clip| {
                    pointer_frame >= clip.start_frame as f64
                        && pointer_frame
                            < clip.start_frame.saturating_add(clip.duration_frames) as f64
                }) else {
                    return Some(refuse("Drop on a clip"));
                };
                let target = (track.id, clip.id);
                let validity = if self.busy.peek() {
                    Err("Wait for the current task to finish".into())
                } else {
                    project.can_apply_effect(kind, target.0, target.1)
                };
                let valid = validity.is_ok();
                Some(DropPlan {
                    ghosts: vec![Ghost {
                        track_id: track.id,
                        start: clip.start_frame,
                        duration: clip.duration_frames,
                        valid,
                    }],
                    label: validity
                        .err()
                        .unwrap_or_else(|| format!("Apply {}", kind.label())),
                    valid,
                    action: if valid {
                        DropAction::ApplyEffect { target, kind }
                    } else {
                        DropAction::Nothing
                    },
                })
            }
            DragPayload::Media(media_id) => {
                let Some(media) = project.media().iter().find(|media| media.id == media_id) else {
                    return Some(refuse("Source was removed"));
                };
                let name = media.path.file_name().map_or_else(
                    || "Source".into(),
                    |name| name.to_string_lossy().into_owned(),
                );
                if !geometry.in_lanes(drag.pointer) {
                    return Some(refuse(&format!("{name} · drop on a track")));
                }
                let wanted = if media.kind == MediaKind::Audio {
                    TrackKind::Audio
                } else {
                    TrackKind::Video
                };
                let Some(lane) = geometry.nearest_lane(drag.pointer.y, |row| {
                    if row >= order.len() {
                        return false;
                    }
                    let track = &project.tracks()[order[row]];
                    !track.locked && track.kind == wanted
                }) else {
                    return Some(refuse("Unlock a compatible track before dropping clips"));
                };
                let track_id = project.tracks()[order[lane]].id;
                let rate = &project.settings().frame_rate;
                let duration =
                    super::state::media_frames(media, (rate.numerator, rate.denominator))
                        .unwrap_or(0);
                let start = if pointer_frame < 0.0 {
                    0
                } else {
                    let start = pointer_frame.round() as i64;
                    (start
                        + edits::snap(
                            project,
                            &[],
                            &[start, start + duration as i64],
                            playhead,
                            tolerance,
                        ))
                    .max(0) as u64
                };
                Some(
                    match edits::insert_media(project, media_id, Some((track_id, start))) {
                        Ok(insertion) => DropPlan {
                            ghosts: insertion
                                .tracks
                                .iter()
                                .map(|track_id| Ghost {
                                    track_id: *track_id,
                                    start,
                                    duration,
                                    valid: true,
                                })
                                .collect(),
                            label: name,
                            valid: true,
                            action: DropAction::Insert {
                                media_id,
                                placement: (track_id, start),
                            },
                        },
                        Err(error) => DropPlan {
                            ghosts: vec![Ghost {
                                track_id,
                                start,
                                duration,
                                valid: false,
                            }],
                            label: error,
                            valid: false,
                            action: DropAction::Nothing,
                        },
                    },
                )
            }
            DragPayload::Clips { anchor, grab } => {
                let selection = self.selected.peek();
                let tracks = project.tracks();
                let anchor_kind = tracks.iter().find(|track| track.id == anchor.0)?.kind;
                let same: Vec<_> = tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| track.kind == anchor_kind)
                    .map(|(index, _)| index)
                    .collect();
                let target = geometry
                    .nearest_lane(drag.pointer.y, |row| {
                        order.get(row).is_some_and(|index| same.contains(index))
                    })
                    .and_then(|row| same.iter().position(|index| *index == order[row]))?;
                let from = same
                    .iter()
                    .position(|index| tracks[*index].id == anchor.0)?;
                let shift = target as i64 - from as i64;
                let delta = (pointer_frame - grab).round() as i64;
                let edges: Vec<_> = edits::selection_edges(project, &selection)
                    .into_iter()
                    .map(|edge| edge + delta)
                    .collect();
                let first = selection
                    .iter()
                    .filter_map(|&(track_id, clip_id)| {
                        tracks
                            .iter()
                            .find(|track| track.id == track_id)?
                            .clips
                            .iter()
                            .find(|clip| clip.id == clip_id)
                            .map(|clip| clip.start_frame)
                    })
                    .min()?;
                let delta = (delta + edits::snap(project, &selection, &edges, playhead, tolerance))
                    .max(-(first.min(i64::MAX as u64) as i64));
                let plan = edits::move_clips(project, &selection, anchor.0, shift, delta);
                let ghosts = selection
                    .iter()
                    .filter_map(|&(track_id, clip_id)| {
                        let track = tracks.iter().find(|track| track.id == track_id)?;
                        let clip = track.clips.iter().find(|clip| clip.id == clip_id)?;
                        let lane = if track.kind == anchor_kind {
                            let index = same.iter().position(|i| tracks[*i].id == track_id)?;
                            tracks[*same.get((index as i64 + shift).max(0) as usize)?].id
                        } else {
                            track_id
                        };
                        Some(Ghost {
                            track_id: lane,
                            start: clip.start_frame.saturating_add_signed(delta),
                            duration: clip.duration_frames,
                            valid: plan.is_some(),
                        })
                    })
                    .collect();
                let fps = (
                    project.settings().frame_rate.numerator,
                    project.settings().frame_rate.denominator,
                );
                let offset =
                    delta.unsigned_abs() as f64 * f64::from(fps.1) / f64::from(fps.0.max(1));
                let count = selection.len();
                let what = if count == 1 {
                    "1 clip".into()
                } else {
                    format!("{count} clips")
                };
                Some(match plan {
                    Some(plan) if delta != 0 || shift != 0 => DropPlan {
                        ghosts,
                        label: format!(
                            "Move {what} {}{offset:.2}s",
                            if delta < 0 { "−" } else { "+" }
                        ),
                        valid: true,
                        action: DropAction::Replace {
                            command: Box::new(Command::ReplaceTracks(plan.tracks)),
                            selection: plan.selection,
                        },
                    },
                    Some(_) => DropPlan {
                        ghosts: Vec::new(),
                        label: format!("Move {what}"),
                        valid: true,
                        action: DropAction::Nothing,
                    },
                    None => DropPlan {
                        ghosts,
                        label: "Clips would overlap or leave the timeline".into(),
                        valid: false,
                        action: DropAction::Nothing,
                    },
                })
            }
        }
    }

    pub fn finish_drag(&self) {
        let plan = self.drop_plan();
        self.cancel_drag();
        let Some(plan) = plan else {
            return;
        };
        match plan.action {
            DropAction::Transition { target, kind, out } => {
                self.apply_transition(target, kind, out)
            }
            DropAction::ApplyEffect { target, kind } => {
                self.select_clip(Some(target));
                self.apply_effect(target, kind);
            }
            DropAction::InsertTimedEffect { kind, start } => {
                if matches!(kind, EffectKind::CustomShader | EffectKind::ColorLut) {
                    self.choose_timed_effect_file(kind, start);
                } else {
                    self.insert_timed_effect(kind, start, None);
                }
            }
            DropAction::Insert {
                media_id,
                placement,
            } => {
                self.insert_media_at(media_id, Some(placement));
            }
            DropAction::Replace { command, selection } => {
                if self.edit(*command) {
                    self.select_clips(selection);
                }
            }
            DropAction::Nothing if !plan.valid => self.status.set(plan.label),
            DropAction::Nothing => {}
        }
    }

    /// Imports files dropped on the window; over a track they are also
    /// placed there, one after another.
    pub fn drop_files(&self, paths: Vec<PathBuf>, point: Point) {
        let placement = {
            let editor = self.editor.borrow();
            let project = editor.project();
            let (geometry, order) = self.timeline_geometry(project);
            geometry
                .in_lanes(point)
                .then(|| {
                    let lane = geometry.lane_at(point.y).unwrap_or(0);
                    let track_id = project.tracks()[*order.get(lane)?].id;
                    Some((track_id, geometry.frame_at(point.x).max(0.0).round() as u64))
                })
                .flatten()
        };
        self.import_paths(paths, placement);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MenuCommand {
    ApplyEffect(ClipRef, EffectKind),
    EditEffect(ClipRef, EffectKind),
    RemoveEffect(ClipRef, EffectKind),
    RemoveAllEffects(ClipRef),
    Transition(ClipRef, TransitionKind, bool),
    Transform(ClipRef, crate::timeline::Transform),
    Speed(ClipRef, f64),
    RevealMedia(u64),
    ImportSubtitles,
    ExportOptions,
    QuickExport,
    ExportQueue,
    Settings,
    About,
    FitTimeline,
    ToggleMonitorLayout,
    ImportTimeline,
    ExportTimeline(Format),
    ReverseClip(ClipRef),
    FreezeFrame(ClipRef),
    Action(Action),
    Seek(u64),
    PasteAt(u64),
    TitleAt(u64, u64),
    AddMarker(u64),
    RemoveMarker(u64),
    DetachAudio,
    LinkAudio,
    ToggleMute,
    AddTrack(TrackKind),
    RemoveTrack(u64),
    SelectTrack(u64),
    RenameTrack(u64),
    LockTrack(u64, bool),
    HideTrack(u64, bool),
    MoveTrack(u64, bool),
    InsertMedia(u64),
    InsertMediaAt(u64, u64),
    ShowMedia(u64),
    RemoveMedia(u64),
    RelinkMedia(u64),
    LocateMediaFolder,
}

/// A context-menu item, submenu, group heading or separator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuEntry {
    pub children: Vec<MenuEntry>,
    pub checked: bool,
    pub label: String,
    pub icon: Option<Glyph>,
    pub shortcut: &'static str,
    pub enabled: bool,
    pub danger: bool,
    pub command: Option<MenuCommand>,
}

impl MenuEntry {
    fn new(
        label: impl Into<String>,
        icon: Glyph,
        shortcut: &'static str,
        command: MenuCommand,
    ) -> Self {
        Self {
            children: Vec::new(),
            checked: false,
            label: label.into(),
            icon: Some(icon),
            shortcut,
            enabled: true,
            danger: false,
            command: Some(command),
        }
    }

    fn separator() -> Self {
        Self {
            children: Vec::new(),
            checked: false,
            label: String::new(),
            icon: None,
            shortcut: "",
            enabled: false,
            danger: false,
            command: None,
        }
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    fn submenu(label: impl Into<String>, icon: Glyph, children: Vec<Self>) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
            enabled: true,
            children,
            ..Self::separator()
        }
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

/// An open context menu; `anchor` is in window coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuState {
    pub path: Vec<usize>,
    pub scroll_offsets: Vec<f32>,
    pub focused: Option<usize>,
    pub bar: Option<BarMenu>,
    pub anchor: Point,
    pub title: String,
    pub entries: Vec<MenuEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BarMenu {
    File,
    Edit,
    View,
    Help,
}

impl BarMenu {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::View => "View",
            Self::Help => "Help",
        }
    }
}

impl UiState {
    pub(super) fn apply_transition(&self, target: ClipRef, kind: TransitionKind, out: bool) {
        let duration = self
            .editor
            .borrow()
            .project()
            .tracks()
            .iter()
            .find(|track| track.id == target.0)
            .and_then(|track| track.clips.iter().find(|clip| clip.id == target.1))
            .map(|clip| clip.duration_frames);
        let Some(duration) = duration else {
            return;
        };
        let fps = self.frame_rate();
        let transition = Some(Transition {
            kind,
            direction: SlideDirection::Right,
            duration_frames: (f64::from(fps.0) / f64::from(fps.1) * 0.5).round().max(1.0) as u64,
        });
        let transition = transition.map(|mut t| {
            t.duration_frames = t.duration_frames.min(duration);
            t
        });
        let command = if out {
            Command::SetTransitionOut {
                track_id: target.0,
                clip_id: target.1,
                transition,
            }
        } else {
            Command::SetTransition {
                track_id: target.0,
                clip_id: target.1,
                transition,
            }
        };
        if self.edit(command) {
            self.select_detail(target, super::state::ClipDetail::Transition(out));
        }
    }

    pub fn open_submenu(&self, path: Vec<usize>) {
        let Some(mut menu) = self.menu.peek() else {
            return;
        };
        let mut entries = &menu.entries;
        for &index in &path {
            let Some(entry) = entries
                .get(index)
                .filter(|entry| entry.enabled && !entry.children.is_empty())
            else {
                return;
            };
            entries = &entry.children;
        }
        menu.focused = entries.iter().position(|entry| entry.enabled);
        menu.scroll_offsets.resize(path.len(), 0.0);
        if let Some(offset) = menu.scroll_offsets.last_mut() {
            *offset = 0.0;
        }
        menu.path = path;
        self.menu.set(Some(menu));
    }

    fn navigate_menu(&self, action: Action) -> bool {
        let Some(mut menu) = self.menu.peek() else {
            return false;
        };
        let mut entries = &menu.entries;
        for &index in &menu.path {
            entries = &entries[index].children;
        }
        match action {
            Action::MenuUp | Action::MenuDown => {
                let enabled: Vec<_> = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.enabled.then_some(i))
                    .collect();
                if enabled.is_empty() {
                    return true;
                }
                let current = enabled.iter().position(|i| Some(*i) == menu.focused);
                let next = match (action, current) {
                    (Action::MenuUp, Some(i)) => (i + enabled.len() - 1) % enabled.len(),
                    (Action::MenuUp, None) => enabled.len() - 1,
                    (_, Some(i)) => (i + 1) % enabled.len(),
                    _ => 0,
                };
                menu.focused = Some(enabled[next]);
            }
            Action::StepForward | Action::MenuActivate => {
                if let Some(index) = menu.focused
                    && let Some(entry) = entries.get(index).filter(|e| e.enabled)
                {
                    if !entry.children.is_empty() {
                        let mut path = menu.path.clone();
                        path.push(index);
                        self.open_submenu(path);
                        return true;
                    } else if action == Action::MenuActivate
                        && let Some(command) = entry.command
                    {
                        self.run_menu(command);
                        return true;
                    }
                }
            }
            Action::StepBack | Action::Escape => {
                if let Some(index) = menu.path.pop() {
                    menu.focused = Some(index);
                } else if action == Action::Escape {
                    self.close_menu();
                    return true;
                }
            }
            _ => return false,
        }
        self.menu.set(Some(menu));
        true
    }

    pub(super) fn apply_effect(&self, target: ClipRef, kind: EffectKind) {
        if self.busy.peek() {
            return;
        }
        match kind {
            EffectKind::CustomShader => self.choose_effect(target.0, target.1),
            EffectKind::ColorLut => self.choose_lut(target.0, target.1),
            _ => {
                if self.edit(Command::ApplyEffect {
                    track_id: target.0,
                    clip_id: target.1,
                    kind,
                    path: None,
                }) && kind == EffectKind::Stabilization
                {
                    self.select_clip(Some(target));
                    self.stabilize_clip();
                }
            }
        }
    }

    pub fn close_menu(&self) {
        if self.menu.peek().is_some() {
            self.menu.set(None);
        }
    }

    fn open_menu(&self, anchor: Point, title: impl Into<String>, entries: Vec<MenuEntry>) {
        self.cancel_drag();
        self.menu_scroll.set(0.0);
        self.menu.set(Some(MenuState {
            path: Vec::new(),
            scroll_offsets: Vec::new(),
            focused: entries.iter().position(|e| e.enabled),
            bar: None,
            anchor,
            title: title.into(),
            entries,
        }));
    }

    pub fn run_menu(&self, command: MenuCommand) {
        self.close_menu();
        match command {
            MenuCommand::ApplyEffect(target, kind) => self.apply_effect(target, kind),
            MenuCommand::EditEffect(target, kind) => {
                self.select_detail(target, super::state::ClipDetail::Effect(kind))
            }
            MenuCommand::RemoveEffect((track_id, clip_id), kind) => {
                self.edit(Command::RemoveEffect {
                    track_id,
                    clip_id,
                    kind,
                });
            }
            MenuCommand::RemoveAllEffects((track_id, clip_id)) => {
                self.edit(Command::RemoveAllEffects { track_id, clip_id });
            }
            MenuCommand::Transition(target, kind, out) => self.apply_transition(target, kind, out),
            MenuCommand::Speed((track_id, clip_id), speed) => {
                self.edit(Command::SetEffectSpeed {
                    track_id,
                    clip_id,
                    speed,
                });
            }
            MenuCommand::Transform((track_id, clip_id), transform) => {
                let mut tracks = self.editor.borrow().project().tracks().to_vec();
                if let Some(clip) = tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .and_then(|t| t.clips.iter_mut().find(|c| c.id == clip_id))
                {
                    clip.transform = transform;
                    clip.keyframes.clear();
                    self.edit(Command::ReplaceTracks(tracks));
                }
            }
            MenuCommand::RevealMedia(id) => {
                self.library_tab.set(super::state::LibraryTab::Media);
                self.sidebar.set(super::state::Sidebar::Media);
                self.media_filter.set(super::state::MediaFilter::All);
                let name = self
                    .editor
                    .borrow()
                    .project()
                    .media()
                    .iter()
                    .find(|m| m.id == id)
                    .map(|m| {
                        m.path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .unwrap_or_default();
                self.media_query.set_value(name);
                self.media_scroll.set(0.0);
                self.select_media(id);
            }
            MenuCommand::ImportSubtitles => self.subtitle_dialog(),
            MenuCommand::ExportOptions => self.export_dialog(),
            MenuCommand::QuickExport => self.quick_export(),
            MenuCommand::ExportQueue => self.open_export_queue(),
            MenuCommand::Settings => self.open_settings(),
            MenuCommand::About => {
                self.open_settings();
                self.settings_page.set(SettingsPage::About);
            }
            MenuCommand::FitTimeline => self.zoom_to_fit(),
            MenuCommand::ToggleMonitorLayout => self.toggle_monitor_layout(),
            MenuCommand::ImportTimeline => self.import_timeline_dialog(),
            MenuCommand::ExportTimeline(format) => self.export_timeline_dialog(format),
            MenuCommand::ReverseClip(target) => self.reverse_clip(target),
            MenuCommand::FreezeFrame(target) => self.freeze_frame(target),
            MenuCommand::Action(action) => self.run(action),
            MenuCommand::Seek(frame) => self.seek(frame),
            MenuCommand::PasteAt(frame) => self.paste(Some(frame)),
            MenuCommand::TitleAt(track_id, frame) => {
                if !self.add_title_at(Some((track_id, frame))) {
                    self.status.set("There is no room for a title here".into());
                }
            }
            MenuCommand::AddMarker(frame) => {
                self.edit(Command::AddMarker(frame));
            }
            MenuCommand::RemoveMarker(frame) => {
                self.edit(Command::RemoveMarker(frame));
            }
            MenuCommand::DetachAudio => self.detach_audio(),
            MenuCommand::LinkAudio => self.link_audio(),
            MenuCommand::ToggleMute => self.toggle_mute(),
            MenuCommand::AddTrack(kind) => self.add_track(kind),
            MenuCommand::RemoveTrack(track_id) => self.remove_track(track_id),
            MenuCommand::RenameTrack(track_id) => self.begin_track_rename(track_id),
            MenuCommand::LockTrack(track_id, locked) => {
                self.edit(Command::SetTrackLocked { track_id, locked });
            }
            MenuCommand::HideTrack(track_id, hidden) => {
                self.edit(Command::SetTrackHidden { track_id, hidden });
            }
            MenuCommand::MoveTrack(track_id, down) => {
                self.edit(Command::MoveTrack { track_id, down });
            }
            MenuCommand::SelectTrack(track_id) => {
                let clips = self
                    .editor
                    .borrow()
                    .project()
                    .tracks()
                    .iter()
                    .filter(|track| track.id == track_id)
                    .flat_map(|track| track.clips.iter().map(|clip| (track.id, clip.id)))
                    .collect();
                self.select_clips(clips);
            }
            MenuCommand::InsertMedia(media_id) => self.insert_media(media_id),
            MenuCommand::InsertMediaAt(media_id, frame) => {
                let track =
                    edits::compatible_track_at(self.editor.borrow().project(), media_id, frame);
                match track {
                    Ok(track) => {
                        self.insert_media_at(media_id, Some((track, frame)));
                    }
                    Err(error) => self.status.set(error),
                }
            }
            MenuCommand::ShowMedia(media_id) => self.select_media(media_id),
            MenuCommand::RelinkMedia(media_id) => self.relink_dialog(Some(media_id)),
            MenuCommand::LocateMediaFolder => self.relink_dialog(None),
            MenuCommand::RemoveMedia(media_id) => {
                if self.edit(Command::RemoveMedia(media_id)) {
                    self.selected_media.set(None);
                    self.status.set("Source removed from the project".into());
                }
            }
        }
    }

    pub fn show_bar_menu(&self, bar: BarMenu, anchor: Point, toggle: bool) {
        if toggle && self.menu.peek().is_some_and(|menu| menu.bar == Some(bar)) {
            self.close_menu();
            return;
        }
        if !toggle && !self.menu.peek().is_some_and(|menu| menu.bar.is_some()) {
            return;
        }
        let entries = match bar {
            BarMenu::File => self.file_menu_entries(),
            BarMenu::Edit => self.edit_menu_entries(),
            BarMenu::View => vec![
                MenuEntry::new(
                    "Zoom in",
                    Glyph::ZoomIn,
                    "+ / =",
                    MenuCommand::Action(Action::ZoomIn),
                )
                .enabled(self.timeline_zoom.peek() > 0),
                MenuEntry::new(
                    "Zoom out",
                    Glyph::ZoomOut,
                    "-",
                    MenuCommand::Action(Action::ZoomOut),
                )
                .enabled(self.timeline_zoom.peek() < ZOOM_SECONDS.len() - 1),
                MenuEntry::new("Fit timeline", Glyph::Expand, "", MenuCommand::FitTimeline)
                    .enabled(self.sequence_end() > 0),
                MenuEntry::new(
                    "Tabbed Source / Program",
                    Glyph::Film,
                    "",
                    MenuCommand::ToggleMonitorLayout,
                )
                .checked(self.settings.peek().tabbed_monitor),
            ],
            BarMenu::Help => vec![MenuEntry::new(
                "About Ocus",
                Glyph::Document,
                "",
                MenuCommand::About,
            )],
        };
        self.cancel_drag();
        self.menu_scroll.set(0.0);
        self.menu.set(Some(MenuState {
            path: Vec::new(),
            scroll_offsets: Vec::new(),
            focused: entries.iter().position(|e| e.enabled),
            bar: Some(bar),
            anchor,
            title: bar.label().into(),
            entries,
        }));
    }

    fn file_menu_entries(&self) -> Vec<MenuEntry> {
        let busy = self.busy.peek();
        let queue = self.export_queue.peek();
        let exporting = queue.active().is_some();
        let can_export = (!busy || queue.accepts_jobs_while_busy()) && self.sequence_end() > 0;
        let repeat = self.editor.borrow().project().last_export().is_some();
        let mut entries = vec![
            MenuEntry::new(
                "New",
                Glyph::Document,
                "Ctrl+N",
                MenuCommand::Action(Action::New),
            )
            .enabled(!busy),
            MenuEntry::new(
                "Open…",
                Glyph::Folder,
                "Ctrl+O",
                MenuCommand::Action(Action::Open),
            )
            .enabled(!busy),
            MenuEntry::new(
                "Save",
                Glyph::Save,
                "Ctrl+S",
                MenuCommand::Action(Action::Save),
            )
            .enabled(!busy),
            MenuEntry::new(
                "Save as…",
                Glyph::Save,
                "Ctrl+Shift+S",
                MenuCommand::Action(Action::SaveAs),
            )
            .enabled(!busy),
            MenuEntry::separator(),
            MenuEntry::new(
                "Import media…",
                Glyph::Import,
                "Ctrl+I",
                MenuCommand::Action(Action::Import),
            )
            .enabled(!busy),
            MenuEntry::new(
                "Import subtitles…",
                Glyph::Title,
                "",
                MenuCommand::ImportSubtitles,
            )
            .enabled(!busy),
        ];
        entries.extend(self.timeline_file_entries());
        entries.extend([
            MenuEntry::separator(),
            MenuEntry::new(
                "Export…",
                Glyph::Export,
                "Ctrl+E",
                MenuCommand::ExportOptions,
            )
            .enabled(can_export),
            MenuEntry::new(
                if exporting {
                    "Add export…"
                } else {
                    "Export again"
                },
                Glyph::Export,
                "",
                MenuCommand::QuickExport,
            )
            .enabled(can_export && (repeat || exporting)),
        ]);
        if repeat && !exporting {
            entries.push(
                MenuEntry::new(
                    "Export options…",
                    Glyph::Settings,
                    "",
                    MenuCommand::ExportOptions,
                )
                .enabled(!busy),
            );
        }
        entries.extend([
            MenuEntry::new("Queue", Glyph::List, "", MenuCommand::ExportQueue),
            MenuEntry::separator(),
            MenuEntry::new("Settings…", Glyph::Settings, "", MenuCommand::Settings),
        ]);
        entries
    }

    fn edit_menu_entries(&self) -> Vec<MenuEntry> {
        let editor = self.editor.borrow();
        let busy = self.busy.peek();
        let editable = !busy
            && !self.selected.peek().is_empty()
            && self.selected.peek().iter().all(|(id, _)| {
                editor
                    .project()
                    .tracks()
                    .iter()
                    .any(|track| track.id == *id && !track.locked)
            });
        let undo = !busy && editor.can_undo();
        let redo = !busy && editor.can_redo();
        drop(editor);
        let (detachable, linkable) = self.audio_link_state();
        let (audible, all_muted) = self.audible_selection();
        vec![
            MenuEntry::new(
                "Undo",
                Glyph::Undo,
                "Ctrl+Z",
                MenuCommand::Action(Action::Undo),
            )
            .enabled(undo),
            MenuEntry::new(
                "Redo",
                Glyph::Redo,
                "Ctrl+Shift+Z",
                MenuCommand::Action(Action::Redo),
            )
            .enabled(redo),
            MenuEntry::separator(),
            MenuEntry::new(
                "Cut",
                Glyph::Split,
                "Ctrl+X",
                MenuCommand::Action(Action::Cut),
            )
            .enabled(editable),
            MenuEntry::new(
                "Copy",
                Glyph::Copy,
                "Ctrl+C",
                MenuCommand::Action(Action::Copy),
            )
            .enabled(!busy && !self.selected.peek().is_empty()),
            MenuEntry::new(
                "Paste at playhead",
                Glyph::Import,
                "Ctrl+V",
                MenuCommand::Action(Action::Paste),
            )
            .enabled(!busy && !self.clipboard.borrow().is_empty()),
            MenuEntry::new(
                "Duplicate",
                Glyph::Copy,
                "Ctrl+D",
                MenuCommand::Action(Action::Duplicate),
            )
            .enabled(editable),
            MenuEntry::new(
                "Select all",
                Glyph::Grid,
                "Ctrl+A",
                MenuCommand::Action(Action::SelectAll),
            )
            .enabled(!busy && self.sequence_end() > 0),
            MenuEntry::separator(),
            MenuEntry::new(
                "Split at playhead",
                Glyph::Split,
                "S",
                MenuCommand::Action(Action::Split),
            )
            .enabled(editable && !self.split_targets().is_empty()),
            MenuEntry::new(
                "Reverse clip",
                Glyph::Reverse,
                "Shift+R",
                MenuCommand::Action(Action::ReverseClip),
            )
            .enabled(
                editable
                    && self.selected.peek().last().is_some_and(|clip| {
                        self.playback_reason(*clip, Playback::Reverse).is_none()
                    }),
            ),
            MenuEntry::new(
                "Add freeze frame",
                Glyph::Freeze,
                "Shift+F",
                MenuCommand::Action(Action::FreezeFrame),
            )
            .enabled(
                editable
                    && self
                        .selected
                        .peek()
                        .last()
                        .is_some_and(|clip| self.can_freeze_frame(*clip)),
            ),
            MenuEntry::new("Detach audio", Glyph::Unlink, "", MenuCommand::DetachAudio)
                .enabled(editable && detachable),
            MenuEntry::new("Link audio", Glyph::Link, "", MenuCommand::LinkAudio)
                .enabled(editable && linkable),
            MenuEntry::new(
                if all_muted {
                    "Unmute audio"
                } else {
                    "Mute audio"
                },
                Glyph::Volume,
                "",
                MenuCommand::ToggleMute,
            )
            .enabled(editable && !audible.is_empty()),
            MenuEntry::separator(),
            MenuEntry::new(
                "Delete",
                Glyph::Trash,
                "Del",
                MenuCommand::Action(Action::Delete),
            )
            .enabled(editable)
            .danger(),
            MenuEntry::new(
                "Ripple delete",
                Glyph::Ripple,
                "Shift+Del",
                MenuCommand::Action(Action::RippleDelete),
            )
            .enabled(editable)
            .danger(),
        ]
    }

    fn timeline_file_entries(&self) -> Vec<MenuEntry> {
        let busy = self.busy.peek();
        let can_export = self.sequence_end() > 0;
        vec![
            MenuEntry::new(
                "Import OTIO or EDL…",
                Glyph::Import,
                "",
                MenuCommand::ImportTimeline,
            )
            .enabled(!busy),
            MenuEntry::new(
                "Export OpenTimelineIO…",
                Glyph::Export,
                "",
                MenuCommand::ExportTimeline(Format::Otio),
            )
            .enabled(!busy && can_export),
            MenuEntry::new(
                "Export CMX3600 EDL…",
                Glyph::Export,
                "",
                MenuCommand::ExportTimeline(Format::Edl),
            )
            .enabled(!busy && can_export),
        ]
    }

    pub fn add_track(&self, kind: TrackKind) {
        let planned = edits::add_track(self.editor.borrow().project(), kind);
        if let Some((tracks, _)) = planned {
            self.edit(Command::ReplaceTracks(tracks));
        }
    }

    pub fn remove_track(&self, track_id: u64) {
        let planned = edits::remove_track(self.editor.borrow().project(), track_id);
        match planned {
            Ok(tracks) => {
                self.edit(Command::ReplaceTracks(tracks));
            }
            Err(error) => self.status.set(error),
        }
    }

    pub fn detach_audio(&self) {
        let planned = edits::detach_audio(self.editor.borrow().project(), &self.selected.peek());
        match planned {
            Some(planned) => {
                if self.edit(Command::ReplaceTracks(planned.tracks)) {
                    self.select_clips(planned.selection);
                    self.status.set("Audio detached onto its own track".into());
                }
            }
            None => self
                .status
                .set("Select a video clip with sound to detach its audio".into()),
        }
    }

    pub fn link_audio(&self) {
        let planned = edits::link_audio(self.editor.borrow().project(), &self.selected.peek());
        match planned {
            Some(planned) => {
                if self.edit(Command::ReplaceTracks(planned.tracks)) {
                    self.select_clips(planned.selection);
                    self.status.set("Audio linked to its video again".into());
                }
            }
            None => self
                .status
                .set("Select a video clip and its matching audio clip to link them".into()),
        }
    }

    /// Whether the selection contains a video clip with linked audio, and a
    /// pair that could be linked.
    pub fn audio_link_state(&self) -> (bool, bool) {
        let editor = self.editor.borrow();
        let selection = self.selected.peek();
        let detachable = selection.iter().any(|&(track_id, clip_id)| {
            editor.project().tracks().iter().any(|track| {
                track.id == track_id
                    && track
                        .clips
                        .iter()
                        .any(|clip| clip.id == clip_id && clip.linked_audio)
            })
        });
        (
            detachable,
            edits::link_audio(editor.project(), &selection).is_some(),
        )
    }

    /// Selected clips that make sound, and whether all of them are muted.
    pub(super) fn audible_selection(&self) -> (Vec<ClipRef>, bool) {
        let editor = self.editor.borrow();
        let selection = self.selected.peek();
        let clips: Vec<_> = editor
            .project()
            .tracks()
            .iter()
            .flat_map(|track| {
                track
                    .clips
                    .iter()
                    .filter(move |clip| {
                        matches!(clip.content, ClipContent::Media { .. })
                            && (track.kind == TrackKind::Audio || clip.linked_audio)
                    })
                    .map(move |clip| ((track.id, clip.id), clip.muted))
            })
            .filter(|(clip, _)| selection.contains(clip))
            .collect();
        let all_muted = !clips.is_empty() && clips.iter().all(|(_, muted)| *muted);
        (clips.into_iter().map(|(clip, _)| clip).collect(), all_muted)
    }

    pub fn toggle_mute(&self) {
        let (clips, all_muted) = self.audible_selection();
        if clips.is_empty() {
            return;
        }
        let mut tracks = self.editor.borrow().project().tracks().to_vec();
        for track in &mut tracks {
            let id = track.id;
            for clip in &mut track.clips {
                if clips.contains(&(id, clip.id)) {
                    clip.muted = !all_muted;
                }
            }
        }
        self.edit(Command::ReplaceTracks(tracks));
    }

    fn track_entries(&self, track: Option<(u64, String)>) -> Vec<MenuEntry> {
        let mut entries = vec![
            MenuEntry::new(
                "Add video track",
                Glyph::Film,
                "",
                MenuCommand::AddTrack(TrackKind::Video),
            ),
            MenuEntry::new(
                "Add audio track",
                Glyph::Music,
                "",
                MenuCommand::AddTrack(TrackKind::Audio),
            ),
        ];
        if let Some((track_id, label)) = track {
            let editor = self.editor.borrow();
            let tracks = editor.project().tracks();
            let Some(index) = tracks.iter().position(|track| track.id == track_id) else {
                return entries;
            };
            let track = &tracks[index];
            let up_is_later = track.kind == TrackKind::Video
                && self.settings.peek().video_track_order == VideoTrackOrder::Descending;
            let has_neighbor = |later: bool| {
                let candidates = if later {
                    &tracks[index + 1..]
                } else {
                    &tracks[..index]
                };
                candidates.iter().any(|other| other.kind == track.kind)
            };
            entries.push(MenuEntry::new(
                "Rename track…",
                Glyph::Title,
                "",
                MenuCommand::RenameTrack(track_id),
            ));
            entries.push(
                MenuEntry::new(
                    "Move up",
                    Glyph::ChevronUp,
                    "",
                    MenuCommand::MoveTrack(track_id, up_is_later),
                )
                .enabled(has_neighbor(up_is_later)),
            );
            entries.push(
                MenuEntry::new(
                    "Move down",
                    Glyph::ChevronDown,
                    "",
                    MenuCommand::MoveTrack(track_id, !up_is_later),
                )
                .enabled(has_neighbor(!up_is_later)),
            );
            entries.push(MenuEntry::new(
                if track.locked {
                    "Unlock track"
                } else {
                    "Lock track"
                },
                Glyph::Lock,
                "",
                MenuCommand::LockTrack(track_id, !track.locked),
            ));
            entries.push(MenuEntry::new(
                match (track.kind, track.hidden) {
                    (TrackKind::Audio, false) => "Mute track",
                    (TrackKind::Audio, true) => "Unmute track",
                    (TrackKind::Video, false) => "Hide track",
                    (TrackKind::Video, true) => "Show track",
                    (TrackKind::Effects, _) => return Vec::new(),
                },
                if track.kind == TrackKind::Audio {
                    Glyph::Volume
                } else {
                    Glyph::Eye
                },
                "",
                MenuCommand::HideTrack(track_id, !track.hidden),
            ));
            entries.push(MenuEntry::separator());
            drop(editor);
            let removable = edits::remove_track(self.editor.borrow().project(), track_id).is_ok();
            entries.push(MenuEntry::new(
                format!("Select all on {label}"),
                Glyph::List,
                "",
                MenuCommand::SelectTrack(track_id),
            ));
            entries.push(MenuEntry::separator());
            entries.push(
                MenuEntry::new(
                    format!("Delete track {label}"),
                    Glyph::Trash,
                    "",
                    MenuCommand::RemoveTrack(track_id),
                )
                .enabled(removable)
                .danger(),
            );
        }
        entries
    }

    /// Opens the track menu at the pointer, for toolbar buttons.
    pub fn open_tracks_menu(&self) {
        let entries = self.track_entries(None);
        self.open_menu(self.pointer.get(), "Tracks", entries);
    }

    /// Opens the right-click menu for whatever is under `point` (window
    /// coordinates) on the timeline: a clip, a gap, or a track header.
    pub fn open_timeline_menu(&self, point: Point) {
        let (geometry, order) = self.timeline_geometry(self.editor.borrow().project());
        if point.y < geometry.top() && point.x >= geometry.left() {
            let markers: Vec<u64> = {
                let editor = self.editor.borrow();
                editor
                    .project()
                    .markers()
                    .iter()
                    .map(|marker| marker.frame)
                    .collect()
            };
            let entries = match geometry.marker_near(&markers, point.x) {
                Some(frame) => vec![
                    MenuEntry::new("Go to marker", Glyph::Locate, "", MenuCommand::Seek(frame)),
                    MenuEntry::new(
                        "Remove marker",
                        Glyph::Trash,
                        "",
                        MenuCommand::RemoveMarker(frame),
                    ),
                ],
                None => vec![MenuEntry::new(
                    "Add marker here",
                    Glyph::Marker,
                    "",
                    MenuCommand::AddMarker(geometry.frame_at(point.x).max(0.0).round() as u64),
                )],
            };
            self.open_menu(point, "Marker", entries);
            return;
        }
        let Some(track_index) = geometry
            .lane_at(point.y)
            .filter(|_| point.y >= geometry.top())
            .and_then(|row| order.get(row).copied())
        else {
            return;
        };
        let (track_id, kind, label, locked, hit) = {
            let editor = self.editor.borrow();
            let tracks = editor.project().tracks();
            let Some(track) = tracks.get(track_index) else {
                return;
            };
            let number = tracks[..=track_index]
                .iter()
                .filter(|t| t.kind == track.kind)
                .count();
            let label = format!(
                "{}{number}",
                if track.kind == TrackKind::Video {
                    "V"
                } else {
                    "A"
                }
            );
            let label = track.display_name(&label);
            let frame = geometry.frame_at(point.x).max(0.0) as u64;
            let hit = (point.x >= geometry.left())
                .then(|| {
                    track
                        .clips
                        .iter()
                        .find(|clip| {
                            clip.start_frame <= frame
                                && frame - clip.start_frame < clip.duration_frames
                        })
                        .map(|clip| (track.id, clip.id))
                })
                .flatten();
            (track.id, track.kind, label, track.locked, hit)
        };
        if point.x < geometry.left() || locked && hit.is_none() {
            let entries = self.track_entries(Some((track_id, label.clone())));
            self.open_menu(point, format!("Track {label}"), entries);
            return;
        }
        let frame = geometry.frame_at(point.x).max(0.0).round() as u64;
        let can_paste = !self.clipboard.borrow().is_empty();
        let Some(clip) = hit else {
            let mut entries = vec![
                MenuEntry::new("Paste here", Glyph::Import, "", MenuCommand::PasteAt(frame))
                    .enabled(can_paste),
            ];
            if kind == TrackKind::Video {
                entries.push(MenuEntry::new(
                    "Add title here",
                    Glyph::Title,
                    "",
                    MenuCommand::TitleAt(track_id, frame),
                ));
            }
            entries.push(MenuEntry::new(
                "Move playhead here",
                Glyph::Locate,
                "",
                MenuCommand::Seek(frame),
            ));
            entries.push(MenuEntry::new(
                "Select all",
                Glyph::Grid,
                "Ctrl A",
                MenuCommand::Action(Action::SelectAll),
            ));
            entries.push(MenuEntry::separator());
            entries.extend(self.track_entries(Some((track_id, label.clone()))));
            self.open_menu(point, format!("Track {label}"), entries);
            return;
        };
        self.select_menu_clip(clip);
        let count = self.selected.peek().len();
        let entries = self.clip_menu_entries(clip, can_paste);
        let title = if count == 1 {
            label_of_clip(self, clip)
        } else {
            format!("{count} clips")
        };
        self.open_menu(point, title, entries);
    }

    fn select_menu_clip(&self, target: ClipRef) {
        if !self.selected.peek().contains(&target) {
            self.select_clip(Some(target));
            if !self.selected.peek().contains(&target) {
                self.selected_detail.set(None);
                self.selected.set(vec![target]);
            }
        }
    }

    pub fn open_effect_menu(&self, target: ClipRef, kind: EffectKind, point: Point) {
        let blocked = {
            let editor = self.editor.borrow();
            let Ok(target) = editor.project().effect_target(target.0, target.1) else {
                return;
            };
            if !target.clip.effect_stack.contains(&kind) {
                return;
            }
            target.track.locked || self.busy.peek()
        };
        self.select_menu_clip(target);
        self.open_menu(
            point,
            kind.label(),
            vec![
                MenuEntry::new(
                    "Edit",
                    Glyph::Settings,
                    "",
                    MenuCommand::EditEffect(target, kind),
                )
                .enabled(!blocked),
                MenuEntry::new(
                    "Remove",
                    Glyph::Trash,
                    "",
                    MenuCommand::RemoveEffect(target, kind),
                )
                .enabled(!blocked)
                .danger(),
            ],
        );
    }

    fn clip_menu_entries(&self, target: ClipRef, can_paste: bool) -> Vec<MenuEntry> {
        let editor = self.editor.borrow();
        let project = editor.project();
        let Some(track) = project.tracks().iter().find(|t| t.id == target.0) else {
            return Vec::new();
        };
        let Some(clip) = track.clips.iter().find(|c| c.id == target.1) else {
            return Vec::new();
        };
        let blocked = track.locked || self.busy.peek();
        let resolved = project.effect_target(target.0, target.1).ok();
        let mut entries = vec![
            MenuEntry::new(
                "Cut",
                Glyph::Split,
                "Ctrl X",
                MenuCommand::Action(Action::Cut),
            )
            .enabled(!blocked),
            MenuEntry::new(
                "Copy",
                Glyph::Copy,
                "Ctrl C",
                MenuCommand::Action(Action::Copy),
            ),
            MenuEntry::new(
                "Paste at playhead",
                Glyph::Import,
                "Ctrl V",
                MenuCommand::Action(Action::Paste),
            )
            .enabled(!blocked && can_paste),
            MenuEntry::new(
                "Duplicate",
                Glyph::Copy,
                "Ctrl D",
                MenuCommand::Action(Action::Duplicate),
            )
            .enabled(!blocked),
            MenuEntry::new(
                "Split at playhead",
                Glyph::Split,
                "S",
                MenuCommand::Action(Action::Split),
            )
            .enabled(!blocked && !self.split_targets().is_empty()),
            MenuEntry::separator(),
        ];
        if let Some(resolved) = resolved {
            let mut effects = Vec::new();
            for (category, label) in [
                (EffectCategory::Video, "Video"),
                (EffectCategory::Audio, "Audio"),
            ] {
                let group: Vec<_> = EffectKind::ALL
                    .into_iter()
                    .filter(|kind| {
                        !kind.is_timed()
                            && kind.categories().contains(&category)
                            && compatible(*kind, resolved).is_ok()
                    })
                    .map(|kind| {
                        let applied = clip.effect_stack.contains(&kind);
                        MenuEntry::new(
                            kind.label(),
                            Glyph::Plus,
                            "",
                            MenuCommand::ApplyEffect(target, kind),
                        )
                        .checked(applied)
                        .enabled(!blocked && !applied)
                    })
                    .collect();
                if !group.is_empty() {
                    effects.push(MenuEntry {
                        label: label.into(),
                        ..MenuEntry::separator()
                    });
                    effects.extend(group);
                }
            }
            if !effects.is_empty() {
                entries
                    .push(MenuEntry::submenu("Add effect", Glyph::Plus, effects).enabled(!blocked));
            }
        }
        if track.kind == TrackKind::Video {
            let transitions = [("In", false), ("Out", true)]
                .into_iter()
                .flat_map(|(side, out)| {
                    [
                        ("Fade", TransitionKind::Fade),
                        ("Dissolve", TransitionKind::Dissolve),
                        ("Slide", TransitionKind::Slide),
                    ]
                    .map(|(label, kind)| {
                        MenuEntry::new(
                            format!("{side}: {label}"),
                            Glyph::ChevronRight,
                            "",
                            MenuCommand::Transition(target, kind, out),
                        )
                        .enabled(!blocked && project.can_transition_at(target.0, target.1, out))
                    })
                })
                .collect();
            entries.push(
                MenuEntry::submenu("Add transition", Glyph::ChevronRight, transitions)
                    .enabled(!blocked),
            );
        }
        if !clip.effect_stack.is_empty() {
            let mut effects: Vec<_> = clip
                .effect_stack
                .iter()
                .map(|&kind| {
                    MenuEntry::submenu(
                        kind.label(),
                        Glyph::Settings,
                        vec![
                            MenuEntry::new(
                                "Edit",
                                Glyph::Settings,
                                "",
                                MenuCommand::EditEffect(target, kind),
                            )
                            .enabled(!blocked),
                            MenuEntry::new(
                                "Remove",
                                Glyph::Trash,
                                "",
                                MenuCommand::RemoveEffect(target, kind),
                            )
                            .enabled(!blocked)
                            .danger(),
                        ],
                    )
                    .enabled(!blocked)
                })
                .collect();
            effects.push(MenuEntry::separator());
            effects.push(
                MenuEntry::new(
                    "Remove all effects",
                    Glyph::Trash,
                    "",
                    MenuCommand::RemoveAllEffects(target),
                )
                .enabled(!blocked)
                .danger(),
            );
            entries.push(MenuEntry::submenu("Effects", Glyph::Settings, effects).enabled(!blocked));
        }
        if track.kind == TrackKind::Video
            && resolved.is_some_and(|r| r.media.kind != MediaKind::Audio)
        {
            let offset = (1.0 - 0.30) / 2.0 - 0.04;
            let corners = [
                ("Top left", -offset, -offset),
                ("Top right", offset, -offset),
                ("Bottom left", -offset, offset),
                ("Bottom right", offset, offset),
            ];
            entries.push(
                MenuEntry::submenu(
                    "Picture in picture",
                    Glyph::Picture,
                    corners
                        .into_iter()
                        .map(|(label, x, y)| {
                            MenuEntry::new(
                                label,
                                Glyph::Picture,
                                "",
                                MenuCommand::Transform(
                                    target,
                                    crate::timeline::Transform {
                                        scale: 0.30,
                                        x,
                                        y,
                                        ..Default::default()
                                    },
                                ),
                            )
                            .enabled(!blocked)
                        })
                        .collect(),
                )
                .enabled(!blocked),
            );
            entries.push(
                MenuEntry::new(
                    "Reset transform",
                    Glyph::Undo,
                    "",
                    MenuCommand::Transform(target, Default::default()),
                )
                .enabled(!blocked && (!clip.transform.is_identity() || !clip.keyframes.is_empty())),
            );
        }
        if resolved.is_some_and(|r| compatible(EffectKind::Reverse, r).is_ok()) {
            entries.push(
                MenuEntry::new(
                    "Reverse",
                    Glyph::Reverse,
                    "Shift R",
                    MenuCommand::ReverseClip(target),
                )
                .checked(clip.playback == Playback::Reverse)
                .enabled(!blocked),
            );
        }
        if resolved
            .is_some_and(|r| track.kind == TrackKind::Video && r.media.kind == MediaKind::Video)
        {
            entries.push(
                MenuEntry::new(
                    "Add freeze frame",
                    Glyph::Freeze,
                    "Shift F",
                    MenuCommand::FreezeFrame(target),
                )
                .enabled(!blocked && self.can_freeze_frame(target)),
            );
        }
        if resolved.is_some_and(|r| compatible(EffectKind::Speed, r).is_ok()) {
            entries.push(
                MenuEntry::submenu(
                    "Speed",
                    Glyph::ChevronRight,
                    [0.25, 0.5, 1.0, 1.5, 2.0, 4.0]
                        .into_iter()
                        .map(|speed| {
                            MenuEntry::new(
                                format!("{speed}×"),
                                Glyph::ChevronRight,
                                "",
                                MenuCommand::Speed(target, speed),
                            )
                            .checked(clip.speed == speed)
                            .enabled(
                                !blocked
                                    && (editor.can_set_clip_speed(target.0, target.1, speed)
                                        || speed == clip.speed
                                            && !clip.effect_stack.contains(&EffectKind::Speed)),
                            )
                        })
                        .collect(),
                )
                .enabled(!blocked),
            );
        }
        drop(editor);
        let (detachable, linkable) = self.audio_link_state();
        let (audible, all_muted) = self.audible_selection();
        if detachable {
            entries.push(
                MenuEntry::new("Detach audio", Glyph::Unlink, "", MenuCommand::DetachAudio)
                    .enabled(!blocked),
            );
        }
        if linkable {
            entries.push(
                MenuEntry::new("Link audio", Glyph::Link, "", MenuCommand::LinkAudio)
                    .enabled(!blocked),
            );
        }
        if !audible.is_empty() {
            entries.push(
                MenuEntry::new(
                    if all_muted {
                        "Unmute audio"
                    } else {
                        "Mute audio"
                    },
                    Glyph::Mute,
                    "",
                    MenuCommand::ToggleMute,
                )
                .enabled(!blocked),
            );
        }
        let editor = self.editor.borrow();
        if let Some(media) = editor
            .project()
            .tracks()
            .iter()
            .find(|t| t.id == target.0)
            .and_then(|t| t.clips.iter().find(|c| c.id == target.1))
            .and_then(|c| {
                if let ClipContent::Media { media_id } = c.content {
                    Some(media_id)
                } else {
                    None
                }
            })
        {
            entries.push(MenuEntry::separator());
            entries.push(MenuEntry::new(
                "Reveal in media bin",
                Glyph::Locate,
                "",
                MenuCommand::RevealMedia(media),
            ));
        }
        entries.push(MenuEntry::separator());
        entries.push(
            MenuEntry::new(
                "Delete",
                Glyph::Trash,
                "Del",
                MenuCommand::Action(Action::Delete),
            )
            .enabled(!blocked)
            .danger(),
        );
        entries.push(
            MenuEntry::new(
                "Ripple delete",
                Glyph::Ripple,
                "Shift Del",
                MenuCommand::Action(Action::RippleDelete),
            )
            .enabled(!blocked)
            .danger(),
        );
        entries
    }

    pub fn open_media_menu(&self, media_id: u64, point: Point) {
        let editor = self.editor.borrow();
        let project = editor.project();
        let Some(media) = project.media().iter().find(|media| media.id == media_id) else {
            return;
        };
        let name = media.path.file_name().map_or_else(
            || "Source".into(),
            |name| name.to_string_lossy().into_owned(),
        );
        let insertable = super::state::media_frames(
            media,
            (
                project.settings().frame_rate.numerator,
                project.settings().frame_rate.denominator,
            ),
        )
        .is_some();
        let used = project
            .tracks()
            .iter()
            .flat_map(|track| &track.clips)
            .any(|clip| clip.content == ClipContent::Media { media_id });
        drop(editor);
        let playhead = self.program.position.peek();
        self.open_menu(
            point,
            name,
            vec![
                MenuEntry::new(
                    "Insert at end",
                    Glyph::Plus,
                    "",
                    MenuCommand::InsertMedia(media_id),
                )
                .enabled(insertable),
                MenuEntry::new(
                    "Insert at playhead",
                    Glyph::Locate,
                    "",
                    MenuCommand::InsertMediaAt(media_id, playhead),
                )
                .enabled(insertable),
                MenuEntry::new(
                    "Open in source monitor",
                    Glyph::Play,
                    "",
                    MenuCommand::ShowMedia(media_id),
                ),
                MenuEntry::new(
                    "Relink file…",
                    Glyph::Locate,
                    "",
                    MenuCommand::RelinkMedia(media_id),
                )
                .enabled(self.missing_media.peek().contains(&media_id)),
                MenuEntry::new(
                    "Locate folder…",
                    Glyph::Locate,
                    "",
                    MenuCommand::LocateMediaFolder,
                )
                .enabled(self.missing_media.peek().contains(&media_id)),
                MenuEntry::separator(),
                MenuEntry::new(
                    "Remove from project",
                    Glyph::Trash,
                    "",
                    MenuCommand::RemoveMedia(media_id),
                )
                .enabled(!used)
                .danger(),
            ],
        );
    }
}

fn label_of_clip(state: &UiState, (track_id, clip_id): ClipRef) -> String {
    let editor = state.editor.borrow();
    let project = editor.project();
    let clip = project
        .tracks()
        .iter()
        .find(|track| track.id == track_id)
        .and_then(|track| track.clips.iter().find(|clip| clip.id == clip_id));
    match clip.map(|clip| &clip.content) {
        Some(ClipContent::Title(title)) => title.text.clone(),
        Some(ClipContent::Media { media_id }) => project
            .media()
            .iter()
            .find(|media| media.id == *media_id)
            .and_then(|media| media.path.file_name())
            .map_or_else(|| "Clip".into(), |name| name.to_string_lossy().into_owned()),
        None => "Clip".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Media;
    use crate::timeline::Clip;
    use crate::timeline::Transform;
    use creamui::core::Rect;
    use std::collections::HashSet;

    fn press_space(state: &UiState) {
        let (_, action) = shortcuts()
            .into_iter()
            .find(|(shortcut, _)| shortcut.key == Key::Char(' '))
            .unwrap();
        state.run(action);
    }

    fn clip_menu_state(kind: MediaKind) -> UiState {
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 400.0,
        });
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "scene.mp4".into(),
            kind,
            duration_us: (kind != MediaKind::Image).then_some(6_000_000),
            has_audio: kind != MediaKind::Image,
        })));
        state.insert_media(1);
        state
    }

    fn menu_entry<'a>(entries: &'a [MenuEntry], label: &str) -> &'a MenuEntry {
        entries
            .iter()
            .find(|entry| entry.label == label)
            .unwrap_or_else(|| panic!("Missing {label}"))
    }

    #[test]
    fn clip_menu_contents_follow_media_compatibility_and_lock_state() {
        for kind in [MediaKind::Video, MediaKind::Image, MediaKind::Audio] {
            let state = clip_menu_state(kind);
            let target = state.primary_clip().unwrap();
            let entries = state.clip_menu_entries(target, false);
            let bottom = &entries[entries.len() - 4..];
            assert_eq!(bottom[0].label, "Reveal in media bin");
            assert_eq!(bottom[1], MenuEntry::separator());
            assert_eq!(bottom[2].label, "Delete");
            assert_eq!(bottom[3].label, "Ripple delete");
            assert!(bottom[2].danger && bottom[3].danger);
            for label in [
                "Cut",
                "Copy",
                "Duplicate",
                "Split at playhead",
                "Delete",
                "Ripple delete",
                "Reveal in media bin",
            ] {
                menu_entry(&entries, label);
            }
            assert!(!menu_entry(&entries, "Paste at playhead").enabled);
            let effects = entries.iter().find(|e| e.label == "Add effect");
            assert_eq!(effects.is_some(), kind != MediaKind::Image);
            if let Some(effects) = effects {
                assert!(
                    !effects
                        .children
                        .iter()
                        .any(|e| e.label == "Sepia" || e.label == "Fades")
                );
            }
            assert_eq!(
                entries.iter().any(|e| e.label == "Reverse"),
                kind != MediaKind::Image
            );
            assert_eq!(
                entries.iter().any(|e| e.label == "Speed"),
                kind != MediaKind::Image
            );
            assert_eq!(
                entries.iter().any(|e| e.label == "Picture in picture"),
                kind != MediaKind::Audio
            );
            assert_eq!(
                entries.iter().any(|e| e.label == "Add transition"),
                kind != MediaKind::Audio
            );
            assert!(!entries.iter().any(|e| e.label == "Effects"));
            assert!(state.edit(Command::SetTrackLocked {
                track_id: target.0,
                locked: true
            }));
            let locked = state.clip_menu_entries(target, true);
            for label in ["Cut", "Duplicate", "Delete"] {
                assert!(!menu_entry(&locked, label).enabled, "{kind:?}: {label}");
            }
            if effects.is_some() {
                assert!(!menu_entry(&locked, "Add effect").enabled);
            }
            assert!(menu_entry(&locked, "Copy").enabled);
        }
        let state = UiState::new();
        assert!(state.add_title());
        let entries = state.clip_menu_entries(state.primary_clip().unwrap(), false);
        assert!(!entries.iter().any(|e| matches!(
            e.label.as_str(),
            "Add effect" | "Reverse" | "Speed" | "Picture in picture" | "Reset transform"
        )));
        assert_eq!(menu_entry(&entries, "Add transition").children.len(), 6);
    }

    #[test]
    fn submenu_keyboard_navigation_keeps_parent_and_skips_disabled_rows() {
        let state = clip_menu_state(MediaKind::Video);
        let target = state.primary_clip().unwrap();
        let entries = state.clip_menu_entries(target, false);
        let add = entries
            .iter()
            .position(|e| e.label == "Add effect")
            .unwrap();
        state.open_menu(Point::default(), "Clip", entries.clone());
        state.open_submenu(vec![usize::MAX]);
        assert!(state.menu.peek().unwrap().path.is_empty());
        for _ in 0..entries[..add].iter().filter(|e| e.enabled).count() {
            state.run(Action::MenuDown);
        }
        assert_eq!(state.menu.peek().unwrap().focused, Some(add));
        let frame = state.program.position.peek();
        state.run(Action::StepForward);
        let menu = state.menu.peek().unwrap();
        assert_eq!(menu.entries, entries);
        assert_eq!(menu.path, [add]);
        assert!(menu.entries[add].children[menu.focused.unwrap()].enabled);
        state.run(Action::MenuUp);
        let menu = state.menu.peek().unwrap();
        assert!(menu.entries[add].children[menu.focused.unwrap()].enabled);
        state.run(Action::StepBack);
        assert_eq!(state.menu.peek().unwrap().focused, Some(add));
        assert!(state.menu.peek().unwrap().path.is_empty());
        state.run(Action::MenuActivate);
        state.run(Action::Escape);
        assert!(state.menu.peek().unwrap().path.is_empty());
        state.run(Action::Escape);
        assert!(state.menu.peek().is_none());
        assert_eq!(state.program.position.peek(), frame);
    }

    #[test]
    fn submenu_effect_application_and_remove_all_each_undo_once() {
        let state = clip_menu_state(MediaKind::Video);
        let target = state.primary_clip().unwrap();
        let before = state.editor.borrow().project().clone();
        let entries = state.clip_menu_entries(target, false);
        let add = entries
            .iter()
            .position(|e| e.label == "Add effect")
            .unwrap();
        state.open_menu(Point::default(), "Clip", entries);
        state.open_submenu(vec![add]);
        let reverse = state.menu.peek().unwrap().entries[add]
            .children
            .iter()
            .position(|e| e.label == "Reverse")
            .unwrap();
        while state.menu.peek().unwrap().focused != Some(reverse) {
            state.run(Action::MenuDown);
        }
        state.run(Action::MenuActivate);
        assert!(state.menu.peek().is_none());
        let after = state.editor.borrow().project().clone();
        assert_eq!(
            after
                .effect_target(target.0, target.1)
                .unwrap()
                .clip
                .effect_stack,
            [EffectKind::Reverse]
        );
        state.undo();
        assert_eq!(state.editor.borrow().project(), &before);
        state.redo();
        assert_eq!(state.editor.borrow().project(), &after);
        let entries = state.clip_menu_entries(target, false);
        let reverse = menu_entry(&menu_entry(&entries, "Add effect").children, "Reverse");
        assert!(reverse.checked && !reverse.enabled);
        state.run_menu(MenuCommand::Speed(target, 2.0));
        let before = state.editor.borrow().project().clone();
        let entries = state.clip_menu_entries(target, false);
        let command = menu_entry(
            &menu_entry(&entries, "Effects").children,
            "Remove all effects",
        )
        .command
        .unwrap();
        state.run_menu(command);
        assert!(
            state
                .editor
                .borrow()
                .project()
                .effect_target(target.0, target.1)
                .unwrap()
                .clip
                .effect_stack
                .is_empty()
        );
        state.undo();
        assert_eq!(state.editor.borrow().project(), &before);
        state.redo();
        assert!(
            state
                .editor
                .borrow()
                .project()
                .effect_target(target.0, target.1)
                .unwrap()
                .clip
                .effect_stack
                .is_empty()
        );
    }

    #[test]
    fn clip_menu_pip_reset_speed_reverse_and_transition_use_shared_commands() {
        let state = clip_menu_state(MediaKind::Video);
        let target = state.primary_clip().unwrap();
        let original = state.editor.borrow().project().clone();
        let entries = state.clip_menu_entries(target, false);
        state.run_menu(
            menu_entry(
                &menu_entry(&entries, "Picture in picture").children,
                "Bottom right",
            )
            .command
            .unwrap(),
        );
        let clip = state
            .editor
            .borrow()
            .project()
            .effect_target(target.0, target.1)
            .unwrap()
            .clip
            .clone();
        assert_eq!(clip.transform.scale, 0.30);
        assert!((clip.transform.x - 0.31).abs() < 0.0001);
        assert_eq!(clip.transform.x, clip.transform.y);
        state.undo();
        assert_eq!(state.editor.borrow().project(), &original);
        state.redo();
        let entries = state.clip_menu_entries(target, false);
        state.run_menu(menu_entry(&entries, "Reset transform").command.unwrap());
        assert!(
            state
                .editor
                .borrow()
                .project()
                .effect_target(target.0, target.1)
                .unwrap()
                .clip
                .transform
                .is_identity()
        );
        state.run_menu(MenuCommand::Speed(target, 1.0));
        state.run_menu(MenuCommand::Speed(target, 2.0));
        assert_eq!(
            state
                .editor
                .borrow()
                .project()
                .effect_target(target.0, target.1)
                .unwrap()
                .clip
                .effect_stack,
            [EffectKind::Speed]
        );
        state.run_menu(MenuCommand::ReverseClip(target));
        assert!(menu_entry(&state.clip_menu_entries(target, false), "Reverse").checked);
        state.insert_media(1);
        state.select_clip(Some(target));
        let entries = state.clip_menu_entries(target, false);
        state.run_menu(
            menu_entry(
                &menu_entry(&entries, "Add transition").children,
                "Out: Slide",
            )
            .command
            .unwrap(),
        );
        let clip = state
            .editor
            .borrow()
            .project()
            .effect_target(target.0, target.1)
            .unwrap()
            .clip
            .clone();
        assert_eq!(
            clip.transition_out.unwrap(),
            Transition {
                kind: TransitionKind::Slide,
                direction: SlideDirection::Right,
                duration_frames: 15
            }
        );
        assert!(
            state.selected_detail.peek()
                == Some((target, super::super::state::ClipDetail::Transition(true)))
        );
    }

    #[test]
    fn right_click_preserves_multi_selection_and_chip_menu_focuses_or_removes() {
        let state = clip_menu_state(MediaKind::Video);
        let first = state.primary_clip().unwrap();
        state.run(Action::Duplicate);
        let second = state.primary_clip().unwrap();
        state.select_clips(vec![first, second]);
        let point = Point {
            x: state
                .timeline_geometry(state.editor.borrow().project())
                .0
                .left()
                + 10.0,
            y: state.test_lane_center(first.0),
        };
        state.open_timeline_menu(point);
        assert_eq!(state.selected.peek(), [first, second]);
        state.select_clip(Some(second));
        state.open_timeline_menu(point);
        assert_eq!(state.selected.peek(), [first]);
        state.apply_effect(first, EffectKind::Sepia);
        state.open_effect_menu(first, EffectKind::Sepia, point);
        let menu = state.menu.peek().unwrap();
        assert_eq!(
            menu.entries
                .iter()
                .map(|e| e.label.as_str())
                .collect::<Vec<_>>(),
            ["Edit", "Remove"]
        );
        state.run_menu(menu.entries[0].command.unwrap());
        assert!(
            state.selected_detail.peek()
                == Some((
                    first,
                    super::super::state::ClipDetail::Effect(EffectKind::Sepia)
                ))
        );
        state.open_effect_menu(first, EffectKind::Sepia, point);
        state.run_menu(state.menu.peek().unwrap().entries[1].command.unwrap());
        assert!(state.selected_detail.peek().is_none());
        state.open_effect_menu(first, EffectKind::Sepia, point);
        assert!(state.menu.peek().is_none());
        assert!(state.edit(Command::SetTrackLocked {
            track_id: first.0,
            locked: true
        }));
        state.open_timeline_menu(point);
        assert_eq!(state.selected.peek(), [first]);
        assert!(!menu_entry(&state.menu.peek().unwrap().entries, "Delete").enabled);
    }

    fn playback_state() -> (UiState, tempfile::NamedTempFile) {
        let state = UiState::new();
        let source = tempfile::NamedTempFile::new().unwrap();
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: source.path().into(),
            kind: MediaKind::Audio,
            duration_us: Some(2_000_000),
            has_audio: true,
        })));
        state.insert_media(1);
        state.select_media(1);
        (state, source)
    }

    #[test]
    fn view_menu_and_shortcut_switch_monitor_layout_and_space_target() {
        let (state, _source) = playback_state();
        let point = Point { x: 0.0, y: 46.0 };
        state.show_bar_menu(BarMenu::View, point, true);
        let menu = state.menu.peek().unwrap();
        let toggle = menu_entry(&menu.entries, "Tabbed Source / Program");
        assert!(!toggle.checked);
        state.run_menu(toggle.command.unwrap());
        state.show_bar_menu(BarMenu::View, point, true);
        assert!(
            menu_entry(
                &state.menu.peek().unwrap().entries,
                "Tabbed Source / Program"
            )
            .checked
        );
        state.close_menu();

        state.select_media(1);
        assert!(state.visible_monitor.peek() == PlaybackMonitor::Source);
        state.run(Action::PlayPauseLastMonitor);
        assert!(state.source.playing.peek());
        state.run(Action::SwitchMonitor);
        assert!(state.visible_monitor.peek() == PlaybackMonitor::Program);
        assert!(!state.source.playing.peek());
        state.run(Action::PlayPauseLastMonitor);
        assert!(state.program.playing.peek());
        state.run(Action::PlayPauseLastMonitor);
        assert!(!state.program.playing.peek());
        state.toggle_monitor_layout();
        assert!(!state.settings.peek().tabbed_monitor);
    }

    #[test]
    fn timeline_files_menu_can_import_empty_projects_and_export_populated_ones() {
        let empty = UiState::new();
        let (populated, _source) = playback_state();
        for (state, can_export) in [(&empty, false), (&populated, true)] {
            state.show_bar_menu(BarMenu::File, Point { x: 0.0, y: 46.0 }, true);
            let menu = state.menu.peek().unwrap();
            let actions: Vec<_> = menu
                .entries
                .iter()
                .filter_map(|row| {
                    row.command
                        .filter(|command| {
                            matches!(
                                command,
                                MenuCommand::ImportTimeline | MenuCommand::ExportTimeline(_)
                            )
                        })
                        .map(|command| (command, row.enabled))
                })
                .collect();
            assert_eq!(
                actions,
                [
                    (MenuCommand::ImportTimeline, true),
                    (MenuCommand::ExportTimeline(Format::Otio), can_export),
                    (MenuCommand::ExportTimeline(Format::Edl), can_export),
                ]
            );
        }
    }

    #[test]
    fn space_resumes_the_paused_source_instead_of_starting_program() {
        let (state, _source) = playback_state();
        state.play_source();
        assert!(state.source.playing.peek());
        state.pause_source();

        press_space(&state);
        assert_eq!(
            (state.source.playing.peek(), state.program.playing.peek()),
            (true, false)
        );
        press_space(&state);
        assert!(!state.source.playing.peek());
    }

    #[test]
    fn space_follows_seeks_between_source_and_program() {
        let (state, _source) = playback_state();
        press_space(&state);
        assert!(state.program.playing.peek());

        state.seek_source(15);
        press_space(&state);
        assert!(state.source.playing.peek());
        assert_eq!(state.source.position.peek(), 15);
        assert!(!state.program.playing.peek());

        state.seek(20);
        press_space(&state);
        assert!(state.program.playing.peek());
        assert_eq!(state.program.position.peek(), 20);
        assert!(!state.source.playing.peek());
    }

    #[test]
    fn space_falls_back_to_program_when_source_is_cleared() {
        let (state, _source) = playback_state();
        state.insert_media(1);
        state.seek_source(15);
        state.select_clip(None);
        assert!(state.source_range().is_none());

        press_space(&state);
        assert!(state.program.playing.peek());
        assert!(!state.source.playing.peek());
    }

    fn second_step_state(fps: (u32, u32), duration: u64) -> UiState {
        let state = UiState::new();
        let mut fixture = serde_json::to_value(state.editor.borrow().project()).unwrap();
        fixture["settings"]["frame_rate"] = serde_json::json!({
            "numerator": fps.0,
            "denominator": fps.1,
        });
        let project = serde_json::from_value(fixture).unwrap();
        *state.editor.borrow_mut() = crate::project::Editor::new(project);
        if duration > 0 {
            assert!(state.add_title());
            assert!(state.edit(Command::Trim {
                track_id: 0,
                clip_id: 1,
                start_frame: 0,
                source_start_frame: 0,
                duration_frames: duration,
            }));
        }
        state
    }

    #[test]
    fn second_seek_fractional_rate_rounds_to_nearest_frame() {
        let state = second_step_state((30_000, 1001), 3000);
        state.run(Action::SecondForward);
        assert_eq!(state.program.position.peek(), 30);
        state.run(Action::SecondBack);
        assert_eq!(state.program.position.peek(), 0);
    }

    #[test]
    fn second_seek_sixty_jump_probe() {
        let state = second_step_state((30_000, 1001), 3000);
        for _ in 0..60 {
            state.run(Action::SecondForward);
        }
        let frame = state.program.position.peek();
        println!(
            "60 SecondForward at 30000/1001: frame {frame}, {:.2} s",
            frame as f64 * 1001.0 / 30_000.0
        );
        assert_eq!(frame, 1800);
    }

    #[test]
    fn second_seek_integer_rates_and_minimum_frame_are_unchanged() {
        for (fps, step) in [((25, 1), 25), ((30, 1), 30), ((1, 3), 1)] {
            let state = second_step_state(fps, 3000);
            state.run(Action::SecondForward);
            assert_eq!(state.program.position.peek(), step);
            state.run(Action::SecondBack);
            assert_eq!(state.program.position.peek(), 0);
        }
    }

    #[test]
    fn second_seek_clamps_at_start_end_and_empty_sequence() {
        let state = second_step_state((30_000, 1001), 100);
        state.run(Action::SecondBack);
        assert_eq!(state.program.position.peek(), 0);
        state.seek(10);
        state.run(Action::SecondBack);
        assert_eq!(state.program.position.peek(), 0);
        state.seek(90);
        state.run(Action::SecondForward);
        assert_eq!(state.program.position.peek(), 99);
        state.run(Action::SecondForward);
        assert_eq!(state.program.position.peek(), 99);

        let empty = second_step_state((30_000, 1001), 0);
        empty.run(Action::SecondForward);
        assert_eq!(empty.program.position.peek(), 0);
        empty.run(Action::SecondBack);
        assert_eq!(empty.program.position.peek(), 0);
    }

    fn starts(state: &UiState, track: usize) -> Vec<u64> {
        state.editor.borrow().project().tracks()[track]
            .clips
            .iter()
            .map(|clip| clip.start_frame)
            .collect()
    }

    #[test]
    fn playhead_split_skips_locked_video_and_splits_unselected_audio_tracks() {
        let state = UiState::new();
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "/tmp/footage.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(3_000_000),
            has_audio: true,
        })));
        for track_id in [0, 2, 3] {
            assert!(state.edit(Command::InsertClip {
                track_id,
                clip: Box::new(Clip {
                    effect_stack: Vec::new(),
                    playback: Playback::Forward,
                    transition_out: None,
                    id: track_id + 1,
                    speed: 1.0,
                    effect: None,
                    mask: None,
                    lut: None,
                    chroma_key: None,
                    color: Default::default(),
                    transition: None,
                    start_frame: 0,
                    source_start_frame: 0,
                    duration_frames: 90,
                    content: ClipContent::Media { media_id: 1 },
                    volume: 1.0,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    muted: false,
                    noise_reduction: false,
                    linked_audio: false,
                    stabilization: None,
                    keyframes: Vec::new(),
                    transform: Transform::default(),
                }),
            }));
        }
        assert!(state.edit(Command::SetTrackLocked {
            track_id: 0,
            locked: true
        }));
        state.program.position.set(30);
        assert!(state.selected.peek().is_empty());
        let original = state.editor.borrow().project().tracks().to_vec();
        state.run(Action::Split);
        assert_eq!(starts(&state, 2), vec![0, 30]);
        assert_eq!(starts(&state, 3), vec![0, 30]);
        assert_eq!(state.editor.borrow().project().tracks()[0], original[0]);
        state.undo();
        assert_eq!(state.editor.borrow().project().tracks(), original);
        for track_id in [2, 3] {
            assert!(state.edit(Command::SetTrackLocked {
                track_id,
                locked: true
            }));
        }
        assert!(state.split_targets().is_empty());
        let locked = state.editor.borrow().project().clone();
        state.run(Action::Split);
        assert_eq!(state.editor.borrow().project(), &locked);
    }

    #[test]
    fn insert_at_playhead_uses_the_next_free_compatible_track() {
        let state = UiState::new();
        assert!(state.edit(Command::ImportMedia(crate::media::Media {
            id: 1,
            path: "/tmp/footage.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(3_000_000),
            has_audio: true,
        })));
        assert!(state.edit(Command::InsertClip {
            track_id: 0,
            clip: Box::new(Clip {
                effect_stack: Vec::new(),
                playback: crate::timeline::Playback::Forward,
                effect: None,
                mask: None,
                lut: None,
                chroma_key: None,
                id: 1,
                start_frame: 45,
                source_start_frame: 0,
                duration_frames: 90,
                content: ClipContent::Media { media_id: 1 },
                volume: 1.0,
                muted: false,
                speed: 1.0,
                color: Default::default(),
                transition: None,
                transition_out: None,
                fade_in_frames: 0,
                fade_out_frames: 0,
                noise_reduction: false,
                linked_audio: true,
                stabilization: None,
                keyframes: Vec::new(),
                transform: Transform::default(),
            }),
        }));

        state.run_menu(MenuCommand::InsertMediaAt(1, 45));
        assert_eq!(starts(&state, 0), vec![45]);
        assert_eq!(starts(&state, 1), vec![45]);
        {
            let editor = state.editor.borrow();
            let clip = &editor.project().tracks()[1].clips[0];
            assert_eq!(clip.content, ClipContent::Media { media_id: 1 });
            assert_eq!(clip.duration_frames, 90);
            assert!(clip.linked_audio);
            assert!(editor.project().tracks()[2].clips.is_empty());
        }

        state.run_menu(MenuCommand::InsertMediaAt(1, 45));
        assert_eq!(
            state.status.peek(),
            "That spot on the track is already taken"
        );
        assert_eq!(starts(&state, 0), vec![45]);
        assert_eq!(starts(&state, 1), vec![45]);

        state.run_menu(MenuCommand::InsertMediaAt(1, 135));
        assert_eq!(starts(&state, 0), vec![45, 135]);
        assert_eq!(starts(&state, 1), vec![45]);
    }

    #[test]
    fn escape_dismisses_help_without_losing_editor_or_dialog_actions() {
        let state = UiState::new();
        let help = state.tooltip_controller(("Undo", 0));
        assert!(state.add_title());
        help.hover(true);
        help.focus(true);
        state.run(Action::Escape);
        assert!(!help.visible());
        assert!(state.selected.peek().is_empty());
        state.open_settings();
        help.focus(true);
        state.run(Action::Escape);
        assert!(!help.visible());
        assert!(!state.settings_modal.peek());
    }

    #[test]
    fn dismissing_help_can_synchronously_rebuild_the_tooltip_tree() {
        use crate::ui::controls::{Glyph, Help, icon_button};
        creamui::reactive::with_context_scope(|| {
            creamui::reactive::provide_context(creamui::ThemeProvider::new(creamui::Theme::dark()));
            let state = UiState::new();
            let build_state = state.clone();
            let _effect = creamui::reactive::create_effect(move || {
                let _ = icon_button(Glyph::Undo, Help::new("Undo"), false, &build_state, |_| {});
            });
            let help = state.tooltip_controller(("Undo", 0));
            help.focus(true);
            assert!(help.visible());
            state.run(Action::Escape);
            assert!(!help.visible());
        });
    }

    #[test]
    fn inspector_help_covers_every_registered_shortcut() {
        let help = shortcut_help();
        assert!(help.iter().all(|group| !group.bindings.is_empty()));
        let help: Vec<_> = help.iter().flat_map(|group| &group.bindings).collect();
        for (shortcut, action) in shortcuts() {
            let keys = help
                .iter()
                .find(|(_, description)| *description == action.description())
                .expect("every registered action must have inspector help");
            assert!(
                keys.0
                    .split(" / ")
                    .any(|key| key == shortcut_label(&shortcut))
            );
        }
        assert_eq!(
            help.iter()
                .map(|(keys, _)| keys.split(" / ").count())
                .sum::<usize>(),
            shortcuts().len()
        );
        assert!(
            help.iter()
                .all(|(keys, description)| !keys.is_empty() && !description.is_empty())
        );
    }

    #[test]
    fn every_shortcut_chord_is_unique_and_editing_keys_are_bound() {
        let bindings = shortcuts();
        let chords: HashSet<_> = bindings
            .iter()
            .map(|(shortcut, _)| format!("{shortcut:?}"))
            .collect();
        assert_eq!(chords.len(), bindings.len());
        let bound = |key, ctrl, shift| {
            bindings
                .iter()
                .find(|(shortcut, _)| {
                    shortcut.key == key
                        && shortcut.modifiers.shift == shift
                        && (shortcut.modifiers.ctrl || shortcut.modifiers.logo) == ctrl
                })
                .map(|(_, action)| *action)
        };
        assert_eq!(bound(Key::Char('z'), true, false), Some(Action::Undo));
        assert_eq!(bound(Key::Char('z'), true, true), Some(Action::Redo));
        assert_eq!(bound(Key::Delete, false, false), Some(Action::Delete));
        assert_eq!(bound(Key::Delete, false, true), Some(Action::RippleDelete));
        assert_eq!(
            bound(Key::Char(' '), false, false),
            Some(Action::PlayPauseLastMonitor)
        );
        assert_eq!(bound(Key::Char('k'), false, false), Some(Action::PlayPause));
        assert_eq!(bound(Key::Char('a'), true, false), Some(Action::SelectAll));
        assert_eq!(
            bound(Key::Char('r'), false, true),
            Some(Action::ReverseClip)
        );
        assert_eq!(
            bound(Key::Char('f'), false, true),
            Some(Action::FreezeFrame)
        );
    }

    #[test]
    fn playback_actions_explain_and_preserve_locked_tracks() {
        let state = UiState::new();
        let source = tempfile::NamedTempFile::new().unwrap();
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: source.path().into(),
            kind: MediaKind::Video,
            duration_us: Some(2_000_000),
            has_audio: true,
        })));
        state.insert_media(1);
        let target = state.primary_clip().unwrap();
        state.program.position.set(10);
        assert!(state.edit(Command::SetTrackLocked {
            track_id: target.0,
            locked: true
        }));
        let before = state.editor.borrow().project().clone();
        assert_eq!(
            state.playback_reason(target, Playback::Reverse),
            Some("Unlock the track to change clip playback")
        );
        assert!(!state.can_freeze_frame(target));
        state.run(Action::ReverseClip);
        state.run(Action::FreezeFrame);
        assert_eq!(state.editor.borrow().project(), &before);
    }

    #[test]
    fn playback_actions_toggle_freeze_at_playhead_and_undo() {
        let state = UiState::new();
        state.run(Action::ReverseClip);
        state.run(Action::FreezeFrame);
        let source = tempfile::NamedTempFile::new().unwrap();
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: source.path().into(),
            kind: MediaKind::Video,
            duration_us: Some(2_000_000),
            has_audio: true,
        })));
        state.insert_media(1);
        let original = state.editor.borrow().project().tracks()[0].clips[0].clone();
        let target = (0, original.id);
        let revision = state.revision.peek();
        state.run(Action::ReverseClip);
        assert_eq!(
            state.editor.borrow().project().tracks()[0].clips[0].playback,
            Playback::Reverse
        );
        assert!(state.revision.peek() > revision);
        state.run(Action::ReverseClip);
        assert_eq!(
            state.editor.borrow().project().tracks()[0].clips[0],
            original
        );
        state.run(Action::Undo);
        assert_eq!(
            state.editor.borrow().project().tracks()[0].clips[0].playback,
            Playback::Reverse
        );

        state.program.position.set(original.duration_frames);
        assert!(!state.can_freeze_frame(target));
        let revision = state.revision.peek();
        state.run(Action::FreezeFrame);
        assert_eq!(state.revision.peek(), revision);
        state.program.position.set(20);
        assert!(state.can_freeze_frame(target));
        state.run_menu(MenuCommand::FreezeFrame(target));
        let clips = state.editor.borrow().project().tracks()[0].clips.clone();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].playback, Playback::Reverse);
        assert_eq!(clips[1].playback, Playback::Freeze);
        assert_eq!(clips[1].start_frame, 20);
        assert_eq!(clips[1].source_start_frame, original.duration_frames - 21);
        assert_eq!(state.selected.peek(), vec![(0, clips[1].id)]);
        state.run(Action::Undo);
        assert_eq!(state.editor.borrow().project().tracks()[0].clips.len(), 1);
        state.run(Action::Redo);
        assert_eq!(state.editor.borrow().project().tracks()[0].clips, clips);

        state.run(Action::Undo);
        state.select_clip(Some(target));
        state.program.position.set(0);
        state.run(Action::FreezeFrame);
        let clips = state.editor.borrow().project().tracks()[0].clips.clone();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].playback, Playback::Freeze);
        assert_eq!(clips[0].source_start_frame, original.duration_frames - 1);
        state.run(Action::Undo);
        assert_eq!(
            state.editor.borrow().project().tracks()[0].clips[0].playback,
            Playback::Reverse
        );
    }

    #[test]
    fn playback_actions_reject_stills_audio_freezes_and_titles() {
        for kind in [MediaKind::Image, MediaKind::Audio] {
            let state = UiState::new();
            assert!(state.edit(Command::ImportMedia(Media {
                id: 1,
                path: "source".into(),
                kind,
                duration_us: (kind == MediaKind::Audio).then_some(2_000_000),
                has_audio: kind == MediaKind::Audio,
            })));
            state.insert_media(1);
            let target = state.primary_clip().unwrap();
            assert!(state.playback_reason(target, Playback::Freeze).is_some());
            assert!(!state.can_freeze_frame(target));
            let revision = state.revision.peek();
            state.run(Action::FreezeFrame);
            assert_eq!(state.revision.peek(), revision);
            if kind == MediaKind::Image {
                state.run(Action::ReverseClip);
                assert_eq!(state.revision.peek(), revision);
                assert!(state.status.peek().contains("Still images"));
            } else {
                state.run(Action::ReverseClip);
                assert!(state.revision.peek() > revision);
            }
        }
        let state = UiState::new();
        assert!(state.add_title());
        let revision = state.revision.peek();
        state.run(Action::ReverseClip);
        state.run(Action::FreezeFrame);
        assert_eq!(state.revision.peek(), revision);
    }

    #[test]
    fn adding_a_title_creates_an_overlay_above_occupied_video_tracks_in_one_edit() {
        let state = UiState::new();
        assert!(state.edit(Command::ImportMedia(crate::media::Media {
            id: 1,
            path: "/tmp/footage.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(3_000_000),
            has_audio: false,
        })));
        for (track_id, clip_id) in [(0, 1), (1, 2)] {
            assert!(state.edit(Command::InsertClip {
                track_id,
                clip: Box::new(Clip {
                    effect_stack: Vec::new(),
                    playback: crate::timeline::Playback::Forward,
                    effect: None,
                    mask: None,
                    lut: None,
                    chroma_key: None,
                    id: clip_id,
                    start_frame: 0,
                    source_start_frame: 0,
                    duration_frames: 90,
                    content: ClipContent::Media { media_id: 1 },
                    volume: 1.0,
                    muted: false,
                    speed: 1.0,
                    color: Default::default(),
                    transition: None,
                    transition_out: None,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    noise_reduction: false,
                    linked_audio: false,
                    stabilization: None,
                    keyframes: Vec::new(),
                    transform: Transform::default(),
                }),
            }));
        }
        assert!(state.add_title());
        let project = state.editor.borrow();
        assert_eq!(project.project().tracks().len(), 5);
        let overlay = &project.project().tracks()[2];
        assert_eq!(overlay.kind, TrackKind::Video);
        assert!(matches!(overlay.clips[0].content, ClipContent::Title(_)));
        drop(project);
        state.undo();
        assert_eq!(state.editor.borrow().project().tracks().len(), 4);
        assert!(state.editor.borrow().project().tracks()[2].kind == TrackKind::Audio);
    }

    #[test]
    fn paste_after_track_deletion_keeps_surviving_destinations_and_timing() {
        let state = UiState::new();
        state.add_track(TrackKind::Video);
        assert!(state.add_title_at(Some((0, 10))));
        assert!(state.add_title_at(Some((1, 0))));
        state.select_clips(vec![(0, 1), (1, 2)]);
        state.run(Action::Copy);
        state.run_menu(MenuCommand::RemoveTrack(1));
        let before_paste = state.editor.borrow().project().clone();

        state.seek(120);
        state.run(Action::Paste);
        assert_eq!(starts(&state, 1), vec![120], "{}", state.status.peek());
        assert_eq!(starts(&state, 0), vec![10, 130]);
        assert_eq!(state.selected.peek(), vec![(4, 2), (0, 3)]);
        state.undo();
        assert_eq!(state.editor.borrow().project(), &before_paste);
    }

    #[test]
    fn paste_after_track_deletion_keeps_detached_audio_on_an_audio_track() {
        let state = UiState::new();
        assert!(state.edit(Command::ImportMedia(crate::media::Media {
            id: 1,
            path: "footage.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(3_000_000),
            has_audio: true,
        })));
        let detached = Clip {
            effect_stack: Vec::new(),
            playback: crate::timeline::Playback::Forward,
            effect: None,
            mask: None,
            lut: None,
            chroma_key: None,
            id: 1,
            start_frame: 0,
            source_start_frame: 15,
            duration_frames: 30,
            content: ClipContent::Media { media_id: 1 },
            volume: 0.5,
            muted: false,
            speed: 1.0,
            color: Default::default(),
            transition: None,
            transition_out: None,
            fade_in_frames: 0,
            fade_out_frames: 0,
            noise_reduction: false,
            linked_audio: false,
            stabilization: None,
            keyframes: Vec::new(),
            transform: Transform::default(),
        };
        assert!(state.edit(Command::InsertClip {
            track_id: 3,
            clip: Box::new(detached.clone()),
        }));
        state.select_clip(Some((3, 1)));
        state.run(Action::Copy);
        state.run_menu(MenuCommand::RemoveTrack(3));
        state.add_track(TrackKind::Video); // Reuses track ID 3.

        state.seek(60);
        state.run(Action::Paste);
        let editor = state.editor.borrow();
        let tracks = editor.project().tracks();
        assert_eq!(tracks[2].id, 3);
        assert!(tracks[2].clips.is_empty());
        assert_eq!(tracks[3].id, 2);
        assert_eq!(
            tracks[3].clips,
            vec![Clip {
                start_frame: 60,
                ..detached
            }],
            "{}",
            state.status.peek()
        );
    }

    #[test]
    fn effect_drop_targets_effects_lane_and_restores_everything_in_one_undo() {
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 400.0,
        });
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "scene.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(10_000_000),
            has_audio: false,
        })));
        state.insert_media(1);
        let target = state.primary_clip().unwrap();
        let (geometry, _) = state.timeline_geometry(state.editor.borrow().project());
        let pointer = Point {
            x: geometry.left() + 10.0 * geometry.pixels_per_frame(),
            y: state.test_lane_center(EFFECTS_TRACK_ID),
        };
        let before = state.editor.borrow().project().clone();
        state.select_clip(None);
        let origin = Point { x: 10.0, y: 10.0 };
        state.begin_effect_drag(EffectKind::Sepia, origin);
        state.drag_pointer(Point { x: 13.9, y: 10.0 });
        assert!(state.drag.peek().is_none());
        state.drag_pointer(Point { x: 14.0, y: 10.0 });
        assert!(matches!(
            state.drag.peek().unwrap().payload,
            DragPayload::Effect(EffectKind::Sepia)
        ));
        state.drag_pointer(pointer);
        let plan = state.drop_plan().unwrap();
        assert!(plan.valid, "{}", plan.label);
        assert!(matches!(
            plan.action,
            DropAction::InsertTimedEffect {
                kind: EffectKind::Sepia,
                start: 10
            }
        ));
        assert_eq!(plan.ghosts.len(), 1);
        assert_eq!(plan.ghosts[0].track_id, EFFECTS_TRACK_ID);
        state.end_effect_drag();
        assert_eq!(state.selected_timed_effect.peek(), Some(0));
        assert!(state.sidebar.peek() == super::super::state::Sidebar::Inspector);
        let after = state.editor.borrow().project().clone();
        let effect = &after.timed_effects()[0];
        assert_eq!(effect.settings.kind(), EffectKind::Sepia);
        assert_eq!(effect.targets, [0, 1]);
        assert_eq!(effect.start_frame, 10);
        assert_eq!(effect.duration_frames, 30);
        state.undo();
        assert_eq!(state.editor.borrow().project(), &before);
        state.redo();
        assert_eq!(state.editor.borrow().project(), &after);

        for kind in [EffectKind::Sepia, EffectKind::NoiseReduction] {
            state.drag.set(Some(DragState {
                payload: DragPayload::Effect(kind),
                pointer: Point {
                    y: state.test_lane_center(target.0),
                    ..pointer
                },
            }));
            let plan = state.drop_plan().unwrap();
            assert!(!plan.valid);
            assert_eq!(plan.label, "Drop on the Effects track");
            state.finish_drag();
            assert_eq!(state.editor.borrow().project(), &after);
        }
        state.busy.set(true);
        state.drag.set(Some(DragState {
            payload: DragPayload::Effect(EffectKind::Mask),
            pointer,
        }));
        let plan = state.drop_plan().unwrap();
        assert!(!plan.valid);
        assert!(plan.label.contains("Wait"), "{}", plan.label);
        state.finish_drag();
        assert_eq!(state.editor.borrow().project(), &after);
    }

    #[test]
    fn transition_drops_choose_in_out_validate_targets_and_restore_one_undo() {
        for out in [false, true] {
            let state = UiState::new();
            state.timeline_rect.set(Rect {
                x: 0.0,
                y: 0.0,
                width: 1128.0,
                height: 400.0,
            });
            assert!(state.edit(Command::ImportMedia(Media {
                id: 1,
                path: "cut.mp4".into(),
                kind: MediaKind::Video,
                duration_us: Some(1_000_000),
                has_audio: false,
            })));
            state.insert_media(1);
            let first = state.primary_clip().unwrap();
            state.insert_media(1);
            let second = state.primary_clip().unwrap();
            let target = if out { first } else { second };
            let (geometry, order) = state.timeline_geometry(state.editor.borrow().project());
            let row = {
                let editor = state.editor.borrow();
                order
                    .iter()
                    .position(|&index| editor.project().tracks()[index].id == target.0)
                    .unwrap()
            };
            let band = geometry.transition_lane(row);
            let pointer = Point {
                x: geometry.x(30) + if out { 8.0 } else { -8.0 },
                y: band.y + band.height / 2.0,
            };
            let before = state.editor.borrow().project().clone();
            state.begin_transition_drag(TransitionKind::Dissolve, Point { x: 0.0, y: 0.0 });
            state.drag_pointer(pointer);
            let plan = state.drop_plan().unwrap();
            assert!(plan.valid, "{}", plan.label);
            assert_eq!(
                plan.label,
                if out {
                    "Add Dissolve out"
                } else {
                    "Add Dissolve in"
                }
            );
            state.end_effect_drag();
            let project = state.editor.borrow().project().clone();
            let clip = project.tracks()[0]
                .clips
                .iter()
                .find(|clip| clip.id == target.1)
                .unwrap();
            let transition = if out {
                clip.transition_out.as_ref()
            } else {
                clip.transition.as_ref()
            }
            .unwrap();
            assert_eq!(transition.kind, TransitionKind::Dissolve);
            assert_eq!(transition.duration_frames, 15);
            assert!(
                matches!(state.selected_detail.peek(), Some((_, super::super::state::ClipDetail::Transition(selected))) if selected == out)
            );
            state.undo();
            assert_eq!(state.editor.borrow().project(), &before);
            assert!(state.selected_detail.peek().is_none());
            state.redo();
            assert_eq!(state.editor.borrow().project(), &project);
            assert!(state.edit(Command::SetTrackLocked {
                track_id: target.0,
                locked: true
            }));
            state.drag.set(Some(DragState {
                payload: DragPayload::Transition(TransitionKind::Slide),
                pointer,
            }));
            assert!(state.drop_plan().unwrap().label.contains("locked"));
            let locked = state.editor.borrow().project().clone();
            state.finish_drag();
            assert_eq!(state.editor.borrow().project(), &locked);
            state.drag.set(Some(DragState {
                payload: DragPayload::Transition(TransitionKind::Fade),
                pointer: Point { x: 1.0, y: 1.0 },
            }));
            assert!(!state.drop_plan().unwrap().valid);
            state.finish_drag();
            assert_eq!(state.editor.borrow().project(), &locked);
        }
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 400.0,
        });
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "sound.wav".into(),
            kind: MediaKind::Audio,
            duration_us: Some(1_000_000),
            has_audio: true
        })));
        state.insert_media(1);
        let target = state.primary_clip().unwrap();
        let (geometry, _) = state.timeline_geometry(state.editor.borrow().project());
        state.drag.set(Some(DragState {
            payload: DragPayload::Transition(TransitionKind::Fade),
            pointer: Point {
                x: geometry.left() + 2.0,
                y: state.test_lane_center(target.0),
            },
        }));
        let plan = state.drop_plan().unwrap();
        assert!(!plan.valid);
        assert!(plan.label.contains("Transitions lane"));
    }

    #[test]
    fn effect_drop_on_empty_space_does_not_edit_or_select() {
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 400.0,
        });
        assert!(state.add_title());
        let selection = state.selected.peek();
        let before = state.editor.borrow().project().clone();
        let (geometry, _) = state.timeline_geometry(state.editor.borrow().project());
        for pointer in [
            Point {
                x: geometry.left() + 500.0 * geometry.pixels_per_frame(),
                y: geometry.top() + 10.0,
            },
            Point {
                x: geometry.left() - 10.0,
                y: geometry.top() + 10.0,
            },
            Point {
                x: geometry.left() + 10.0 * geometry.pixels_per_frame(),
                y: 5.0,
            },
        ] {
            state.drag.set(Some(DragState {
                payload: DragPayload::Effect(EffectKind::Sepia),
                pointer,
            }));
            assert!(!state.drop_plan().unwrap().valid);
            state.finish_drag();
            assert_eq!(state.editor.borrow().project(), &before);
            assert_eq!(state.selected.peek(), selection);
        }
        state.undo();
        assert!(
            state
                .editor
                .borrow()
                .project()
                .tracks()
                .iter()
                .all(|track| track.clips.is_empty())
        );
    }

    #[test]
    fn source_effect_gallery_click_requires_a_valid_selected_clip() {
        let state = UiState::new();
        state.click_gallery_effect(EffectKind::Reverse);
        assert_eq!(state.status.peek(), "Select a clip or drag onto one");
        assert!(!state.editor.borrow().can_undo());
        assert!(state.add_title());
        let before = state.editor.borrow().project().clone();
        state.click_gallery_effect(EffectKind::Reverse);
        assert_eq!(state.status.peek(), "Select a clip or drag onto one");
        assert_eq!(state.editor.borrow().project(), &before);
    }

    #[test]
    fn dragging_clips_or_media_before_the_start_places_them_at_zero() {
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 300.0,
        });
        assert!(state.add_title());
        assert!(state.add_title());
        assert!(state.edit(Command::Move {
            track_id: 0,
            target_track_id: 0,
            clip_id: 2,
            to_frame: 135,
        }));
        assert!(state.edit(Command::Move {
            track_id: 0,
            target_track_id: 0,
            clip_id: 1,
            to_frame: 45,
        }));
        state.select_clips(vec![(0, 1), (0, 2)]);
        let (geometry, _) = state.timeline_geometry(state.editor.borrow().project());
        state.drag.set(Some(DragState {
            payload: DragPayload::Clips {
                anchor: (0, 1),
                grab: 0.0,
            },
            pointer: Point {
                x: geometry.left() - 300.0,
                y: state.test_lane_center(0),
            },
        }));
        assert!(state.drop_plan().unwrap().valid);
        state.finish_drag();
        assert_eq!(starts(&state, 0), vec![0, 90]);
        state.undo();
        assert_eq!(starts(&state, 0), vec![45, 135]);

        assert!(state.edit(Command::ImportMedia(crate::media::Media {
            id: 3,
            path: "other.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(1_000_000),
            has_audio: false,
        })));
        state.drag.set(Some(DragState {
            payload: DragPayload::Media(3),
            pointer: Point {
                x: geometry.left() - 80.0,
                y: state.test_lane_center(1),
            },
        }));
        let plan = state.drop_plan().unwrap();
        assert!(plan.valid, "{}", plan.label);
        assert_eq!(plan.ghosts[0].start, 0);
        state.finish_drag();
        assert_eq!(starts(&state, 1), vec![0]);
    }

    #[test]
    fn track_menu_offers_rename_order_lock_and_kind_specific_visibility() {
        let state = UiState::new();
        let entries = state.track_entries(Some((0, "V1".into())));
        for label in [
            "Rename track…",
            "Move up",
            "Move down",
            "Lock track",
            "Hide track",
        ] {
            assert!(entries.iter().any(|entry| entry.label == label));
        }
        assert!(
            !entries
                .iter()
                .find(|entry| entry.label == "Move down")
                .unwrap()
                .enabled
        );
        state.run_menu(MenuCommand::RenameTrack(0));
        assert_eq!(state.rename_track.peek(), Some(0));
        state.track_name.set_value(" Main picture ");
        state.apply_track_rename();
        assert_eq!(
            state.editor.borrow().project().tracks()[0].name,
            "Main picture"
        );
        state.run_menu(MenuCommand::LockTrack(0, true));
        assert!(
            !state
                .track_entries(Some((0, "Main picture".into())))
                .iter()
                .find(|entry| entry.label == "Delete track Main picture")
                .unwrap()
                .enabled
        );
        state.run_menu(MenuCommand::HideTrack(2, true));
        assert!(
            state
                .track_entries(Some((2, "A1".into())))
                .iter()
                .any(|entry| entry.label == "Unmute track")
        );
        state.undo();
        assert!(!state.editor.borrow().project().tracks()[2].hidden);
    }

    #[test]
    fn busy_blocks_commands_and_history_without_losing_undo_or_redo() {
        let state = UiState::new();
        assert!(state.add_title());
        let before = state.editor.borrow().project().clone();
        state.busy.set(true);
        assert!(!state.edit(Command::RenameProject("Blocked".into())));
        state.undo();
        state.run_menu(MenuCommand::RemoveTrack(0));
        assert_eq!(state.editor.borrow().project(), &before);

        state.busy.set(false);
        state.undo();
        assert!(starts(&state, 0).is_empty());
        state.busy.set(true);
        state.redo();
        assert!(starts(&state, 0).is_empty());
        state.delete_selection(false);
        state.busy.set(false);
        state.redo();
        assert_eq!(state.editor.borrow().project(), &before);
        assert!(state.edit(Command::RenameProject("Allowed".into())));
    }

    #[test]
    fn busy_blocks_toolbar_delete() {
        let state = UiState::new();
        assert!(state.add_title());
        state.select_clip(Some((0, 1)));
        let before = state.editor.borrow().project().clone();
        state.busy.set(true);

        state.delete_selection(false);

        assert_eq!(state.editor.borrow().project(), &before);
        assert_eq!(state.selected.peek(), vec![(0, 1)]);
    }

    #[test]
    fn busy_blocks_destructive_keyboard_actions() {
        for action in [
            Action::Cut,
            Action::Paste,
            Action::Duplicate,
            Action::Split,
            Action::NudgeLeft,
            Action::NudgeRight,
        ] {
            assert_busy_blocks(action);
        }
    }

    #[test]
    fn busy_blocks_delete_shortcut() {
        assert_busy_blocks(Action::Delete);
    }

    #[test]
    fn busy_blocks_shift_delete_shortcut() {
        assert_busy_blocks(Action::RippleDelete);
    }

    fn assert_busy_blocks(action: Action) {
        let state = UiState::new();
        assert!(state.add_title());
        state.select_clip(Some((0, 1)));
        state.run(Action::Copy);
        state.seek(if action == Action::Paste { 180 } else { 45 });
        let before = state.editor.borrow().project().clone();
        state.busy.set(true);

        state.run(action);

        assert_eq!(state.editor.borrow().project(), &before, "{action:?}");
        assert_eq!(state.selected.peek(), vec![(0, 1)], "{action:?}");
    }

    #[test]
    fn keyboard_actions_edit_the_selection_as_one_undo_step() {
        let state = UiState::new();
        assert!(state.add_title());
        assert!(state.add_title());
        state.run(Action::SelectAll);
        assert_eq!(state.selected.peek().len(), 2);
        state.run(Action::Copy);
        state.seek(300);
        state.run(Action::Paste);
        assert_eq!(starts(&state, 0), vec![0, 90, 300, 390]);
        state.run(Action::Undo);
        assert_eq!(starts(&state, 0), vec![0, 90]);
        assert!(state.selected.peek().is_empty());
        state.run(Action::Redo);
        state.select_clips(vec![(0, 3), (0, 4)]);
        state.run(Action::NudgeRight);
        assert_eq!(starts(&state, 0), vec![0, 90, 301, 391]);
        state.run(Action::Cut);
        assert_eq!(starts(&state, 0), vec![0, 90]);
        state.run(Action::Escape);
        state.seek(45);
        state.run(Action::Split);
        assert_eq!(starts(&state, 0), vec![0, 45, 90]);
        state.select_clip(Some((0, 2)));
        state.run(Action::Duplicate);
        assert_eq!(starts(&state, 0), vec![0, 45, 90, 180]);
        state.run(Action::SelectAll);
        state.run(Action::RippleDelete);
        assert!(starts(&state, 0).is_empty());
        state.run(Action::ToEnd);
        state.run(Action::StepBack);
        assert_eq!(state.program.position.peek(), 0);
    }

    #[test]
    fn ripple_delete_action_splits_a_spanning_clip_and_undoes_in_one_step() {
        let state = UiState::new();
        for (track_id, id, start_frame, duration_frames) in [(0, 1, 20, 20), (1, 2, 0, 60)] {
            assert!(state.edit(Command::InsertClip {
                track_id,
                clip: Box::new(Clip {
                    effect_stack: Vec::new(),
                    playback: crate::timeline::Playback::Forward,
                    effect: None,
                    mask: None,
                    lut: None,
                    chroma_key: None,
                    id,
                    start_frame,
                    source_start_frame: 0,
                    duration_frames,
                    content: ClipContent::Title(crate::timeline::Title::default()),
                    volume: 1.0,
                    muted: false,
                    speed: 1.0,
                    color: Default::default(),
                    transition: None,
                    transition_out: None,
                    fade_in_frames: 0,
                    fade_out_frames: 0,
                    noise_reduction: false,
                    linked_audio: false,
                    stabilization: None,
                    keyframes: Vec::new(),
                    transform: Transform::default(),
                }),
            }));
        }
        state.select_clip(Some((0, 1)));
        state.run(Action::RippleDelete);
        assert!(starts(&state, 0).is_empty());
        assert_eq!(starts(&state, 1), vec![0, 20]);
        assert!(state.selected.peek().is_empty());
        state.run(Action::Undo);
        assert_eq!(starts(&state, 0), vec![20]);
        assert_eq!(starts(&state, 1), vec![0]);
        state.run(Action::Redo);
        assert_eq!(starts(&state, 1), vec![0, 20]);
    }

    #[test]
    fn markers_toggle_navigate_snap_and_open_from_the_ruler() {
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 300.0,
        });
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "scene.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(4_000_000),
            has_audio: false,
        })));
        state.insert_media(1);
        let markers = |state: &UiState| {
            state
                .editor
                .borrow()
                .project()
                .markers()
                .iter()
                .map(|marker| marker.frame)
                .collect::<Vec<_>>()
        };
        for frame in [40, 10] {
            state.seek(frame);
            state.run(Action::ToggleMarker);
        }
        assert_eq!(markers(&state), [10, 40]);
        state.seek(0);
        state.run(Action::NextMarker);
        assert_eq!(state.program.position.peek(), 10);
        state.run(Action::NextMarker);
        assert_eq!(state.program.position.peek(), 40);
        state.run(Action::NextMarker);
        assert_eq!(state.program.position.peek(), 40);
        assert_eq!(state.status.peek(), "There is no marker after the playhead");
        state.run(Action::PreviousMarker);
        assert_eq!(state.program.position.peek(), 10);
        state.run(Action::ToggleMarker);
        assert_eq!(markers(&state), [40]);
        state.run(Action::Undo);
        assert_eq!(markers(&state), [10, 40]);

        state.seek(90);
        let edges = edits::selection_edges(state.editor.borrow().project(), &[(0, 1)]);
        assert_eq!(
            edits::snap(
                state.editor.borrow().project(),
                &[(0, 1)],
                &[edges[0] + 38],
                90,
                3
            ),
            2
        );

        let (geometry, _) = state.timeline_geometry(state.editor.borrow().project());
        let x = |frame: u64| {
            geometry.left()
                + (frame - state.timeline_start.peek()) as f32 * geometry.pixels_per_frame()
        };
        let labels = |state: &UiState| {
            state
                .menu
                .peek()
                .map(|menu| {
                    menu.entries
                        .iter()
                        .filter_map(|entry| {
                            entry.command.map(|command| (entry.label.clone(), command))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        state.open_timeline_menu(Point {
            x: x(40) + 3.0,
            y: 10.0,
        });
        assert_eq!(
            labels(&state),
            [
                ("Go to marker".to_string(), MenuCommand::Seek(40)),
                ("Remove marker".to_string(), MenuCommand::RemoveMarker(40)),
            ]
        );
        state.run_menu(MenuCommand::RemoveMarker(40));
        assert_eq!(markers(&state), [10]);
        state.open_timeline_menu(Point { x: x(70), y: 10.0 });
        assert_eq!(
            labels(&state),
            [("Add marker here".to_string(), MenuCommand::AddMarker(70))]
        );
        state.run_menu(MenuCommand::AddMarker(70));
        assert_eq!(markers(&state), [10, 70]);
    }

    #[test]
    fn right_click_menus_offer_clip_gap_and_track_actions() {
        use crate::media::Media;
        use creamui::core::Rect;
        let state = UiState::new();
        state.timeline_rect.set(Rect {
            x: 0.0,
            y: 0.0,
            width: 1128.0,
            height: 300.0,
        });
        assert!(state.edit(Command::ImportMedia(Media {
            id: 1,
            path: "scene.mp4".into(),
            kind: MediaKind::Video,
            duration_us: Some(2_000_000),
            has_audio: true,
        })));
        state.insert_media(1);
        state.select_clip(None);
        let labels = |state: &UiState| {
            state
                .menu
                .peek()
                .map(|menu| {
                    menu.entries
                        .iter()
                        .filter(|entry| entry.command.is_some())
                        .map(|entry| entry.label.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let clip_point = Point {
            x: super::super::timeline_view::HEADER_WIDTH + 50.0,
            y: state.test_lane_center(0),
        };
        state.open_timeline_menu(clip_point);
        assert_eq!(state.selected.peek(), vec![(0, 1)]);
        assert!(labels(&state).contains(&"Detach audio".to_string()));
        assert!(labels(&state).contains(&"Mute audio".to_string()));
        state.run_menu(MenuCommand::ToggleMute);
        assert!(state.editor.borrow().project().tracks()[0].clips[0].muted);
        state.run_menu(MenuCommand::DetachAudio);
        assert!(state.menu.peek().is_none());
        assert_eq!(starts(&state, 2), vec![0]);
        assert!(state.editor.borrow().project().tracks()[2].clips[0].muted);

        state.open_timeline_menu(Point {
            x: 128.0 + 900.0,
            y: state.test_lane_center(0),
        });
        let gap = labels(&state);
        assert!(gap.contains(&"Add title here".to_string()));
        assert!(gap.contains(&"Delete track V1".to_string()));
        state.run(Action::Escape);
        assert!(state.menu.peek().is_none());

        state.run_menu(MenuCommand::AddTrack(TrackKind::Audio));
        assert_eq!(state.editor.borrow().project().tracks().len(), 5);
        state.run_menu(MenuCommand::RemoveTrack(2));
        assert_eq!(state.editor.borrow().project().tracks().len(), 4);
        assert!(state.selected.peek().iter().all(|(track, _)| *track != 2));
        state.run(Action::Undo);
        assert_eq!(state.editor.borrow().project().tracks().len(), 5);

        state.open_media_menu(1, Point::default());
        let media = labels(&state);
        assert_eq!(media[0], "Insert at end");
        assert!(
            !state.menu.peek().unwrap().entries.last().unwrap().enabled,
            "a source in use cannot be removed"
        );
    }
}
