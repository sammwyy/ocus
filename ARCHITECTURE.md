# Ocus architecture

Ocus is a Rust desktop application, currently one Cargo package. Its source is
grouped by the parts of a video editor rather than by generic service layers.
Keep a feature in this package until real implementations and dependencies
justify a separate crate. The v0.1 scope is in [ROADMAP.md](ROADMAP.md).

## What exists today

```text
src/
  main.rs           executable entry point
  app.rs            starts CreamUI and connects the project to the window
  atomic_file.rs    shared same-directory atomic writes for project and preset storage
  settings.rs       editor appearance and performance preferences in the platform config directory
  project/
    mod.rs          saved project and video settings
    export_settings.rs  version-compatible per-project export settings
    edit.rs         project commands and undo/redo history
    format.rs       versioned JSON string format
    recovery.rs     ordered background autosave in the app data directory, with startup restore
  media.rs          source references, probing and thumbnail decoding
  media/preview.rs  background video decoding and frame-accurate seek
  media/hardware.rs  NVENC/CUDA, VAAPI and VideoToolbox devices with software fallback
  media/cache.rs    bounded persistent thumbnail and storyboard RGBA cache
  media/composite.rs  shared preview/export visual composition
  media/audio.rs    background audio decoding, mixing and the playback clock
  playback.rs       default output device and monitor sound sessions
  export.rs         timeline video, GIF and WAV encoding with cancellation
  export/presets.rs  built-in profiles and global named preset storage
  export/queue.rs    session-local FIFO and per-output status/cancellation
  timeline.rs       tracks, clips, and title data
  ui/
    window.rs       integrated titlebar, editor layout, and clip controls
    controls.rs     palette, vector glyphs, buttons, scrubber, thumbnails
    timeline_view.rs  painted ruler, track lanes, clips, playhead and gestures
    title_markup.rs   opt-in HTML/Markdown title styling
    interaction.rs  drag and drop, shortcuts and the actions they trigger
    edits.rs        multi-clip move, snap, split, delete and paste planning
    state.rs        transient selection, monitors, file dialogs, background jobs
```

`main` calls `app::run_app`; the app creates the initial project and provides
it to `ui`. The UI reads saved state but does not edit it directly. Changes
to the project should be commands handled beside the project model so they
can be undone and redone. Selection, playhead, focus, scroll position, and
panel sizes are transient editor state, not project-file data.
Editor appearance preferences are separate from saved projects: `settings.rs`
loads and validates `settings.toml` from the OS config directory, and the
settings modal applies CreamUI system themes or a manual Light, Dark or
Midnight theme with one of CreamUI's built-in accent presets.
File pickers and confirmation dialogs run from the UI event handler; once a
file is selected, loading, saving, and media probing stay on background jobs.

`project::format` owns schema version 1 and converts between JSON strings
and the in-memory project. It rejects missing or unsupported versions and
round-trips media references and title clips. Project load validates settings,
IDs, clip ranges and reference existence. `project::store` loads and saves on
background jobs, with same-directory temporary files, sync, and rename for
atomic writes. Imported media paths are absolute; loaded relative paths resolve
against the project file's directory, not the working directory. The JSON
format stays path-agnostic and clears stale linked-audio flags before validation.
Clips optionally persist ordered `effect_stack` membership in version 1. Legacy
clips with empty membership derive it from non-default effect parameters on load.
Legacy derivation skips incompatible entries without clearing their parameters;
explicitly persisted incompatible membership is rejected.
`timeline::effects` owns the catalog and compatibility queries over resolved
clip/track/media targets; `Project` resolves IDs for callers. Membership order is
display/application order only: preview and export retain their fixed processing
order and read the existing clip fields. Shared Reverse and Speed kinds appear in
both catalog categories. A pending Stabilization entry has no analysis yet.
`ApplyEffect` and `RemoveEffect` are undoable editor commands; custom shader and
LUT application require a caller-selected path. UI workers remain responsible for
starting stabilization analysis and storing its result with `SetClipStabilization`.
Shader kinds replace the single shader slot, Reverse/Freeze replace each other,
and Freeze removes Speed membership while keeping audio effects dormant.
On the existing open/recovery worker, the store probes present sources and
adopts matching-kind metadata only if the repaired project still validates.
Failed probes and incompatible metadata retain the stored values. Repairs are
not undo steps and normal opens remain clean; the status line reports unlinked
clips alongside missing files. Relink commands repair linked flags atomically
with the source replacement, so undo restores both. Optional probe metadata and
title style/parse flags keep version 1 files readable. Track names, locked and
hidden flags are optional version 1 fields and are omitted when empty/false.
Names are trimmed, limited to 32 Unicode characters and cannot contain control
characters. Track metadata and same-kind reordering use undoable commands.
Locked tracks reject clip edits and removal, including through `ReplaceTracks`;
ripple delete leaves them untouched. Hidden tracks are excluded from both
shared visual composition and audio plans (including linked video audio), so
preview and export agree. Media clip speed is also an optional version 1 field:
absent means 1x and 1x is
omitted when saving. It scales source time, not stored timeline duration;
titles, still images and frozen clips must stay at 1x. Reverse maps within the
speed-scaled source span; split and ripple cuts retain that range. Reverse
speed changes anchor the source end, including when a following clip limits
the timeline duration. Freeze commands reset speed to 1x and hide its controls.
The shared audio mixer uses FFmpeg's
atempo filter for changed speeds, chaining stages outside 0.5x–2x to preserve
pitch. Optional noise reduction processes that speed-adjusted stream before
timeline fades and mixing, identically in playback and export. Silent spans retain their exact scaled sample positions rather than
passing through atempo's waveform alignment; active spans are flushed and
bounded to the source clock at those boundaries. A bounded output tail allows
this without buffering entire clips. Consumers distinguish a finished audio
producer from a drained queue so the final buffered samples cannot be lost.
Audio seeks scale sample offsets before rounding, including sub-frame
positions. Media probing and bounded first-frame thumbnails use the `ffmpeg-next` library on
workers. `media/preview.rs` decodes and scales frames off the UI thread,
maintaining a small frame buffer during playback and seeking to source frames
after an edit. It also generates three representative thumbnails per video
clip's current source range on workers; `ui::state` keeps a bounded, transient
cache and drops obsolete entries when clips change. Thumbnails and complete
storyboards also persist in the platform `Ocus` cache directory, under
`thumbnails/` and `frames/`, with a shared 512 MiB LRU limit. Source metadata
invalidates stale entries; corrupt or unavailable entries are decoded again.
High-resolution video also gets a display-oriented, square-pixel 720p MJPEG
proxy on one cancellable worker using the linked FFmpeg decoder, scaler,
encoder and NUT muxer in-process. Atomic files in `proxies/` share the cache's
512 MiB eviction budget and source identity keys. The persisted "Use proxies
for preview" setting defaults on; Program, Source and storyboard decoding may
use ready proxies, while audio and export always open original media. Proxy
timestamps retain offsets from the original container origin; NUT keeps their
time-base precision even for fractional frame rates.
`media/audio.rs` also
extracts bounded waveform peaks on a worker. The timeline and Source monitor
share the project's transient, per-source peak cache. The UI transfers decoded
frames to textures on CreamUI's own GPU device and presents them through its
viewport. `media/composite.rs` decodes active video and still-image clips with
bounded frame storage and alpha-composites video tracks in project order:
V1 is the base and higher-numbered video tracks appear above it. The timeline
shows the highest-Z track at the top by default; the user can reverse the
video rows without changing project or compositing order. The compositor draws
styled titles in their own track's Z order with the same markup parser and
font shaping in preview and export; gaps show black. `export.rs` encodes MP4, Matroska or WebM using
the configured compatible H.264, HEVC or VP9 codec; it mixes sound from audio
tracks and linked video sound through the bounded stereo queue used by preview
playback, and encodes AAC or Opus. GIF uses the same compositor with
per-frame palettes and skips the sound mix; WAV only renders the sound mix.
Audio-only timelines use black video when exported to a video format.
When hardware acceleration is enabled in Settings, `media/hardware.rs` opens
one shared FFmpeg device per backend (CUDA, VAAPI or VideoToolbox) for video
decoders, downloads decoded frames for the shared scaler, and lets export use
NVENC, VAAPI or VideoToolbox encoders. Any codec, device or encoder that is
unavailable falls back to software decoding or libx264, libx265 and libvpx.
Output resolution, bitrate or constant-quality CRF, encoder speed and frame rate
are independent of the edit
timeline; the visual composition is letterboxed when output aspect differs
from the project, while audio keeps the source timeline clock. `project`
keeps the last export settings and destination as an optional version 1 field,
changed through a command, and auto-saves an already-saved project after
successful export. `export::presets` validates and atomically writes named
presets to the OS config directory independently of project files.
The UI queues project snapshots with per-job settings and destinations.
Only one export worker runs at a time, and the next job starts after that
worker and any resulting project save have finished.
The UI has independent source and program monitors, each with its own
decode stream, position and GPU frame slot; only one plays at a time. It
supports video play/pause, frame stepping, monitor and timeline scrubbing,
timeline zoom, source filtering, filmstrip clips and title text display.
Clip selection may hold several clips; dragging, pasting, nudging, splitting
and deleting a selection is planned in `ui/edits.rs` against the current
project and applied as one `ReplaceTracks` command, so it undoes in one step
and the project's own validation still rejects overlaps. Drag previews and
the rubber band are transient UI state. The Program monitor shows the composed
frame; the selected title has a draggable
frame and resize handle, with a transient draft committed as one `SetTitle`
command on release. `ui/title_markup.rs` parses only the supported HTML and
Markdown syntax when their respective switches are enabled. The preview
composites simultaneous video layers; title edits, split/move/trim/delete,
audio clip settings, track creation/removal and ripple delete use project
commands. Ripple delete merges the original selected time ranges and closes
them across every unlocked track; clips spanning a removed range split with distinct IDs,
preserving both source ranges in one undoable edit. A video with sound is
inserted as one clip with `linked_audio`, an optional field that keeps version 1
files readable (absent means false), so any edit of the clip also edits its
sound; validation only allows it on video
tracks for video sources with audio. Detaching turns it into an aligned clip on
an audio track. Context menus and the drag label are UI overlays drawn as
absolutely positioned layers above the workspace. During playback
`media/audio.rs` decodes each audible clip (linked audio on video tracks and
any clip on audio tracks) to 48 kHz stereo and applies optional per-clip noise
reduction on its worker before fades, volume, and mixing. Reverse audio feeds
bounded, reversed PCM blocks through atempo before noise reduction; frozen clips never create
decoder or denoiser slots. `playback.rs` streams
the mix through rodio to the default output device; video pacing follows the
consumed-sample clock so picture and sound stay aligned, skipping late video frames instead of delaying
the timeline when composition is slower than playback. Source preview decodes
one clip; the Program monitor and export share the layered composition rules.
Video clips may store an optional fade, dissolve, or slide into their start
(`transition`) and out of their end (`transition_out`).
The shared compositor clamps transition length to the clip duration and uses
the adjacent previous clip's continued picture (holding at source EOF), or
the lower tracks, as the outgoing picture. Fade dips through black only at an
adjacent cut; otherwise the incoming clip fades in over the lower tracks.
Transitions are edited through
`SetTransition`; splitting leaves the in-transition only on the left piece.
`SetTransitionOut` edits the out-transition, which stays on the right piece
when split. Out-transitions reveal the lower tracks (or black): fade and
dissolve ramp down the clip's contribution, and slide moves it toward its
configured edge. Slides enter from or exit toward left, right, up, or down;
the default remains right for old projects. Each transition is clamped to
the clip length; if their combined lengths exceed it, both are capped at
half the clip length, rounded down, leaving any middle frame unaffected.
Stored durations are not changed by this render-time clamp.
The optional fields remain compatible with version 1 projects. The Inspector
offers independent In and Out choices, quarter-second duration steps, and
slide edges; the timeline marks their effective ranges with mirrored ramps
at the clip's start and end.

Video and image clips may store an optional rectangle or ellipse mask, edited
undoably through `SetClipMask`. Center and size are source-picture fractions;
feather softens the edge relative to the smaller mask dimension and invert
reveals the outside. Preview, export and filmstrips multiply source alpha by
mask coverage before crop, transform and transitions. Splits and copies retain
the mask; absent masks leave version 1 projects unchanged.

Video and image clips may reference a `.cube` color LUT through an optional
version 1 field (absent means no LUT). `SetClipLut` changes it undoably; splits
and copies preserve it. The Inspector validates chosen files on a worker.
The shared compositor applies per-clip brightness, contrast and saturation
first, then loads and caches LUTs by path on its worker. Both adjustments run
before transitions and layer blending. The Inspector exposes both color
adjustments and LUT selection. Missing or malformed LUTs report
errors in preview and export. Each cached LUT keeps its floating-point lattice
and three 256-entry domain index/weight tables for per-pixel trilinear
interpolation (1D LUTs use per-channel linear tables). Extreme lattice values
use exact interpolation to avoid floating-point cancellation errors. Relative
LUT paths resolve beside the project file, like media paths. Caches live only
as long as the compositor or storyboard worker. Alpha is unchanged. Clip
filmstrips and Inspector thumbnails follow playback mapping and use the same
color-then-LUT order, followed by the shared scale, position, rotation, crop,
and opacity transform over black. Their cache keys include transform and color
settings and LUT paths;
disk cache keys also include LUT file metadata. Media-bin thumbnails and source
preview remain ungraded.

Video-track media clips may store transform keyframes in clip-relative frames.
Position, scale, rotation and opacity use the outgoing key's linear, hold or
unit cubic-bezier easing. Hold keeps the left value until the next key.
Bezier control coordinates must be finite, ordered on each axis and in the
unit interval. The first and last values hold outside their keyed range;
crop remains static. Splits and trims
rebase keys, inserting an interpolated boundary key when trimming the start.
Bezier segments are subdivided and normalized at new boundaries to preserve
motion exactly. Linear easing is omitted from saved keys for compatibility.
Moving a clip leaves keys unchanged. Speed changes keep timeline key offsets;
shortening a clip replaces keys past its end with an interpolated final-frame
key. Reverse and freeze affect the media only;
transform animation continues along the clip's timeline. The optional
keyframes field is omitted when empty, retaining version 1 compatibility.
`SetClipKeyframes` validates and records each animation edit for undo/redo.
Preview and export evaluate the same keyframes in the shared compositor,
including transition layers. The Transform Inspector can add or remove a
keyframe at the playhead, jump between visible keys and edit interpolated
values. Once keyed, animated-property edits upsert a key at the playhead;
crop edits continue to update the base transform.

Video clips can store optional version 1 `stabilization` data: strength and a
normalized translation path indexed by source frame, with its analyzed start
frame. Absence preserves the old unstabilized behavior. Splits, trims, reverse,
speed changes and freezes retain the path and use the existing source mapping.
`SetClipStabilization` validates changes and supports undo/redo. The Inspector
analyzes the selected source range on a background worker using the linked
FFmpeg decoder, small grayscale frames and median block-matched translations.
It discards results if the project changed during analysis. Strength smooths
the existing path without decoding again. Preview and export apply the same
correction before user transforms and transitions, with uniform zoom capped
at 1.25 and bounded translation. This corrects translation, not rolling shutter
or rotation; motion outside the analyzed range is left untouched. Analysis is
limited to 216,000 source frames to bound saved data and worker memory.

## Where new work belongs

### WGSL effects

Video and image clips can store one optional `Effect` through undoable
`SetClipEffect`. `media/effects.rs` owns the lazy headless wgpu device, bounded
pipeline cache and shader validation. Preview and export workers apply effects
after color and LUTs, before transforms, in normal and transition layers. The
Inspector selects built-ins or a referenced WGSL file and displays failures;
unavailable effects leave the frame unchanged. Built-ins use the same shader
contract as user files. See [the effect contract](docs/effects.md).

| Work | Place it when implemented | Boundary |
| --- | --- | --- |
| File open/save and format migrations | `project/` | Keep writes atomic and source files untouched |
| Clip edits, ripple delete, undo/redo | `project/` and `timeline/` | UI sends edits; it never mutates saved fields directly |
| Media probing, decoding, thumbnails, caches | `media/` | Background work; caches are bounded and regenerable |
| Audio clock, play/pause/seek | `playback/` | Audio timing drives video, not UI redraws |
| `wgpu` preview compositor | `preview/` | Present a same-device texture through CreamUI |
| MP4 encoding and export jobs | `export.rs` (split as needed) | Read the same timeline semantics as preview; support cancel |
| Panels, controls, timeline gestures | `ui/` | No decoding or encoding on the UI thread |
| Window lifecycle and subsystem wiring | `app.rs` (split only if needed) | No clip-edit or codec logic in startup |

The directories in this table are **placement guidance**, not empty modules to
create in advance. Keep expensive work and failure reporting outside the UI
event loop. Use frame counts for timeline positions and durations; audio samples
and UI pixels are different units. Imported media is referenced, never copied
or modified; thumbnails, waveforms, and proxies can be regenerated.

CreamUI is pinned to an immutable commit from its GitHub repository, not a
sibling path checkout. The GPU viewport and background-stream APIs are
available at that revision. Video decoding and pixel conversion stay on a
worker; the UI uploads frames to the window's existing GPU device.

Test project edits and format round trips without a window; test UI layout
with a headless CreamUI painter. Add codec/device integration tests and measure
startup, memory, and playback when those subsystems exist. A compiling desktop
shell is not proof of platform support or the roadmap's performance targets.
