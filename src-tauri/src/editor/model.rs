use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::error::{AppError, AppResult};

/// Minimum valid trimmed clip duration in seconds.
pub const MIN_CLIP_DURATION_SECS: f64 = 0.1;

/// Maximum allowed transition duration in seconds.
pub const MAX_TRANSITION_SECS: f64 = 3.0;

/// Allowed per-clip playback speed bounds.
pub const MIN_CLIP_SPEED: f64 = 0.25;
pub const MAX_CLIP_SPEED: f64 = 4.0;

/// Allowed audio gain multiplier bounds (`0.0` = silence, `2.0` = +200%).
pub const MIN_AUDIO_VOLUME: f64 = 0.0;
pub const MAX_AUDIO_VOLUME: f64 = 2.0;

/// Minimum normalized crop width/height (5% of frame).
pub const MIN_CROP_SIZE: f64 = 0.05;

/// Maximum supported external audio tracks (`A1 = 0`, `A2 = 1`).
pub const MAX_AUDIO_TRACKS: u8 = 2;

/// Security caps for overlay processing (`GE5`).
pub const MAX_OVERLAYS: usize = 64;
pub const MAX_OVERLAY_PNG_BYTES: usize = 25 * 1024 * 1024;

/// Custom export override bounds (`GE9`).
pub const MIN_CUSTOM_DIM: u32 = 16;
pub const MAX_CUSTOM_DIM: u32 = 4096;
pub const MIN_CUSTOM_FPS: f64 = 1.0;
pub const MAX_CUSTOM_FPS: f64 = 120.0;
pub const MAX_CRF: u8 = 51;
pub const MIN_BITRATE_KBPS: u32 = 200;
pub const MAX_BITRATE_KBPS: u32 = 100_000;

/// Current v2 project schema version stored in `editor_projects.project_json`.
pub const EDITOR_PROJECT_SCHEMA_VERSION: u32 = 2;

/// Supported export destination presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportPresetId {
    DesktopOriginal,
    #[serde(rename = "youtube_1080p")]
    YouTube1080p,
    #[serde(rename = "vertical_9_16")]
    Vertical9x16,
    InstagramSquare,
    InstagramPortrait,
    TwitterX,
}

/// How landscape/mismatched clips are fitted into a target aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramingMode {
    BlurFill,
    CenterCrop,
    Letterbox,
}

/// Static metadata describing an export preset for both backend encoding and UI rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPresetInfo {
    pub id: ExportPresetId,
    pub label: String,
    pub subtitle: String,
    pub aspect_label: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub max_fps: u32,
    pub crf: u8,
    pub maxrate_kbps: Option<u32>,
    pub recommended_max_duration_secs: Option<f64>,
    pub default_framing: FramingMode,
    pub filename_suffix: String,
}

/// Stream and timing metadata probed via `ffprobe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaProbeInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub pix_fmt: Option<String>,
    #[serde(default, skip_serializing)]
    pub(crate) sample_aspect_ratio: Option<(u32, u32)>,
    #[serde(default, skip_serializing)]
    pub(crate) stream_copy_signature: Option<Vec<serde_json::Value>>,
}

/// Audio-only stream metadata probed via `ffprobe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProbeInfo {
    pub duration: f64,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub audio_codec: Option<String>,
}

/// Image metadata probed via `ffprobe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageProbeInfo {
    pub width: u32,
    pub height: u32,
}

/// Legacy v1 timeline clip reference sent by `export_video`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineClipSpec {
    pub asset_id: String,
    pub trim_start: f64,
    pub trim_end: f64,
}

/// Legacy v1 backend-resolved timeline clip.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTimelineClip {
    pub source_path: PathBuf,
    pub trim_start: f64,
    pub trim_end: f64,
    pub probe: MediaProbeInfo,
}

/// Persisted v1 timeline entry inside an `EditorDraft`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorDraftItem {
    pub clip_id: Option<i64>,
    pub source_path: String,
    pub trim_start: f64,
    pub trim_end: f64,
}

/// Persisted v1 editor draft stored per source video in SQLite (`editor_drafts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorDraft {
    pub source_video_path: String,
    pub items: Vec<EditorDraftItem>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    pub transition_secs: f64,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Legacy v1 request payload for `export_video`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportRequest {
    pub clips: Vec<TimelineClipSpec>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    pub transition_secs: f64,
    pub output_path: String,
}

/// Result returned when an export completes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportResult {
    pub output_path: String,
    pub duration: f64,
    pub file_size_bytes: u64,
    pub preset_id: ExportPresetId,
    pub used_stream_copy: bool,
}

/// Internal progress updates emitted during an export.
#[derive(Debug, Clone)]
pub enum ExportStatus {
    Started { total_duration: f64 },
    Progress(f64),
    Completed(ExportResult),
    Failed(String),
    Cancelled,
}

pub(crate) struct ExportControl {
    pub progress: mpsc::Sender<ExportStatus>,
    pub cancel: watch::Receiver<bool>,
}

impl ExportControl {
    pub(crate) fn check_cancelled(&self) -> AppResult<()> {
        if *self.cancel.borrow() {
            return Err(AppError::ExportCancelled);
        }
        Ok(())
    }
}

/// Generated FFmpeg `filter_complex` script and stream mapping labels.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterGraphPlan {
    pub script: String,
    pub video_out_label: String,
    pub audio_out_label: Option<String>,
    pub target_width: u32,
    pub target_height: u32,
    pub target_fps: f64,
    pub total_duration: f64,
    pub effective_transitions: Vec<f64>,
}

// ---------------------------------------------------------------------------
// Pro NLE Core v2 Domain Types
// ---------------------------------------------------------------------------

fn default_one() -> f64 {
    1.0
}

fn default_schema_version() -> u32 {
    EDITOR_PROJECT_SCHEMA_VERSION
}

/// Normalized crop rectangle in `[0.0, 1.0]` applied after rotate/flip (`GE3`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NormalizedCrop {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl NormalizedCrop {
    pub fn is_full_frame(&self) -> bool {
        self.x.abs() < 1e-6
            && self.y.abs() < 1e-6
            && (self.width - 1.0).abs() < 1e-6
            && (self.height - 1.0).abs() < 1e-6
    }
}

/// Per-clip color equalizer adjustments mapped to FFmpeg `eq` (`GE3`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColorAdjustments {
    #[serde(default)]
    pub brightness: f64,
    #[serde(default = "default_one")]
    pub contrast: f64,
    #[serde(default = "default_one")]
    pub saturation: f64,
    #[serde(default = "default_one")]
    pub gamma: f64,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
        }
    }
}

impl ColorAdjustments {
    pub fn is_identity(&self) -> bool {
        self.brightness.abs() < 1e-4
            && (self.contrast - 1.0).abs() < 1e-4
            && (self.saturation - 1.0).abs() < 1e-4
            && (self.gamma - 1.0).abs() < 1e-4
    }
}

/// Curated broadcast transition styles (Hard Cut + 8 FFmpeg `xfade` styles).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    #[default]
    Cut,
    Fade,
    FadeBlack,
    FadeWhite,
    WipeLeft,
    WipeRight,
    SlideLeft,
    SlideRight,
    ZoomIn,
}

impl TransitionKind {
    pub fn xfade_name(self) -> Option<&'static str> {
        match self {
            Self::Cut => None,
            Self::Fade => Some("fade"),
            Self::FadeBlack => Some("fadeblack"),
            Self::FadeWhite => Some("fadewhite"),
            Self::WipeLeft => Some("wipeleft"),
            Self::WipeRight => Some("wiperight"),
            Self::SlideLeft => Some("slideleft"),
            Self::SlideRight => Some("slideright"),
            Self::ZoomIn => Some("zoomin"),
        }
    }
}

/// Per-boundary transition specification between clip `i` and clip `i + 1`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoundaryTransition {
    #[serde(default)]
    pub kind: TransitionKind,
    #[serde(default)]
    pub duration: f64,
}

impl Default for BoundaryTransition {
    fn default() -> Self {
        Self {
            kind: TransitionKind::Cut,
            duration: 0.0,
        }
    }
}

/// Per-clip NLE specification sent by the frontend for `export_nle_video`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NleClipSpec {
    pub asset_id: String,
    pub trim_start: f64,
    pub trim_end: f64,
    #[serde(default = "default_one")]
    pub speed: f64,
    #[serde(default = "default_one")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub audio_fade_in: f64,
    #[serde(default)]
    pub audio_fade_out: f64,
    #[serde(default)]
    pub rotation: i32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub crop: Option<NormalizedCrop>,
    #[serde(default)]
    pub color: ColorAdjustments,
}

impl From<&TimelineClipSpec> for NleClipSpec {
    fn from(v1: &TimelineClipSpec) -> Self {
        Self {
            asset_id: v1.asset_id.clone(),
            trim_start: v1.trim_start,
            trim_end: v1.trim_end,
            speed: 1.0,
            volume: 1.0,
            muted: false,
            audio_fade_in: 0.0,
            audio_fade_out: 0.0,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            crop: None,
            color: ColorAdjustments::default(),
        }
    }
}

/// Backend-resolved NLE video clip ready for FFmpeg graph compilation and export.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedNleClip {
    pub source_path: PathBuf,
    pub trim_start: f64,
    pub trim_end: f64,
    pub probe: MediaProbeInfo,
    pub speed: f64,
    pub volume: f64,
    pub muted: bool,
    pub audio_fade_in: f64,
    pub audio_fade_out: f64,
    pub rotation: i32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub crop: Option<NormalizedCrop>,
    pub color: ColorAdjustments,
}

impl From<&ResolvedTimelineClip> for ResolvedNleClip {
    fn from(v1: &ResolvedTimelineClip) -> Self {
        Self {
            source_path: v1.source_path.clone(),
            trim_start: v1.trim_start,
            trim_end: v1.trim_end,
            probe: v1.probe.clone(),
            speed: 1.0,
            volume: 1.0,
            muted: false,
            audio_fade_in: 0.0,
            audio_fade_out: 0.0,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            crop: None,
            color: ColorAdjustments::default(),
        }
    }
}

impl ResolvedNleClip {
    /// Returns true if any non-identity NLE transform, audio, speed, or color edit is active.
    pub fn has_non_identity_edits(&self) -> bool {
        (self.speed - 1.0).abs() > 1e-4
            || (self.volume - 1.0).abs() > 1e-4
            || self.muted
            || self.audio_fade_in > 1e-4
            || self.audio_fade_out > 1e-4
            || self.rotation.rem_euclid(360) != 0
            || self.flip_h
            || self.flip_v
            || self.crop.is_some_and(|c| !c.is_full_frame())
            || !self.color.is_identity()
    }

    /// Returns true if this clip contributes audible main-bus audio.
    pub fn has_audible_audio(&self) -> bool {
        self.probe.has_audio && !self.muted && self.volume > 1e-4
    }
}

/// External audio/music clip reference on track `A1` (`0`) or `A2` (`1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrackClipSpec {
    pub asset_id: String,
    #[serde(default)]
    pub track_index: u8,
    #[serde(default)]
    pub timeline_offset: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    #[serde(default = "default_one")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    #[serde(default)]
    pub duck_under_video: bool,
}

/// Backend-resolved external audio clip ready for FFmpeg mixing.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAudioClip {
    pub source_path: PathBuf,
    pub track_index: u8,
    pub timeline_offset: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    pub volume: f64,
    pub muted: bool,
    pub fade_in: f64,
    pub fade_out: f64,
    pub duck_under_video: bool,
    pub probe: AudioProbeInfo,
}

impl ResolvedAudioClip {
    pub fn is_audible(&self) -> bool {
        !self.muted && self.volume > 1e-4
    }
}

/// Overlay payload sent in `NleExportRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExportOverlaySpec {
    RasterizedPng {
        start_time: f64,
        end_time: f64,
        #[serde(default = "default_one")]
        opacity: f64,
        png_base64: String,
    },
    ImageAsset {
        asset_id: String,
        start_time: f64,
        end_time: f64,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default = "default_one")]
        opacity: f64,
    },
}

/// Backend-resolved overlay ready for FFmpeg staging and compositing.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedExportOverlay {
    RasterizedPng {
        start_time: f64,
        end_time: f64,
        opacity: f64,
        png_bytes: Vec<u8>,
    },
    ImageAsset {
        source_path: PathBuf,
        start_time: f64,
        end_time: f64,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        opacity: f64,
    },
}

/// Output container format for custom exports (`GE9`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportContainer {
    #[default]
    Mp4,
    Webm,
}

/// Output video codec for custom exports (`GE9`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportVideoCodec {
    #[default]
    H264,
    Vp9,
}

/// Optional custom export overrides (`GE9`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomExportSettings {
    #[serde(default)]
    pub container: ExportContainer,
    #[serde(default)]
    pub video_codec: ExportVideoCodec,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub crf: Option<u8>,
    #[serde(default)]
    pub video_bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub loudnorm: bool,
}

impl Default for CustomExportSettings {
    fn default() -> Self {
        Self {
            container: ExportContainer::Mp4,
            video_codec: ExportVideoCodec::H264,
            width: None,
            height: None,
            fps: None,
            crf: None,
            video_bitrate_kbps: None,
            loudnorm: false,
        }
    }
}

impl CustomExportSettings {
    pub fn has_overrides(&self) -> bool {
        self.container != ExportContainer::Mp4
            || self.video_codec != ExportVideoCodec::H264
            || self.width.is_some()
            || self.height.is_some()
            || self.fps.is_some()
            || self.crf.is_some()
            || self.video_bitrate_kbps.is_some()
            || self.loudnorm
    }
}

/// Request payload for `export_nle_video`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NleExportRequest {
    pub clips: Vec<NleClipSpec>,
    #[serde(default)]
    pub transitions: Vec<BoundaryTransition>,
    #[serde(default)]
    pub audio_clips: Vec<AudioTrackClipSpec>,
    #[serde(default)]
    pub overlays: Vec<ExportOverlaySpec>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    #[serde(default)]
    pub custom_export: Option<CustomExportSettings>,
    pub output_path: String,
}

/// Persisted overlay kind inside `EditorProject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    Text,
    LowerThird,
    Scoreboard,
    Image,
}

/// Persisted overlay timeline item stored inside `EditorProject`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayItem {
    pub id: String,
    pub kind: OverlayKind,
    pub start_time: f64,
    pub end_time: f64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default = "default_one")]
    pub opacity: f64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub font_family: String,
    #[serde(default)]
    pub font_size: f64,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub background_color: String,
    #[serde(default)]
    pub accent_color: String,
    #[serde(default)]
    pub text_align: String,
    #[serde(default)]
    pub home_team: String,
    #[serde(default)]
    pub away_team: String,
    #[serde(default)]
    pub home_score: String,
    #[serde(default)]
    pub away_score: String,
    #[serde(default)]
    pub period_label: String,
    #[serde(default)]
    pub image_path: Option<String>,
}

/// Persisted video clip item inside v2 `EditorProject`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorProjectClipItem {
    pub id: String,
    pub clip_id: Option<i64>,
    pub source_path: String,
    pub trim_start: f64,
    pub trim_end: f64,
    #[serde(default = "default_one")]
    pub speed: f64,
    #[serde(default = "default_one")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub audio_fade_in: f64,
    #[serde(default)]
    pub audio_fade_out: f64,
    #[serde(default)]
    pub rotation: i32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub crop: Option<NormalizedCrop>,
    #[serde(default)]
    pub color: ColorAdjustments,
}

/// Persisted external audio clip item inside v2 `EditorProject`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorProjectAudioItem {
    pub id: String,
    pub source_path: String,
    #[serde(default)]
    pub track_index: u8,
    #[serde(default)]
    pub timeline_offset: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    #[serde(default = "default_one")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    #[serde(default)]
    pub duck_under_video: bool,
}

/// Persisted v2 editor project stored in SQLite `editor_projects` (`GE7`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorProject {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source_video_path: Option<String>,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub clips: Vec<EditorProjectClipItem>,
    #[serde(default)]
    pub transitions: Vec<BoundaryTransition>,
    #[serde(default)]
    pub audio_clips: Vec<EditorProjectAudioItem>,
    #[serde(default)]
    pub overlays: Vec<OverlayItem>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    #[serde(default)]
    pub custom_export: Option<CustomExportSettings>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl EditorProject {
    /// Losslessly convert a legacy v1 `EditorDraft` into a v2 `EditorProject` (`GE7`).
    pub fn from_v1_draft(id: String, name: String, draft: &EditorDraft) -> Self {
        let clips: Vec<EditorProjectClipItem> = draft
            .items
            .iter()
            .enumerate()
            .map(|(idx, item)| EditorProjectClipItem {
                id: format!("migrated_clip_{}", idx + 1),
                clip_id: item.clip_id,
                source_path: item.source_path.clone(),
                trim_start: item.trim_start,
                trim_end: item.trim_end,
                speed: 1.0,
                volume: 1.0,
                muted: false,
                audio_fade_in: 0.0,
                audio_fade_out: 0.0,
                rotation: 0,
                flip_h: false,
                flip_v: false,
                crop: None,
                color: ColorAdjustments::default(),
            })
            .collect();

        let boundary_count = clips.len().saturating_sub(1);
        let transition = if draft.transition_secs.is_finite() && draft.transition_secs >= 0.1 {
            BoundaryTransition {
                kind: TransitionKind::Fade,
                duration: draft.transition_secs.clamp(0.0, MAX_TRANSITION_SECS),
            }
        } else {
            BoundaryTransition::default()
        };
        let transitions = vec![transition; boundary_count];

        let source_video_path = if draft.source_video_path.trim().is_empty()
            || draft.source_video_path.trim() == "__global__"
        {
            None
        } else {
            Some(draft.source_video_path.clone())
        };

        Self {
            id,
            name,
            source_video_path,
            schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
            clips,
            transitions,
            audio_clips: Vec::new(),
            overlays: Vec::new(),
            preset_id: draft.preset_id,
            framing_mode: draft.framing_mode,
            custom_export: None,
            created_at: draft.updated_at.clone(),
            updated_at: draft.updated_at.clone(),
        }
    }
}

/// Lightweight project metadata returned by `list_editor_projects` / `save_editor_project`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorProjectSummary {
    pub id: String,
    pub name: String,
    pub source_video_path: Option<String>,
    pub clip_count: usize,
    pub created_at: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Presets, Dimensions, FPS, & Pure Validation Helpers
// ---------------------------------------------------------------------------

/// Return all curated export presets in display order.
pub fn export_presets() -> Vec<ExportPresetInfo> {
    vec![
        ExportPresetInfo {
            id: ExportPresetId::DesktopOriginal,
            label: "Desktop / Original".to_string(),
            subtitle: "Source resolution · High-quality MP4 (stream-copy when possible)"
                .to_string(),
            aspect_label: "Original".to_string(),
            width: None,
            height: None,
            max_fps: 60,
            crf: 18,
            maxrate_kbps: None,
            recommended_max_duration_secs: None,
            default_framing: FramingMode::Letterbox,
            filename_suffix: "desktop".to_string(),
        },
        ExportPresetInfo {
            id: ExportPresetId::YouTube1080p,
            label: "YouTube (1080p)".to_string(),
            subtitle: "1920×1080 · 16:9 widescreen · Up to 60fps".to_string(),
            aspect_label: "16:9".to_string(),
            width: Some(1920),
            height: Some(1080),
            max_fps: 60,
            crf: 20,
            maxrate_kbps: Some(16_000),
            recommended_max_duration_secs: None,
            default_framing: FramingMode::Letterbox,
            filename_suffix: "youtube".to_string(),
        },
        ExportPresetInfo {
            id: ExportPresetId::Vertical9x16,
            label: "Shorts / Reels / TikTok".to_string(),
            subtitle: "1080×1920 · 9:16 vertical · Up to 60fps".to_string(),
            aspect_label: "9:16".to_string(),
            width: Some(1080),
            height: Some(1920),
            max_fps: 60,
            crf: 21,
            maxrate_kbps: Some(10_000),
            recommended_max_duration_secs: Some(90.0),
            default_framing: FramingMode::BlurFill,
            filename_suffix: "reels_shorts".to_string(),
        },
        ExportPresetInfo {
            id: ExportPresetId::InstagramSquare,
            label: "Instagram Feed (Square)".to_string(),
            subtitle: "1080×1080 · 1:1 square · 30fps".to_string(),
            aspect_label: "1:1".to_string(),
            width: Some(1080),
            height: Some(1080),
            max_fps: 30,
            crf: 21,
            maxrate_kbps: Some(8_000),
            recommended_max_duration_secs: Some(60.0),
            default_framing: FramingMode::BlurFill,
            filename_suffix: "instagram_square".to_string(),
        },
        ExportPresetInfo {
            id: ExportPresetId::InstagramPortrait,
            label: "Instagram Feed (Portrait)".to_string(),
            subtitle: "1080×1350 · 4:5 portrait · 30fps".to_string(),
            aspect_label: "4:5".to_string(),
            width: Some(1080),
            height: Some(1350),
            max_fps: 30,
            crf: 21,
            maxrate_kbps: Some(8_000),
            recommended_max_duration_secs: Some(60.0),
            default_framing: FramingMode::BlurFill,
            filename_suffix: "instagram_portrait".to_string(),
        },
        ExportPresetInfo {
            id: ExportPresetId::TwitterX,
            label: "X / Twitter".to_string(),
            subtitle: "1920×1080 · 16:9 · 30fps · Web-optimized".to_string(),
            aspect_label: "16:9".to_string(),
            width: Some(1920),
            height: Some(1080),
            max_fps: 30,
            crf: 22,
            maxrate_kbps: Some(8_000),
            recommended_max_duration_secs: Some(140.0),
            default_framing: FramingMode::Letterbox,
            filename_suffix: "twitter_x".to_string(),
        },
    ]
}

/// Look up preset metadata by ID.
pub fn preset_info(id: ExportPresetId) -> ExportPresetInfo {
    export_presets()
        .into_iter()
        .find(|p| p.id == id)
        .expect("all ExportPresetId variants exist in export_presets()")
}

/// Round any dimension up to an even number (minimum 2) as required by H.264/VP9 `yuv420p`.
pub fn even_dimension(dim: u32) -> u32 {
    let clamped = dim.max(2);
    if clamped.is_multiple_of(2) {
        clamped
    } else {
        clamped.saturating_add(1)
    }
}

/// Resolve even target output dimensions for a preset and first clip's probed dimensions.
pub fn resolve_target_dimensions(
    preset_id: ExportPresetId,
    first_clip_width: u32,
    first_clip_height: u32,
) -> AppResult<(u32, u32)> {
    resolve_target_dimensions_with_sar(preset_id, first_clip_width, first_clip_height, None)
}

/// Resolve even square-pixel target output dimensions, accounting for anamorphic
/// `sample_aspect_ratio` on `DesktopOriginal`.
pub(crate) fn resolve_target_dimensions_with_sar(
    preset_id: ExportPresetId,
    first_clip_width: u32,
    first_clip_height: u32,
    sample_aspect_ratio: Option<(u32, u32)>,
) -> AppResult<(u32, u32)> {
    let info = preset_info(preset_id);
    match (info.width, info.height) {
        (Some(w), Some(h)) => Ok((even_dimension(w), even_dimension(h))),
        _ => {
            if first_clip_width == 0 || first_clip_height == 0 {
                return Err(AppError::Validation(
                    "First clip has invalid video dimensions (0x0)".to_string(),
                ));
            }
            let (display_w, display_h) = match sample_aspect_ratio {
                Some((sar_num, sar_den)) if sar_num > 0 && sar_den > 0 && sar_num != sar_den => {
                    if sar_num > sar_den {
                        let scaled_w = ((f64::from(first_clip_width) * f64::from(sar_num))
                            / f64::from(sar_den))
                        .round()
                        .clamp(2.0, f64::from(u32::MAX))
                            as u32;
                        (scaled_w, first_clip_height)
                    } else {
                        let scaled_h = ((f64::from(first_clip_height) * f64::from(sar_den))
                            / f64::from(sar_num))
                        .round()
                        .clamp(2.0, f64::from(u32::MAX))
                            as u32;
                        (first_clip_width, scaled_h)
                    }
                }
                _ => (first_clip_width, first_clip_height),
            };
            Ok((even_dimension(display_w), even_dimension(display_h)))
        }
    }
}

/// Resolve even target output dimensions for NLE export, honoring custom dimension
/// overrides (`GE9`) and clip 0's rotation for `DesktopOriginal` (`GE3`).
pub fn resolve_nle_target_dimensions(
    preset_id: ExportPresetId,
    first_clip: &ResolvedNleClip,
    custom_export: Option<&CustomExportSettings>,
) -> AppResult<(u32, u32)> {
    if let Some(custom) = custom_export {
        if let (Some(w), Some(h)) = (custom.width, custom.height) {
            return Ok((w, h));
        }
    }
    let rot = first_clip.rotation.rem_euclid(360);
    let (mut w, mut h) = (first_clip.probe.width, first_clip.probe.height);
    let mut sar = first_clip.probe.sample_aspect_ratio;
    if rot == 90 || rot == 270 {
        std::mem::swap(&mut w, &mut h);
        if let Some((num, den)) = sar {
            sar = Some((den, num));
        }
    }
    resolve_target_dimensions_with_sar(preset_id, w, h, sar)
}

/// Choose a normalized output frame rate from the input clips, capped by the preset's `max_fps`.
pub fn resolve_target_fps(preset_id: ExportPresetId, clips: &[ResolvedTimelineClip]) -> f64 {
    let max_fps = preset_info(preset_id).max_fps as f64;
    let highest_valid = clips
        .iter()
        .map(|c| c.probe.fps)
        .filter(|fps| fps.is_finite() && *fps >= 1.0 && *fps <= 240.0)
        .fold(0.0_f64, f64::max);

    if highest_valid <= 0.0 {
        30.0_f64.min(max_fps)
    } else {
        highest_valid.min(max_fps)
    }
}

/// Choose output frame rate for NLE export, honoring `CustomExportSettings::fps`.
pub fn resolve_nle_target_fps(
    preset_id: ExportPresetId,
    clips: &[ResolvedNleClip],
    custom_export: Option<&CustomExportSettings>,
) -> f64 {
    if let Some(fps) = custom_export.and_then(|c| c.fps) {
        return (fps * 1_000.0).round() / 1_000.0;
    }
    let max_fps = preset_info(preset_id).max_fps as f64;
    let highest_valid = clips
        .iter()
        .map(|c| c.probe.fps)
        .filter(|fps| fps.is_finite() && *fps >= 1.0 && *fps <= 240.0)
        .fold(0.0_f64, f64::max);

    let resolved = if highest_valid <= 0.0 {
        30.0_f64.min(max_fps)
    } else {
        highest_valid.min(max_fps)
    };
    (resolved * 1_000.0).round() / 1_000.0
}

/// Validate and clamp trim bounds `[trim_start, trim_end]` against a clip's probed duration.
pub fn validate_trim_bounds(
    trim_start: f64,
    trim_end: f64,
    duration: f64,
) -> AppResult<(f64, f64)> {
    if !duration.is_finite() || duration <= 0.0 {
        return Err(AppError::Validation(
            "Clip duration must be a positive finite number".to_string(),
        ));
    }
    if !trim_start.is_finite() || !trim_end.is_finite() {
        return Err(AppError::Validation(
            "Trim start and end must be finite numbers".to_string(),
        ));
    }
    if trim_start < 0.0 {
        return Err(AppError::Validation(format!(
            "Trim start ({:.2}s) cannot be negative",
            trim_start
        )));
    }
    if trim_end > duration + 0.05 {
        return Err(AppError::Validation(format!(
            "Trim end ({:.2}s) exceeds clip duration ({:.2}s)",
            trim_end, duration
        )));
    }
    let clamped_end = trim_end.min(duration);
    if clamped_end <= trim_start {
        return Err(AppError::Validation(format!(
            "Trim start ({:.2}s) must be less than trim end ({:.2}s)",
            trim_start, clamped_end
        )));
    }
    if clamped_end - trim_start + 1e-9 < MIN_CLIP_DURATION_SECS {
        return Err(AppError::Validation(
            "Trimmed clip duration must be at least 0.1s".to_string(),
        ));
    }
    Ok((trim_start, clamped_end))
}

/// Validate reel-wide transition duration.
pub fn validate_transition_secs(transition_secs: f64) -> AppResult<f64> {
    if !transition_secs.is_finite()
        || transition_secs < 0.0
        || transition_secs > MAX_TRANSITION_SECS
    {
        return Err(AppError::Validation(format!(
            "Transition duration must be between 0.0 and {:.1} seconds",
            MAX_TRANSITION_SECS
        )));
    }
    Ok(transition_secs)
}

/// Validate per-clip speed multiplier (`0.25x`–`4.0x`).
pub fn validate_clip_speed(speed: f64) -> AppResult<f64> {
    if !speed.is_finite() || !(MIN_CLIP_SPEED..=MAX_CLIP_SPEED).contains(&speed) {
        return Err(AppError::Validation(format!(
            "Clip speed must be between {:.2}x and {:.2}x",
            MIN_CLIP_SPEED, MAX_CLIP_SPEED
        )));
    }
    Ok(speed)
}

/// Validate audio volume multiplier (`0.0`–`2.0`).
pub fn validate_volume(volume: f64) -> AppResult<f64> {
    if !volume.is_finite() || !(MIN_AUDIO_VOLUME..=MAX_AUDIO_VOLUME).contains(&volume) {
        return Err(AppError::Validation(format!(
            "Audio volume must be between {:.1} and {:.1}",
            MIN_AUDIO_VOLUME, MAX_AUDIO_VOLUME
        )));
    }
    Ok(volume)
}

/// Validate non-negative finite audio fade duration.
pub fn validate_fade(fade_secs: f64, label: &str) -> AppResult<f64> {
    if !fade_secs.is_finite() || fade_secs < 0.0 {
        return Err(AppError::Validation(format!(
            "{} must be a finite non-negative duration",
            label
        )));
    }
    Ok(fade_secs)
}

/// Validate right-angle rotation (`0`, `90`, `180`, `270`).
pub fn validate_rotation(rotation: i32) -> AppResult<i32> {
    let normalized = rotation.rem_euclid(360);
    if !matches!(normalized, 0 | 90 | 180 | 270) {
        return Err(AppError::Validation(format!(
            "Rotation must be a multiple of 90 degrees (got {})",
            rotation
        )));
    }
    Ok(normalized)
}

/// Validate normalized crop bounds (`GE3`).
pub fn validate_crop(crop: NormalizedCrop) -> AppResult<NormalizedCrop> {
    if !crop.x.is_finite()
        || !crop.y.is_finite()
        || !crop.width.is_finite()
        || !crop.height.is_finite()
    {
        return Err(AppError::Validation(
            "Crop coordinates must be finite numbers".to_string(),
        ));
    }
    if crop.x < 0.0 || crop.y < 0.0 {
        return Err(AppError::Validation(
            "Crop origin (x, y) cannot be negative".to_string(),
        ));
    }
    if crop.width < MIN_CROP_SIZE || crop.height < MIN_CROP_SIZE {
        return Err(AppError::Validation(format!(
            "Crop width and height must be at least {:.2}",
            MIN_CROP_SIZE
        )));
    }
    if crop.x + crop.width > 1.0 + 1e-6 || crop.y + crop.height > 1.0 + 1e-6 {
        return Err(AppError::Validation(
            "Crop rectangle must stay within [0.0, 1.0] bounds".to_string(),
        ));
    }
    let x = crop.x.clamp(0.0, 1.0 - MIN_CROP_SIZE);
    let y = crop.y.clamp(0.0, 1.0 - MIN_CROP_SIZE);
    Ok(NormalizedCrop {
        x,
        y,
        width: crop
            .width
            .clamp(MIN_CROP_SIZE, (1.0 - x).max(MIN_CROP_SIZE)),
        height: crop
            .height
            .clamp(MIN_CROP_SIZE, (1.0 - y).max(MIN_CROP_SIZE)),
    })
}

/// Validate color equalizer parameters (`GE3`).
pub fn validate_color(color: ColorAdjustments) -> AppResult<ColorAdjustments> {
    if !color.brightness.is_finite() || !(-1.0..=1.0).contains(&color.brightness) {
        return Err(AppError::Validation(
            "Color brightness must be between -1.0 and 1.0".to_string(),
        ));
    }
    if !color.contrast.is_finite() || !(0.0..=3.0).contains(&color.contrast) {
        return Err(AppError::Validation(
            "Color contrast must be between 0.0 and 3.0".to_string(),
        ));
    }
    if !color.saturation.is_finite() || !(0.0..=3.0).contains(&color.saturation) {
        return Err(AppError::Validation(
            "Color saturation must be between 0.0 and 3.0".to_string(),
        ));
    }
    if !color.gamma.is_finite() || !(0.1..=10.0).contains(&color.gamma) {
        return Err(AppError::Validation(
            "Color gamma must be between 0.1 and 10.0".to_string(),
        ));
    }
    Ok(color)
}

/// Validate a single per-boundary transition.
pub fn validate_boundary_transition(t: BoundaryTransition) -> AppResult<BoundaryTransition> {
    let duration = validate_transition_secs(t.duration)?;
    if t.kind == TransitionKind::Cut {
        Ok(BoundaryTransition::default())
    } else {
        Ok(BoundaryTransition {
            kind: t.kind,
            duration,
        })
    }
}

/// Validate an external audio track clip (`GE4`).
pub fn validate_audio_clip(clip: &ResolvedAudioClip) -> AppResult<(f64, f64)> {
    if clip.track_index >= MAX_AUDIO_TRACKS {
        return Err(AppError::Validation(format!(
            "Audio track index {} exceeds maximum supported tracks ({})",
            clip.track_index, MAX_AUDIO_TRACKS
        )));
    }
    if !clip.timeline_offset.is_finite() || clip.timeline_offset < 0.0 {
        return Err(AppError::Validation(
            "Audio timeline_offset must be a finite non-negative number".to_string(),
        ));
    }
    validate_volume(clip.volume)?;
    validate_fade(clip.fade_in, "Audio fade_in")?;
    validate_fade(clip.fade_out, "Audio fade_out")?;
    validate_trim_bounds(clip.trim_start, clip.trim_end, clip.probe.duration)
}

/// Validate `CustomExportSettings` up front before spawning FFmpeg (`GE9`).
pub fn validate_custom_export_settings(custom: &CustomExportSettings) -> AppResult<()> {
    // Enforce valid container <-> codec pairs strictly.
    let valid_pair = matches!(
        (custom.container, custom.video_codec),
        (ExportContainer::Mp4, ExportVideoCodec::H264)
            | (ExportContainer::Webm, ExportVideoCodec::Vp9)
    );
    if !valid_pair {
        return Err(AppError::Validation(format!(
            "Incompatible container {:?} and video codec {:?} (MP4 requires H.264; WebM requires VP9)",
            custom.container, custom.video_codec
        )));
    }

    match (custom.width, custom.height) {
        (Some(w), Some(h)) => {
            if !(MIN_CUSTOM_DIM..=MAX_CUSTOM_DIM).contains(&w)
                || !(MIN_CUSTOM_DIM..=MAX_CUSTOM_DIM).contains(&h)
            {
                return Err(AppError::Validation(format!(
                    "Custom dimensions ({}x{}) must be within {}..={}",
                    w, h, MIN_CUSTOM_DIM, MAX_CUSTOM_DIM
                )));
            }
            if !w.is_multiple_of(2) || !h.is_multiple_of(2) {
                return Err(AppError::Validation(format!(
                    "Custom dimensions ({}x{}) must both be even numbers",
                    w, h
                )));
            }
        }
        (None, None) => {}
        _ => {
            return Err(AppError::Validation(
                "Custom width and height must either both be specified or both be omitted"
                    .to_string(),
            ));
        }
    }

    if let Some(fps) = custom.fps {
        if !fps.is_finite() || !(MIN_CUSTOM_FPS..=MAX_CUSTOM_FPS).contains(&fps) {
            return Err(AppError::Validation(format!(
                "Custom FPS must be between {:.0} and {:.0}",
                MIN_CUSTOM_FPS, MAX_CUSTOM_FPS
            )));
        }
    }

    if let Some(crf) = custom.crf {
        if crf > MAX_CRF {
            return Err(AppError::Validation(format!(
                "Custom CRF ({}) must be between 0 and {}",
                crf, MAX_CRF
            )));
        }
    }

    if let Some(bitrate) = custom.video_bitrate_kbps {
        if !(MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&bitrate) {
            return Err(AppError::Validation(format!(
                "Custom video bitrate ({} kbps) must be between {} and {} kbps",
                bitrate, MIN_BITRATE_KBPS, MAX_BITRATE_KBPS
            )));
        }
    }

    Ok(())
}

/// Validate a resolved overlay's timing, opacity, and geometry (`GE5`).
pub fn validate_overlay_params(
    start_time: f64,
    end_time: f64,
    opacity: f64,
    rect: Option<(f64, f64, f64, f64)>,
) -> AppResult<()> {
    if !start_time.is_finite() || !end_time.is_finite() || start_time < 0.0 || end_time < 0.0 {
        return Err(AppError::Validation(
            "Overlay start_time and end_time must be finite non-negative numbers".to_string(),
        ));
    }
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(AppError::Validation(
            "Overlay opacity must be between 0.0 and 1.0".to_string(),
        ));
    }
    if let Some((x, y, w, h)) = rect {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return Err(AppError::Validation(
                "Overlay position and size must be finite numbers".to_string(),
            ));
        }
        if w <= 0.0
            || h <= 0.0
            || w > 2.0
            || h > 2.0
            || !(-1.0..=1.0).contains(&x)
            || !(-1.0..=1.0).contains(&y)
        {
            return Err(AppError::Validation(
                "Overlay image geometry is out of valid normalized bounds".to_string(),
            ));
        }
    }
    Ok(())
}

/// Compute per-boundary effective crossfade durations (`GE2`).
///
/// Each boundary between adjacent clips `i` and `i + 1` is clamped to
/// `min(requested, prev_dur * 0.4, next_dur * 0.4)`. Values below `0.1s`
/// fall back to `0.0` (hard cut). Single-clip reels always return an empty vec.
pub fn compute_effective_transitions(durations: &[f64], requested_secs: f64) -> Vec<f64> {
    if durations.len() <= 1 || !requested_secs.is_finite() || requested_secs < 0.1 {
        return vec![0.0; durations.len().saturating_sub(1)];
    }

    durations
        .windows(2)
        .map(|pair| {
            let max_allowed = (pair[0] * 0.4).min(pair[1] * 0.4);
            let effective = requested_secs.min(max_allowed);
            if effective + 1e-9 < 0.1 {
                0.0
            } else {
                (effective * 1_000.0).round() / 1_000.0
            }
        })
        .collect()
}

/// Compute per-boundary effective `(TransitionKind, duration)` pairs against
/// post-speed quantized clip durations (`GE1`).
pub fn compute_effective_boundary_transitions(
    durations: &[f64],
    transitions: &[BoundaryTransition],
) -> Vec<(TransitionKind, f64)> {
    let boundary_count = durations.len().saturating_sub(1);
    if boundary_count == 0 {
        return Vec::new();
    }

    (0..boundary_count)
        .map(|idx| {
            let req = transitions.get(idx).copied().unwrap_or_default();
            if req.kind == TransitionKind::Cut || !req.duration.is_finite() || req.duration < 0.1 {
                return (TransitionKind::Cut, 0.0);
            }
            let max_allowed = (durations[idx] * 0.4).min(durations[idx + 1] * 0.4);
            let effective = req.duration.min(max_allowed);
            if effective + 1e-9 < 0.1 {
                (TransitionKind::Cut, 0.0)
            } else {
                (req.kind, (effective * 1_000.0).round() / 1_000.0)
            }
        })
        .collect()
}

/// Compute total expected output duration given per-clip trimmed durations and
/// effective per-boundary transition overlaps.
pub fn compute_total_duration(durations: &[f64], effective_transitions: &[f64]) -> f64 {
    let raw: f64 = durations.iter().sum();
    let overlap: f64 = effective_transitions.iter().sum();
    (raw - overlap).max(0.0)
}

/// Determine whether a legacy v1 `DesktopOriginal` export can use the lossless concat
/// stream-copy fast-path without re-encoding.
pub fn can_use_stream_copy_fast_path(
    preset_id: ExportPresetId,
    transition_secs: f64,
    clips: &[ResolvedTimelineClip],
) -> bool {
    let nle_clips: Vec<ResolvedNleClip> = clips.iter().map(ResolvedNleClip::from).collect();
    let transitions = if clips.len() > 1 && transition_secs > 0.0 {
        vec![
            BoundaryTransition {
                kind: TransitionKind::Fade,
                duration: transition_secs,
            };
            clips.len() - 1
        ]
    } else {
        Vec::new()
    };
    can_use_nle_stream_copy_fast_path(preset_id, &nle_clips, &transitions, &[], &[], None)
}

/// Determine whether an NLE `DesktopOriginal` export can use the lossless concat
/// stream-copy fast-path without re-encoding (`GE2`).
pub fn can_use_nle_stream_copy_fast_path(
    preset_id: ExportPresetId,
    clips: &[ResolvedNleClip],
    transitions: &[BoundaryTransition],
    audio_clips: &[ResolvedAudioClip],
    overlays: &[ResolvedExportOverlay],
    custom_export: Option<&CustomExportSettings>,
) -> bool {
    if preset_id != ExportPresetId::DesktopOriginal || clips.is_empty() {
        return false;
    }

    // Any external audio, overlay, or custom export override disables stream copy (`GE2`).
    if !audio_clips.is_empty()
        || !overlays.is_empty()
        || custom_export.is_some_and(CustomExportSettings::has_overrides)
    {
        return false;
    }

    // Any per-clip NLE edit disables stream copy (`GE2`).
    if clips.iter().any(ResolvedNleClip::has_non_identity_edits) {
        return false;
    }

    if !transitions.is_empty() {
        let durations: Vec<f64> = clips
            .iter()
            .map(|c| (c.trim_end - c.trim_start).max(0.0))
            .collect();
        if compute_effective_boundary_transitions(&durations, transitions)
            .iter()
            .any(|&(kind, dur)| kind != TransitionKind::Cut && dur > 0.0)
        {
            return false;
        }
    }

    let first = &clips[0];
    let first_video_ok = matches!(
        (
            first.probe.video_codec.as_deref(),
            first.probe.pix_fmt.as_deref()
        ),
        (Some("h264"), Some("yuv420p" | "yuvj420p"))
    );
    if !first_video_ok
        || first.probe.stream_copy_signature.is_none()
        || first.probe.fps > 60.0
        || first.probe.width == 0
        || first.probe.height == 0
        || !first.probe.width.is_multiple_of(2)
        || !first.probe.height.is_multiple_of(2)
    {
        return false;
    }

    let first_audio_ok = match (first.probe.has_audio, first.probe.audio_codec.as_deref()) {
        (false, _) => true,
        (true, Some("aac" | "mp3")) => true,
        (true, _) => false,
    };
    if !first_audio_ok {
        return false;
    }

    for clip in clips {
        // Any non-trivial trim requires re-encoding for frame-accurate cuts.
        if clip.trim_start > 1e-3 || clip.trim_end + 1e-3 < clip.probe.duration {
            return false;
        }
        if clip.probe.width != first.probe.width
            || clip.probe.height != first.probe.height
            || clip.probe.video_codec != first.probe.video_codec
            || clip.probe.pix_fmt != first.probe.pix_fmt
            || clip.probe.has_audio != first.probe.has_audio
            || clip.probe.audio_codec != first.probe.audio_codec
            || clip.probe.stream_copy_signature != first.probe.stream_copy_signature
        {
            return false;
        }
        if clip.probe.fps.is_finite()
            && first.probe.fps.is_finite()
            && (clip.probe.fps - first.probe.fps).abs() > 0.5
        {
            return false;
        }
    }

    true
}

/// Non-blocking platform duration advisory warnings (`GE8`).
pub fn platform_duration_warnings(preset_id: ExportPresetId, total_duration: f64) -> Vec<String> {
    if !total_duration.is_finite() || total_duration <= 0.0 {
        return Vec::new();
    }

    match preset_id {
        ExportPresetId::Vertical9x16 => {
            if total_duration > 180.0 {
                vec![format!(
                    "Reel is {:.0}s — exceeds YouTube Shorts (3m) and Instagram Reels (90s recommended) limits.",
                    total_duration
                )]
            } else if total_duration > 90.0 {
                vec![format!(
                    "Reel is {:.0}s — exceeds Instagram Reels' 90s recommendation (still within YouTube Shorts 3m and TikTok limits).",
                    total_duration
                )]
            } else if total_duration > 60.0 {
                vec![format!(
                    "Reel is {:.0}s — longer than 60s; check platform placement limits if posting to strict 60s feeds.",
                    total_duration
                )]
            } else {
                Vec::new()
            }
        }
        ExportPresetId::InstagramSquare | ExportPresetId::InstagramPortrait => {
            if total_duration > 60.0 {
                vec![format!(
                    "Reel is {:.0}s — exceeds the classic 60s Instagram Feed recommendation.",
                    total_duration
                )]
            } else {
                Vec::new()
            }
        }
        ExportPresetId::TwitterX => {
            if total_duration > 140.0 {
                vec![format!(
                    "Reel is {:.0}s — exceeds the standard X / Twitter 2m 20s (140s) video duration limit.",
                    total_duration
                )]
            } else {
                Vec::new()
            }
        }
        ExportPresetId::DesktopOriginal | ExportPresetId::YouTube1080p => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_crop_near_edge_float_rounding_does_not_panic() {
        // Near-edge float rounding within the 1e-6 tolerance must clamp cleanly instead of
        // panicking in `f64::clamp` (`min > max`) when `crop.x > 1.0 - MIN_CROP_SIZE`.
        let right_edge = validate_crop(NormalizedCrop {
            x: 0.9500005,
            y: 0.0,
            width: MIN_CROP_SIZE,
            height: 1.0,
        })
        .expect("right-edge float overshoot within 1e-6 should succeed");
        assert!((right_edge.x - 0.95).abs() < 1e-12);
        assert!((right_edge.width - MIN_CROP_SIZE).abs() < 1e-12);
        assert!(right_edge.x + right_edge.width <= 1.0 + 1e-12);

        let bottom_edge = validate_crop(NormalizedCrop {
            x: 0.0,
            y: 0.9500009,
            width: 1.0,
            height: MIN_CROP_SIZE,
        })
        .expect("bottom-edge float overshoot within 1e-6 should succeed");
        assert!((bottom_edge.y - 0.95).abs() < 1e-12);
        assert!((bottom_edge.height - MIN_CROP_SIZE).abs() < 1e-12);
        assert!(bottom_edge.y + bottom_edge.height <= 1.0 + 1e-12);

        // Overshoot beyond 1e-6 must still be rejected.
        assert!(validate_crop(NormalizedCrop {
            x: 0.9501,
            y: 0.0,
            width: MIN_CROP_SIZE,
            height: 1.0,
        })
        .is_err());
    }
}
