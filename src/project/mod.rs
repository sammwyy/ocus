use crate::media::{Media, MediaKind};
use crate::timeline::effects::TimedEffect;
use crate::timeline::{ClipContent, EFFECTS_TRACK_ID, Marker, Playback, Track, TrackKind};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(crate) mod edit;
pub mod export_settings;
pub mod format;
pub mod interchange;
pub mod recovery;
pub mod store;

pub use edit::{Command, Editor, freeze_at};
use export_settings::LastExport;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    name: String,
    settings: VideoSettings,
    media: Vec<Media>,
    tracks: Vec<Track>,
    #[serde(default)]
    effects_track: Option<Vec<TimedEffect>>,
    /// Sequence markers in ascending frame order, at most one per frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_export: Option<LastExport>,
}

impl Project {
    pub fn effect_target(
        &self,
        track_id: u64,
        clip_id: u64,
    ) -> Result<crate::timeline::effects::EffectTarget<'_>, String> {
        let track = self
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or("Effect target track not found")?;
        let clip = track
            .clips
            .iter()
            .find(|clip| clip.id == clip_id)
            .ok_or("Effect target clip not found")?;
        let ClipContent::Media { media_id } = clip.content else {
            return Err("Effects need a media clip".into());
        };
        let media = self
            .media
            .iter()
            .find(|media| media.id == media_id)
            .ok_or("Effect source media not found")?;
        Ok(crate::timeline::effects::EffectTarget { clip, track, media })
    }

    pub fn can_apply_effect(
        &self,
        kind: crate::timeline::effects::EffectKind,
        track_id: u64,
        clip_id: u64,
    ) -> Result<(), String> {
        crate::timeline::effects::can_apply(kind, self.effect_target(track_id, clip_id)?)
    }

    pub fn applicable_effects(
        &self,
        track_id: u64,
        clip_id: u64,
    ) -> Result<Vec<crate::timeline::effects::EffectKind>, String> {
        Ok(crate::timeline::effects::applicable_effects(
            self.effect_target(track_id, clip_id)?,
        ))
    }

    pub fn new(name: impl Into<String>) -> Self {
        let tracks = [
            TrackKind::Video,
            TrackKind::Video,
            TrackKind::Audio,
            TrackKind::Audio,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, kind)| Track {
            id: id as u64,
            kind,
            subtitles: false,
            name: String::new(),
            locked: false,
            hidden: false,
            clips: Vec::new(),
        })
        .collect();
        Self {
            name: name.into(),
            settings: VideoSettings::default(),
            media: Vec::new(),
            tracks,
            effects_track: Some(Vec::new()),
            markers: Vec::new(),
            last_export: None,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn settings(&self) -> &VideoSettings {
        &self.settings
    }

    pub fn media(&self) -> &[Media] {
        &self.media
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn timed_effects(&self) -> &[TimedEffect] {
        self.effects_track.as_deref().unwrap_or_default()
    }

    pub fn can_transition_at(&self, track_id: u64, clip_id: u64, out: bool) -> bool {
        let Some(track) = self
            .tracks
            .iter()
            .find(|track| track.id == track_id && track.kind == TrackKind::Video)
        else {
            return false;
        };
        let Some(index) = track.clips.iter().position(|clip| clip.id == clip_id) else {
            return false;
        };
        let pair = if out {
            track.clips.get(index..index + 2)
        } else {
            index
                .checked_sub(1)
                .and_then(|index| track.clips.get(index..index + 2))
        };
        pair.is_some_and(|pair| {
            pair[0].start_frame.checked_add(pair[0].duration_frames) == Some(pair[1].start_frame)
                && pair.iter().all(|clip| matches!(clip.content, ClipContent::Media { media_id }
                    if self.media.iter().any(|media| media.id == media_id && media.kind == MediaKind::Video)))
        })
    }

    fn valid_timed_effect(&self, effect: &TimedEffect) -> bool {
        effect.duration_frames > 0
            && effect
                .start_frame
                .checked_add(effect.duration_frames)
                .is_some()
            && effect.settings.valid()
            && effect.targets.iter().copied().collect::<HashSet<_>>().len() == effect.targets.len()
            && effect.targets.iter().all(|id| {
                self.tracks
                    .iter()
                    .any(|track| track.id == *id && effect.settings.accepts(track))
            })
    }

    pub fn markers(&self) -> &[Marker] {
        &self.markers
    }

    pub fn last_export(&self) -> Option<&LastExport> {
        self.last_export.as_ref()
    }

    pub(crate) fn replace_name(&mut self, name: String) -> String {
        std::mem::replace(&mut self.name, name)
    }

    pub(crate) fn repair_linked_audio(&mut self) -> usize {
        let mut repaired = 0;
        for clip in self.tracks.iter_mut().flat_map(|track| &mut track.clips) {
            if clip.linked_audio
                && matches!(clip.content, ClipContent::Media { media_id }
                    if self.media.iter().any(|media| media.id == media_id
                        && (media.kind != MediaKind::Video || !media.has_audio)))
            {
                clip.linked_audio = false;
                repaired += 1;
            }
        }
        repaired
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty()
            || self.settings.width == 0
            || self.settings.height == 0
            || self.settings.frame_rate.numerator == 0
            || self.settings.frame_rate.denominator == 0
        {
            return Err("Invalid project name or video settings".into());
        }
        if let Some(last) = &self.last_export {
            last.validate()?;
        }
        if self
            .markers
            .windows(2)
            .any(|pair| pair[0].frame >= pair[1].frame)
        {
            return Err("Markers must be unique and in frame order".into());
        }
        let mut media_ids = HashSet::new();
        for media in &self.media {
            if !media_ids.insert(media.id)
                || media.path.as_os_str().is_empty()
                || media.duration_us == Some(0)
            {
                return Err("Duplicate media ID or invalid media metadata".into());
            }
        }
        let mut track_ids = HashSet::new();
        let mut clip_ids = HashSet::new();
        if self
            .timed_effects()
            .windows(2)
            .any(|pair| pair[0].id >= pair[1].id)
            || self
                .timed_effects()
                .iter()
                .any(|effect| !self.valid_timed_effect(effect))
        {
            return Err("Invalid Effects track entry".into());
        }
        for track in &self.tracks {
            if track.id == EFFECTS_TRACK_ID || track.kind == TrackKind::Effects {
                return Err("The Effects track cannot contain clips".into());
            }
            if track.subtitles
                && (track.kind != TrackKind::Video
                    || track
                        .clips
                        .iter()
                        .any(|clip| !matches!(clip.content, ClipContent::Title(_))))
            {
                return Err("Subtitle tracks must contain only titles on a video track".into());
            }
            if !Track::valid_name(&track.name) {
                return Err("Invalid track name".into());
            }
            if !track_ids.insert(track.id) {
                return Err("Duplicate track ID".into());
            }
            let mut end = 0;
            for clip in &track.clips {
                if !clip.effect_stack.is_empty() {
                    crate::timeline::effects::validate_stack(
                        self.effect_target(track.id, clip.id)?,
                    )?;
                }
                if clip.effect.as_ref().is_some_and(|effect| {
                    !effect.valid()
                        || track.kind != TrackKind::Video
                        || !matches!(clip.content, ClipContent::Media { .. })
                }) {
                    return Err(
                        "Effects need a video or image clip and an amount between 0 and 1".into(),
                    );
                }
                if clip.chroma_key.is_some_and(|key| {
                    !key.valid()
                        || track.kind != TrackKind::Video
                        || !matches!(clip.content, ClipContent::Media { .. })
                }) {
                    return Err(
                        "Chroma key needs a video or image clip and values between 0 and 1".into(),
                    );
                }
                if clip.lut.is_some()
                    && (track.kind != TrackKind::Video
                        || !matches!(clip.content, ClipContent::Media { .. }))
                {
                    return Err("LUTs need a video or image clip on a video track".into());
                }
                if clip
                    .transition
                    .iter()
                    .chain(&clip.transition_out)
                    .any(|transition| {
                        track.kind != TrackKind::Video || transition.duration_frames == 0
                    })
                {
                    return Err("Transitions need a video track and a positive duration".into());
                }
                let next = clip
                    .start_frame
                    .checked_add(clip.duration_frames)
                    .ok_or("Clip range overflows")?;
                clip.source_start_frame
                    .checked_add(if clip.playback == Playback::Freeze {
                        0
                    } else {
                        clip.source_span()
                    })
                    .ok_or("Clip source range overflows")?;
                if clip.duration_frames == 0
                    || !clip.valid_speed()
                    || clip.start_frame < end
                    || !clip_ids.insert(clip.id)
                    || !clip.transform.valid()
                    || clip.stabilization.as_ref().is_some_and(|s| !s.valid()
                        || track.kind != TrackKind::Video
                        || !matches!(clip.content, ClipContent::Media { media_id }
                            if self.media.iter().any(|m| m.id == media_id && m.kind == MediaKind::Video)))
                    || !crate::timeline::valid_keyframes(&clip.keyframes)
                    || (!clip.keyframes.is_empty()
                        && (track.kind != TrackKind::Video
                            || !matches!(clip.content, ClipContent::Media { .. })))
                    || !clip.color.valid()
                    || clip.mask.as_deref().is_some_and(|mask| !mask.valid())
                    || (clip.mask.is_some()
                        && (track.kind != TrackKind::Video
                            || !matches!(clip.content, ClipContent::Media { .. })))
                    || !clip.volume.is_finite()
                    || !(0.0..=2.0).contains(&clip.volume)
                    || !clip.valid_fades()
                {
                    return Err("Invalid or overlapping clip".into());
                }
                end = next;
                match &clip.content {
                    ClipContent::Title(title)
                        if track.kind == TrackKind::Video
                            && title.valid()
                            && clip.speed == 1.0
                            && clip.playback == Playback::Forward => {}
                    ClipContent::Media { media_id }
                        if self.media.iter().any(|media| {
                            media.id == *media_id && self.media_clip_fits(media, track.kind, clip)
                        }) => {}
                    _ => return Err("Invalid title or incompatible media on track".into()),
                }
                if clip.linked_audio
                    && !(track.kind == TrackKind::Video
                        && matches!(clip.content, ClipContent::Media { media_id }
                            if self.media.iter().any(|media| media.id == media_id
                                && media.kind == MediaKind::Video
                                && media.has_audio)))
                {
                    return Err("Linked audio needs a video source with sound".into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn media_clip_fits(
        &self,
        media: &Media,
        kind: TrackKind,
        clip: &crate::timeline::Clip,
    ) -> bool {
        if !clip.valid_speed()
            || (media.kind == MediaKind::Image || clip.playback == Playback::Freeze)
                && clip.speed != 1.0
        {
            return false;
        }
        if (clip.playback == Playback::Reverse && media.kind == MediaKind::Image)
            || (clip.playback == Playback::Freeze
                && !(kind == TrackKind::Video && media.kind == MediaKind::Video))
        {
            return false;
        }
        if !(matches!(
            (kind, media.kind),
            (TrackKind::Video, MediaKind::Video | MediaKind::Image)
                | (TrackKind::Audio, MediaKind::Audio)
        ) || kind == TrackKind::Audio && media.kind == MediaKind::Video && media.has_audio)
        {
            return false;
        }
        let Some(duration_us) = media.duration_us else {
            return true;
        };
        if media.kind == MediaKind::Image {
            return true;
        }
        let max_frames = u128::from(duration_us) * u128::from(self.settings.frame_rate.numerator)
            / (1_000_000_u128 * u128::from(self.settings.frame_rate.denominator));
        let max_frames = if duration_us > 0 {
            max_frames.max(1)
        } else {
            max_frames
        };
        u128::from(clip.source_start_frame) + u128::from(clip.source_span()) <= max_frames
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            frame_rate: FrameRate {
                numerator: 30,
                denominator: 1,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    pub numerator: u32,
    pub denominator: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_project_starts_with_two_tracks_of_each_kind() {
        let project = Project::new("Untitled");
        assert_eq!(project.tracks().len(), 4);
        assert_eq!(
            project
                .tracks()
                .iter()
                .filter(|track| track.kind == TrackKind::Video)
                .count(),
            2
        );
        assert_eq!(
            project
                .tracks()
                .iter()
                .filter(|track| track.kind == TrackKind::Audio)
                .count(),
            2
        );
    }
}
