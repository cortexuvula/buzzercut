use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::error::{ffmpeg_not_found_error, AppError, AppResult};

/// Maximum number of stderr bytes retained from FFmpeg for error reporting.
const MAX_STDERR_CAPTURE_BYTES: usize = 64 * 1024;

/// Minimum valid trimmed clip duration in seconds.
pub const MIN_CLIP_DURATION_SECS: f64 = 0.1;

/// Maximum allowed reel-wide crossfade duration in seconds.
pub const MAX_TRANSITION_SECS: f64 = 3.0;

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
    sample_aspect_ratio: Option<(u32, u32)>,
    #[serde(default, skip_serializing)]
    stream_copy_signature: Option<Vec<serde_json::Value>>,
}

/// A single timeline clip reference sent by the frontend for export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineClipSpec {
    pub asset_id: String,
    pub trim_start: f64,
    pub trim_end: f64,
}

/// Backend-resolved timeline clip ready for FFmpeg graph generation and export.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTimelineClip {
    pub source_path: PathBuf,
    pub trim_start: f64,
    pub trim_end: f64,
    pub probe: MediaProbeInfo,
}

/// Persisted timeline entry inside an `EditorDraft`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorDraftItem {
    pub clip_id: Option<i64>,
    pub source_path: String,
    pub trim_start: f64,
    pub trim_end: f64,
}

/// Persisted editor draft stored per source video in SQLite.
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

/// Request payload for `export_video`.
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
    fn check_cancelled(&self) -> AppResult<()> {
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

/// Round any dimension up to an even number (minimum 2) as required by H.264 `yuv420p`.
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
fn resolve_target_dimensions_with_sar(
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

/// Compute total expected output duration given per-clip trimmed durations and
/// effective per-boundary transition overlaps.
pub fn compute_total_duration(durations: &[f64], effective_transitions: &[f64]) -> f64 {
    let raw: f64 = durations.iter().sum();
    let overlap: f64 = effective_transitions.iter().sum();
    (raw - overlap).max(0.0)
}

/// Determine whether a `DesktopOriginal` export can use the lossless concat
/// stream-copy fast-path without re-encoding.
pub fn can_use_stream_copy_fast_path(
    preset_id: ExportPresetId,
    transition_secs: f64,
    clips: &[ResolvedTimelineClip],
) -> bool {
    if preset_id != ExportPresetId::DesktopOriginal || clips.is_empty() {
        return false;
    }

    if transition_secs > 0.0 {
        let durations: Vec<f64> = clips
            .iter()
            .map(|c| (c.trim_end - c.trim_start).max(0.0))
            .collect();
        if compute_effective_transitions(&durations, transition_secs)
            .iter()
            .any(|&t| t > 0.0)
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
        if clip.trim_start > 0.0 || clip.trim_end < clip.probe.duration {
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

/// Build the normalized FFmpeg `filter_complex` script for assembling, framing,
/// trimming, and transitioning a sequence of clips.
///
/// Handles:
/// - `GE1`: mixed silent + audio clips via trimmed `anullsrc` synthesis (or video-only if none have audio)
/// - `GE2`: clamped crossfades with automatic hard-cut fallback when clips are short or count == 1
/// - `GE3`: heterogeneous resolutions, odd dimensions, VFR, and non-square pixels via `scale`/framing + `setsar=1` + `fps` + `settb=AVTB` + `format=yuv420p` + `aresample`
pub fn build_filter_complex(
    clips: &[ResolvedTimelineClip],
    preset_id: ExportPresetId,
    framing_mode: FramingMode,
    requested_transition_secs: f64,
) -> AppResult<FilterGraphPlan> {
    if clips.is_empty() {
        return Err(AppError::Validation(
            "Cannot export an empty timeline — add at least one clip".to_string(),
        ));
    }

    let requested_transition = validate_transition_secs(requested_transition_secs)?;

    let mut trimmed_bounds = Vec::with_capacity(clips.len());
    for (idx, clip) in clips.iter().enumerate() {
        let (start, end) =
            validate_trim_bounds(clip.trim_start, clip.trim_end, clip.probe.duration)
                .map_err(|e| AppError::Validation(format!("Clip #{}: {}", idx + 1, e)))?;
        trimmed_bounds.push((start, end));
    }

    let (target_w, target_h) = resolve_target_dimensions_with_sar(
        preset_id,
        clips[0].probe.width,
        clips[0].probe.height,
        clips[0].probe.sample_aspect_ratio,
    )?;
    let target_fps = (resolve_target_fps(preset_id, clips) * 1_000.0).round() / 1_000.0;

    // Quantize every clip's video and audio trim bounds onto the `target_fps` frame grid
    // so video frame counts, audio durations, and xfade offsets never drift apart.
    struct QuantizedTrim {
        first_frame: f64,
        end_frame: f64,
        actual_start: f64,
        actual_end: f64,
        actual_dur: f64,
    }
    let mut quantized_trims = Vec::with_capacity(clips.len());
    let mut quantized_durations = Vec::with_capacity(clips.len());
    for &(start, end) in &trimmed_bounds {
        let raw_seg_dur = end - start;
        let first_frame = (start * target_fps).floor();
        let frame_count = (raw_seg_dur * target_fps).round().max(1.0);
        let end_frame = first_frame + frame_count;
        let actual_start = first_frame / target_fps;
        let actual_dur = frame_count / target_fps;
        let actual_end = actual_start + actual_dur;
        quantized_durations.push(actual_dur);
        quantized_trims.push(QuantizedTrim {
            first_frame,
            end_frame,
            actual_start,
            actual_end,
            actual_dur,
        });
    }

    let effective_transitions =
        compute_effective_transitions(&quantized_durations, requested_transition);
    let has_any_audio = clips.iter().any(|c| c.probe.has_audio);

    // Keep gblur sigma valid even on small test resolutions (sigma must stay small relative to dims).
    let blur_sigma = ((target_w.min(target_h) as f64) * 0.025).clamp(4.0, 24.0);
    let fit_scale = format!(
        "scale=w='if(gte(dar,{target_w}/{target_h}),{target_w},max(2,2*floor({target_h}*dar/2)))':h='if(gte(dar,{target_w}/{target_h}),max(2,2*floor({target_w}/dar/2)),{target_h})',setsar=1"
    );
    let cover_scale = format!(
        "scale=w='if(gte(dar,{target_w}/{target_h}),2*ceil({target_h}*dar/2),{target_w})':h='if(gte(dar,{target_w}/{target_h}),{target_h},2*ceil({target_w}/dar/2))',setsar=1"
    );

    let mut chains: Vec<String> = Vec::new();

    for (i, clip) in clips.iter().enumerate() {
        let qt = &quantized_trims[i];

        let base_v = format!(
            "[{i}:V:0]fps={target_fps:.3}:start_time=0:round=up,trim=start_frame={first_frame:.0}:end_frame={end_frame:.0},setpts=PTS-STARTPTS,settb=AVTB",
            first_frame = qt.first_frame,
            end_frame = qt.end_frame,
        );

        match framing_mode {
            FramingMode::BlurFill => {
                chains.push(format!("{base_v},split=2[bg{i}][fg{i}]"));
                chains.push(format!(
                    "[bg{i}]{cover_scale},crop={w}:{h},gblur=sigma={sigma:.1},format=yuv420p[bgb{i}]",
                    w = target_w,
                    h = target_h,
                    sigma = blur_sigma,
                ));
                chains.push(format!("[fg{i}]{fit_scale},format=yuv420p[fgs{i}]",));
                chains.push(format!(
                    "[bgb{i}][fgs{i}]overlay=(W-w)/2:(H-h)/2,setsar=1,settb=AVTB,format=yuv420p[v{i}]",
                ));
            }
            FramingMode::CenterCrop => {
                chains.push(format!(
                    "{base_v},{cover_scale},crop={w}:{h},settb=AVTB,format=yuv420p[v{i}]",
                    w = target_w,
                    h = target_h,
                ));
            }
            FramingMode::Letterbox => {
                chains.push(format!(
                    "{base_v},{fit_scale},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,settb=AVTB,format=yuv420p[v{i}]",
                    w = target_w,
                    h = target_h,
                ));
            }
        }

        if has_any_audio {
            if clip.probe.has_audio {
                chains.push(format!(
                    "[{i}:a:0]atrim=start={start:.6}:end={end:.6},asetpts=PTS-{start:.6}/TB,aresample=48000:async=1:first_pts=0,aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_dur={seg_dur:.6},atrim=duration={seg_dur:.6}[a{i}]",
                    start = qt.actual_start,
                    end = qt.actual_end,
                    seg_dur = qt.actual_dur,
                ));
            } else {
                chains.push(format!(
                    "anullsrc=r=48000:cl=stereo,atrim=0:{seg_dur:.6},asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:channel_layouts=stereo[a{i}]",
                    seg_dur = qt.actual_dur,
                ));
            }
        }
    }

    let (video_out_label, audio_out_label, total_duration) = if clips.len() == 1 {
        (
            "[v0]".to_string(),
            if has_any_audio {
                Some("[a0]".to_string())
            } else {
                None
            },
            quantized_durations[0],
        )
    } else if effective_transitions.iter().all(|&t| t <= 0.0) {
        let mut concat_inputs = String::new();
        for i in 0..clips.len() {
            concat_inputs.push_str(&format!("[v{i}]"));
            if has_any_audio {
                concat_inputs.push_str(&format!("[a{i}]"));
            }
        }
        let total = compute_total_duration(&quantized_durations, &effective_transitions);
        if has_any_audio {
            chains.push(format!(
                "{concat_inputs}concat=n={}:v=1:a=1[vout][aout]",
                clips.len()
            ));
            ("[vout]".to_string(), Some("[aout]".to_string()), total)
        } else {
            chains.push(format!(
                "{concat_inputs}concat=n={}:v=1:a=0[vout]",
                clips.len()
            ));
            ("[vout]".to_string(), None, total)
        }
    } else {
        let mut cur_v = "v0".to_string();
        let mut cur_a = "a0".to_string();
        let mut timeline_dur = quantized_durations[0];

        for i in 1..clips.len() {
            let is_last = i == clips.len() - 1;
            let next_v = if is_last {
                "vout".to_string()
            } else {
                format!("vx{i}")
            };
            let next_a = if is_last {
                "aout".to_string()
            } else {
                format!("ax{i}")
            };
            let fade = effective_transitions[i - 1];

            if fade > 0.0 {
                // Keep xfade offset strictly below the accumulated quantized video duration
                // so input 1 never reaches EOF before the transition begins.
                let max_offset = ((timeline_dur - 0.001).max(0.0) * 1_000.0).floor() / 1_000.0;
                let offset =
                    (((timeline_dur - fade) * 1_000.0).round() / 1_000.0).clamp(0.0, max_offset);
                chains.push(format!(
                    "[{cur_v}][v{i}]xfade=transition=fade:duration={fade:.3}:offset={offset:.3}[{next_v}]"
                ));
                if has_any_audio {
                    chains.push(format!(
                        "[{cur_a}][a{i}]acrossfade=d={fade:.3}:c1=tri:c2=tri[{next_a}]"
                    ));
                }
                timeline_dur = offset + quantized_durations[i];
            } else {
                chains.push(format!("[{cur_v}][v{i}]concat=n=2:v=1:a=0[{next_v}]"));
                if has_any_audio {
                    chains.push(format!("[{cur_a}][a{i}]concat=n=2:v=0:a=1[{next_a}]"));
                }
                timeline_dur += quantized_durations[i];
            }

            cur_v = next_v;
            cur_a = next_a;
        }

        (
            format!("[{cur_v}]"),
            if has_any_audio {
                Some(format!("[{cur_a}]"))
            } else {
                None
            },
            timeline_dur.max(0.0),
        )
    };

    Ok(FilterGraphPlan {
        script: chains.join(";\n"),
        video_out_label,
        audio_out_label,
        target_width: target_w,
        target_height: target_h,
        target_fps,
        total_duration,
        effective_transitions,
    })
}

/// RAII guard that removes a temporary export/script/concat file unless disarmed.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn write(path: PathBuf, contents: &str) -> AppResult<Self> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let guard = Self::new(path);
        let result = file.write_all(contents.as_bytes());
        drop(file);
        result?;
        Ok(guard)
    }

    fn reserve(path: PathBuf) -> AppResult<Self> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self::new(path))
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("TempFileGuard still armed")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref path) = self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Generate a unique sibling temp file path in the parent directory of `base_path`.
fn unique_sibling_temp_path(base_path: &Path, suffix: &str) -> AppResult<PathBuf> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let parent = base_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AppError::Export("Output path has no parent directory".to_string()))?;
    Ok(parent.join(format!(".buzzercut.{pid}.{seq}.{suffix}")))
}

/// Escape a path for FFmpeg's concat demuxer `file '...'` syntax.
///
/// Relative paths are absolutized against the current working directory so
/// concat lists written beside `output_path` always resolve to the same file.
fn escape_concat_path(path: &Path) -> AppResult<String> {
    let abs_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| AppError::Export(format!("Failed to resolve working directory: {}", e)))?
            .join(path)
    };
    let s = abs_path
        .to_str()
        .ok_or_else(|| AppError::Export("Input path contains non-UTF8 characters".to_string()))?;
    if s.contains(['\r', '\n']) {
        return Err(AppError::Export(
            "Input path cannot be represented in a concat list".to_string(),
        ));
    }
    Ok(s.replace('\'', "'\\''"))
}

/// Parse an ffprobe sample aspect ratio string (e.g. `"32:27"`, `"4:3"`).
fn parse_ffprobe_sar(sar: &str) -> Option<(u32, u32)> {
    let trimmed = sar.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("N/A") {
        return None;
    }
    let (num_s, den_s) = trimmed
        .split_once(':')
        .or_else(|| trimmed.split_once('/'))?;
    let num: u32 = num_s.trim().parse().ok()?;
    let den: u32 = den_s.trim().parse().ok()?;
    if num == 0 || den == 0 {
        return None;
    }
    Some((num, den))
}

/// Parse an FFmpeg/Matroska `DURATION` tag (`HH:MM:SS[.fff]` or decimal seconds).
fn parse_ffmpeg_duration_tag(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(':') {
        let mut parts = trimmed.split(':');
        let h_s = parts.next()?.trim();
        let m_s = parts.next()?.trim();
        let s_s = parts.next()?.trim();
        if parts.next().is_some()
            || h_s.starts_with('-')
            || m_s.starts_with('-')
            || s_s.starts_with('-')
        {
            return None;
        }
        let h: f64 = h_s.parse().ok()?;
        let m: f64 = m_s.parse().ok()?;
        let s: f64 = s_s.parse().ok()?;
        if !h.is_finite() || !m.is_finite() || !s.is_finite() || h < 0.0 || m < 0.0 || s < 0.0 {
            return None;
        }
        let total = h * 3600.0 + m * 60.0 + s;
        if total.is_finite() && total > 0.0 {
            Some(total)
        } else {
            None
        }
    } else {
        let val: f64 = trimmed.parse().ok()?;
        if val.is_finite() && val > 0.0 {
            Some(val)
        } else {
            None
        }
    }
}

/// Extract per-stream duration from `stream.duration` or MKV/WebM `stream.tags.DURATION*`.
fn parse_stream_duration(stream: &serde_json::Value) -> Option<f64> {
    if let Some(d) = stream
        .get("duration")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
    {
        return Some(d);
    }

    let tags = stream.get("tags")?.as_object()?;
    if let Some(d) = tags
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("DURATION"))
        .find_map(|(_, v)| v.as_str().and_then(parse_ffmpeg_duration_tag))
    {
        return Some(d);
    }

    let mut prefixed: Vec<(&str, &str)> = tags
        .iter()
        .filter_map(|(k, v)| {
            if k.get(..9)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("duration-"))
            {
                v.as_str().map(|val| (k.as_str(), val))
            } else {
                None
            }
        })
        .collect();
    prefixed.sort_by_key(|(k, _)| *k);
    prefixed
        .into_iter()
        .find_map(|(_, val)| parse_ffmpeg_duration_tag(val))
}

/// Check probed initial packets for MP4 edit-list pre-roll (discarded frames or
/// negative timestamps beyond normal B-frame reorder / single AAC priming packet).
fn has_edit_list_preroll_packets(root: &serde_json::Value, has_b_frames: i64, fps: f64) -> bool {
    let Some(packets) = root.get("packets").and_then(|p| p.as_array()) else {
        return false;
    };

    let max_video_bframe_reorder = if has_b_frames > 0 {
        (has_b_frames as f64) / fps.max(1.0) + 0.01
    } else {
        0.001
    };

    let mut audio_packets_seen = 0usize;

    for packet in packets {
        let codec_type = packet
            .get("codec_type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let flags = packet
            .get("flags")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let is_discard = flags.contains('D');
        let pts_time = packet
            .get("pts_time")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|t| t.is_finite());
        let dts_time = packet
            .get("dts_time")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|t| t.is_finite());

        if codec_type == "video" {
            if is_discard
                || pts_time.is_some_and(|pts| pts < -0.001)
                || dts_time.is_some_and(|dts| dts < -max_video_bframe_reorder)
            {
                return true;
            }
        } else if codec_type == "audio" {
            let idx = audio_packets_seen;
            audio_packets_seen += 1;

            let is_negative = pts_time.is_some_and(|pts| pts < -0.001)
                || dts_time.is_some_and(|dts| dts < -0.001);
            if is_discard || is_negative {
                let has_skip_samples = packet
                    .get("side_data_list")
                    .and_then(|list| list.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|entry| {
                            entry
                                .get("side_data_type")
                                .and_then(|t| t.as_str())
                                .is_some_and(|t| t.eq_ignore_ascii_case("Skip Samples"))
                        })
                    });
                let within_priming_window = pts_time.is_none_or(|pts| pts >= -0.05)
                    && dts_time.is_none_or(|dts| dts >= -0.05);

                if !(idx == 0 && has_skip_samples && within_priming_window) {
                    return true;
                }
            }
        }
    }

    false
}

/// Parse an ffprobe rational or decimal frame-rate string (e.g. `"30000/1001"`, `"60/1"`).
fn parse_ffprobe_rate(rate: &str) -> Option<f64> {
    let trimmed = rate.trim();
    if trimmed.is_empty() || trimmed == "0/0" {
        return None;
    }
    if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num: f64 = num_s.trim().parse().ok()?;
        let den: f64 = den_s.trim().parse().ok()?;
        if !num.is_finite() || !den.is_finite() || den <= 0.0 || num <= 0.0 {
            return None;
        }
        let val = num / den;
        if val.is_finite() && val > 0.0 {
            Some(val)
        } else {
            None
        }
    } else {
        let val: f64 = trimmed.parse().ok()?;
        if val.is_finite() && val > 0.0 {
            Some(val)
        } else {
            None
        }
    }
}

/// Parse `ffprobe -print_format json -show_format -show_streams` output into `MediaProbeInfo`.
fn parse_media_probe_json(json_str: &str) -> AppResult<MediaProbeInfo> {
    let root: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|e| AppError::Export(format!("Failed to parse ffprobe JSON: {}", e)))?;

    let format_duration = root
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0);

    let streams = root
        .get("streams")
        .and_then(|s| s.as_array())
        .ok_or_else(|| AppError::Export("ffprobe output missing streams array".to_string()))?;

    let mut video_stream: Option<&serde_json::Value> = None;
    let mut audio_stream: Option<&serde_json::Value> = None;
    let mut audio_codec: Option<String> = None;

    for stream in streams {
        let codec_type = stream
            .get("codec_type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();

        if codec_type == "video" && video_stream.is_none() {
            let is_attached_pic = stream
                .get("disposition")
                .and_then(|d| d.get("attached_pic"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                == 1;
            if !is_attached_pic {
                video_stream = Some(stream);
            }
        } else if codec_type == "audio" && audio_stream.is_none() {
            audio_stream = Some(stream);
            audio_codec = stream
                .get("codec_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase());
        }
    }

    let v = video_stream
        .ok_or_else(|| AppError::Export("Media file contains no video stream".to_string()))?;

    let mut width = v
        .get("width")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .unwrap_or(0);
    let mut height = v
        .get("height")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .unwrap_or(0);

    // Account for display rotation metadata (±90° / ±270°) so DesktopOriginal matches viewer orientation.
    let tag_rotation = v
        .get("tags")
        .and_then(|t| t.get("rotate"))
        .and_then(|r| r.as_str())
        .and_then(|s| s.parse::<i32>().ok());
    let side_data_rotation = v
        .get("side_data_list")
        .and_then(|list| list.as_array())
        .and_then(|arr| {
            arr.iter()
                .find_map(|entry| entry.get("rotation").and_then(|r| r.as_i64()))
        })
        .map(|r| r as i32);
    let has_display_matrix = v
        .get("side_data_list")
        .and_then(|list| list.as_array())
        .is_some_and(|arr| {
            arr.iter().any(|entry| {
                entry
                    .get("side_data_type")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t.eq_ignore_ascii_case("Display Matrix"))
                    || entry.get("displaymatrix").is_some()
            })
        });

    let mut sample_aspect_ratio = v
        .get("sample_aspect_ratio")
        .and_then(|x| x.as_str())
        .and_then(parse_ffprobe_sar);

    let rotation = side_data_rotation
        .or(tag_rotation)
        .unwrap_or(0)
        .rem_euclid(360);
    if rotation == 90 || rotation == 270 {
        std::mem::swap(&mut width, &mut height);
        if let Some((num, den)) = sample_aspect_ratio {
            sample_aspect_ratio = Some((den, num));
        }
    }

    if width == 0 || height == 0 {
        return Err(AppError::Export(
            "Video stream has invalid dimensions (0x0)".to_string(),
        ));
    }

    let video_codec = v
        .get("codec_name")
        .and_then(|x| x.as_str())
        .map(|s| s.to_ascii_lowercase());
    let pix_fmt = v
        .get("pix_fmt")
        .and_then(|x| x.as_str())
        .map(|s| s.to_ascii_lowercase());

    let fps = v
        .get("avg_frame_rate")
        .and_then(|x| x.as_str())
        .and_then(parse_ffprobe_rate)
        .or_else(|| {
            v.get("r_frame_rate")
                .and_then(|x| x.as_str())
                .and_then(parse_ffprobe_rate)
        })
        .unwrap_or(30.0);

    let video_stream_duration = parse_stream_duration(v);
    let duration = video_stream_duration
        .or(format_duration)
        .ok_or_else(|| AppError::Export("Could not determine video duration".to_string()))?;

    let has_audio = audio_codec.is_some();
    let audio_stream_duration = audio_stream.and_then(parse_stream_duration);

    let has_duration_skew = (has_audio
        && audio_stream_duration.is_some_and(|ad| (duration - ad).abs() > 0.1))
        || format_duration.is_some_and(|fd| (duration - fd).abs() > 0.1);

    let parse_start_time = |stream: &serde_json::Value| -> Option<f64> {
        stream
            .get("start_time")
            .and_then(|x| x.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|t| t.is_finite())
    };
    let video_start_time = parse_start_time(v);
    let audio_start_time = audio_stream.and_then(parse_start_time);
    let has_start_time_skew = video_start_time.is_some_and(|t| t < -0.001)
        || audio_start_time.is_some_and(|t| t < -0.05)
        || match (video_start_time, audio_start_time) {
            (Some(vt), Some(at)) => (vt - at).abs() > 0.1,
            _ => false,
        };

    let has_nb_frames_skew = v
        .get("nb_frames")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .is_some_and(|nb_frames| {
            let expected = duration * fps;
            expected.is_finite()
                && expected > 0.0
                && (nb_frames as f64) > expected + (fps * 0.1).max(3.0)
        });

    let has_b_frames = v.get("has_b_frames").and_then(|x| x.as_i64()).unwrap_or(0);
    let has_preroll_packets = has_edit_list_preroll_packets(&root, has_b_frames, fps);

    let stream_copy_signature = (rotation == 0
        && !has_display_matrix
        && !has_duration_skew
        && !has_start_time_skew
        && !has_nb_frames_skew
        && !has_preroll_packets
        && sample_aspect_ratio.is_none_or(|(num, den)| num == den)
        && streams.len() == 1 + usize::from(has_audio)
        && v["extradata"].is_string()
        && streams.iter().all(|stream| stream["time_base"].is_string()))
    .then(|| {
        streams
            .iter()
            .map(|stream| {
                serde_json::json!([
                    stream["codec_type"],
                    stream["time_base"],
                    stream["extradata"],
                    stream["sample_rate"],
                    stream["channels"],
                    stream["channel_layout"],
                    stream["field_order"],
                    stream["color_range"],
                    stream["color_space"],
                    stream["color_transfer"],
                    stream["color_primaries"],
                ])
            })
            .collect()
    });

    Ok(MediaProbeInfo {
        duration,
        width,
        height,
        fps,
        has_audio,
        video_codec,
        audio_codec,
        pix_fmt,
        sample_aspect_ratio,
        stream_copy_signature,
    })
}

/// Canonicalize a destination path even when the target file does not yet exist
/// by canonicalizing its existing parent directory and appending the filename.
fn canonicalize_destination(output_path: &Path) -> AppResult<PathBuf> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AppError::Validation("Export path has no parent directory".to_string()))?;
    let file_name = output_path
        .file_name()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| AppError::Validation("Export path has no filename".to_string()))?;

    if !parent.exists() {
        return Err(AppError::Validation(format!(
            "Export directory does not exist: {}",
            parent.display()
        )));
    }
    if !parent.is_dir() {
        return Err(AppError::Validation(format!(
            "Export parent path is not a directory: {}",
            parent.display()
        )));
    }

    if let Ok(existing) = std::fs::canonicalize(output_path) {
        return Ok(existing);
    }
    let canonical_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    Ok(canonical_parent.join(file_name))
}

/// Distinguishes permanent spawn/IO/finalization/cancellation errors (abort
/// immediately without re-encoding) from retryable stream-copy muxing failures.
enum StreamCopyError {
    Permanent(AppError),
    Retryable(AppError),
}

/// FFmpeg highlight reel exporter.
pub struct Exporter;

impl Exporter {
    /// Probe duration, dimensions, FPS, codecs, and audio presence via `ffprobe`.
    pub async fn probe_media(path: &Path) -> AppResult<MediaProbeInfo> {
        let meta = tokio::fs::metadata(path).await.map_err(|e| {
            AppError::Export(format!("Cannot access media '{}': {}", path.display(), e))
        })?;
        if !meta.is_file() {
            return Err(AppError::Export(format!(
                "Media path is not a regular file: {}",
                path.display()
            )));
        }

        let path_str = path.to_str().ok_or_else(|| {
            AppError::Export("Media path contains non-UTF8 characters".to_string())
        })?;

        let mut cmd = Command::new(crate::util::resolve_binary("ffprobe"));
        cmd.args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-show_data",
            "-show_packets",
            "-show_entries",
            "format:stream:packet=codec_type,stream_index,pts_time,dts_time,flags",
            "-read_intervals",
            "%+#8",
            "-i",
            path_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW

        let output = cmd.output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ffmpeg_not_found_error("probing clip metadata")
            } else {
                AppError::Export(format!("Failed to run ffprobe: {}", e))
            }
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::Export(format!(
                "ffprobe failed for '{}': {}",
                path.display(),
                stderr.trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_media_probe_json(&stdout)
    }

    /// Reject export paths that collide with any input clip or the active source video (`GE7`).
    pub fn validate_output_path(
        output_path: &Path,
        clips: &[ResolvedTimelineClip],
        active_source_video: Option<&Path>,
    ) -> AppResult<PathBuf> {
        let canonical_dest = canonicalize_destination(output_path)?;

        for clip in clips {
            let canonical_in = std::fs::canonicalize(&clip.source_path)
                .unwrap_or_else(|_| clip.source_path.clone());
            if canonical_in == canonical_dest {
                return Err(AppError::Validation(
                    "Export destination cannot overwrite an input clip".to_string(),
                ));
            }
        }

        if let Some(src) = active_source_video {
            let canonical_src = std::fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
            if canonical_src == canonical_dest {
                return Err(AppError::Validation(
                    "Export destination cannot overwrite the active source video".to_string(),
                ));
            }
        }

        Ok(canonical_dest)
    }

    /// Export a highlight reel to `output_path`, emitting real-time `ExportStatus` events.
    pub(crate) async fn export(
        clips: &[ResolvedTimelineClip],
        preset_id: ExportPresetId,
        framing_mode: FramingMode,
        transition_secs: f64,
        output_path: &Path,
        active_source_video: Option<&Path>,
        control: &mut ExportControl,
    ) -> AppResult<ExportResult> {
        control.check_cancelled()?;
        Self::validate_output_path(output_path, clips, active_source_video)?;

        // Validate all clips exist before starting FFmpeg.
        for clip in clips {
            let meta = tokio::fs::metadata(&clip.source_path).await.map_err(|e| {
                AppError::Export(format!(
                    "Missing or unreadable clip '{}': {}",
                    clip.source_path.display(),
                    e
                ))
            })?;
            if !meta.is_file() {
                return Err(AppError::Export(format!(
                    "Clip path is not a regular file: {}",
                    clip.source_path.display()
                )));
            }
        }

        let plan = build_filter_complex(clips, preset_id, framing_mode, transition_secs)?;

        let _ = control
            .progress
            .send(ExportStatus::Started {
                total_duration: plan.total_duration,
            })
            .await;

        // Automatic lossless stream-copy fast-path for DesktopOriginal when eligible
        // and no active crossfade transitions remain in the quantized plan.
        let has_active_transitions = plan.effective_transitions.iter().any(|&t| t > 0.0);
        if !has_active_transitions && can_use_stream_copy_fast_path(preset_id, 0.0, clips) {
            match Self::run_stream_copy_concat(clips, output_path, plan.total_duration, control)
                .await
            {
                Ok(file_size_bytes) => {
                    let result = ExportResult {
                        output_path: output_path.to_string_lossy().to_string(),
                        duration: plan.total_duration,
                        file_size_bytes,
                        preset_id,
                        used_stream_copy: true,
                    };
                    let _ = control.progress.send(ExportStatus::Progress(100.0)).await;
                    let _ = control
                        .progress
                        .send(ExportStatus::Completed(result.clone()))
                        .await;
                    return Ok(result);
                }
                Err(StreamCopyError::Permanent(AppError::ExportCancelled)) => {
                    return Err(AppError::ExportCancelled);
                }
                Err(StreamCopyError::Permanent(err)) => {
                    let _ = control
                        .progress
                        .send(ExportStatus::Failed(err.to_string()))
                        .await;
                    return Err(err);
                }
                Err(StreamCopyError::Retryable(e)) => {
                    control.check_cancelled()?;
                    eprintln!(
                        "[editor] Stream-copy concat failed ({}), falling back to normalized encode",
                        e
                    );
                }
            }
        }

        match Self::run_normalized_export(clips, preset_id, &plan, output_path, control).await {
            Ok(file_size_bytes) => {
                let result = ExportResult {
                    output_path: output_path.to_string_lossy().to_string(),
                    duration: plan.total_duration,
                    file_size_bytes,
                    preset_id,
                    used_stream_copy: false,
                };
                let _ = control.progress.send(ExportStatus::Progress(100.0)).await;
                let _ = control
                    .progress
                    .send(ExportStatus::Completed(result.clone()))
                    .await;
                Ok(result)
            }
            Err(e) => {
                control.check_cancelled()?;
                let _ = control
                    .progress
                    .send(ExportStatus::Failed(e.to_string()))
                    .await;
                Err(e)
            }
        }
    }

    async fn run_stream_copy_concat(
        clips: &[ResolvedTimelineClip],
        output_path: &Path,
        total_duration: f64,
        control: &mut ExportControl,
    ) -> Result<u64, StreamCopyError> {
        let list_path = unique_sibling_temp_path(output_path, "concat.txt")
            .map_err(StreamCopyError::Permanent)?;
        let mut list_content = String::new();
        for clip in clips {
            let escaped = escape_concat_path(&clip.source_path).map_err(|e| match &e {
                AppError::Export(msg) if msg.contains("concat list") => {
                    StreamCopyError::Retryable(e)
                }
                _ => StreamCopyError::Permanent(e),
            })?;
            list_content.push_str(&format!("file '{}'\n", escaped));
        }
        let list_guard =
            TempFileGuard::write(list_path, &list_content).map_err(StreamCopyError::Permanent)?;
        let list_str = list_guard.path().to_str().ok_or_else(|| {
            StreamCopyError::Permanent(AppError::Export("Invalid concat list path".to_string()))
        })?;

        let temp_out = unique_sibling_temp_path(output_path, "exporting.tmp")
            .map_err(StreamCopyError::Permanent)?;
        let temp_out_str = temp_out
            .to_str()
            .ok_or_else(|| {
                StreamCopyError::Permanent(AppError::Export(
                    "Invalid temporary export path".to_string(),
                ))
            })?
            .to_string();
        let mut out_guard = TempFileGuard::reserve(temp_out).map_err(StreamCopyError::Permanent)?;

        let args = vec![
            "-hide_banner".to_string(),
            "-nostdin".to_string(),
            "-f".to_string(),
            "concat".to_string(),
            "-safe".to_string(),
            "0".to_string(),
            "-i".to_string(),
            list_str.to_string(),
            "-map".to_string(),
            "0:V:0".to_string(),
            "-map".to_string(),
            "0:a:0?".to_string(),
            "-sn".to_string(),
            "-dn".to_string(),
            "-c".to_string(),
            "copy".to_string(),
            "-movflags".to_string(),
            "+faststart".to_string(),
            "-f".to_string(),
            "mp4".to_string(),
            "-progress".to_string(),
            "pipe:1".to_string(),
            "-nostats".to_string(),
            "-y".to_string(),
            temp_out_str,
        ];

        Self::run_ffmpeg_with_progress(&args, total_duration, control, "stream-copy export")
            .await
            .map_err(|e| match &e {
                AppError::ExportCancelled | AppError::Ffmpeg(_) => StreamCopyError::Permanent(e),
                AppError::Export(msg) if msg.starts_with("Failed to spawn ffmpeg:") => {
                    StreamCopyError::Permanent(e)
                }
                _ => StreamCopyError::Retryable(e),
            })?;

        control
            .check_cancelled()
            .map_err(StreamCopyError::Permanent)?;
        let size = Self::verify_non_empty_temp_output(out_guard.path())
            .map_err(StreamCopyError::Retryable)?;
        Self::commit_temp_output(&mut out_guard, output_path)
            .map_err(StreamCopyError::Permanent)?;
        Ok(size)
    }

    async fn run_normalized_export(
        clips: &[ResolvedTimelineClip],
        preset_id: ExportPresetId,
        plan: &FilterGraphPlan,
        output_path: &Path,
        control: &mut ExportControl,
    ) -> AppResult<u64> {
        let preset = preset_info(preset_id);

        // Always write filter_complex to a script file (`GE6` — avoids Windows 32KB argv limit).
        let script_path = unique_sibling_temp_path(output_path, "filter.txt")?;
        let script_guard = TempFileGuard::write(script_path, &plan.script)?;
        let script_str = script_guard
            .path()
            .to_str()
            .ok_or_else(|| AppError::Export("Invalid filter script path".to_string()))?;

        let temp_out = unique_sibling_temp_path(output_path, "exporting.tmp")?;
        let temp_out_str = temp_out
            .to_str()
            .ok_or_else(|| AppError::Export("Invalid temporary export path".to_string()))?
            .to_string();
        let mut out_guard = TempFileGuard::reserve(temp_out)?;

        let build_args = |script_flag: &str| -> AppResult<Vec<String>> {
            let mut args: Vec<String> = vec![
                "-hide_banner".to_string(),
                "-nostdin".to_string(),
                "-abort_on".to_string(),
                "empty_output_stream".to_string(),
            ];
            for clip in clips {
                let input_str = clip.source_path.to_str().ok_or_else(|| {
                    AppError::Export("Clip path contains non-UTF8 characters".to_string())
                })?;
                args.push("-i".to_string());
                args.push(input_str.to_string());
            }

            args.push(script_flag.to_string());
            args.push(script_str.to_string());
            args.push("-map".to_string());
            args.push(plan.video_out_label.clone());

            if let Some(ref audio_label) = plan.audio_out_label {
                args.push("-map".to_string());
                args.push(audio_label.clone());
            }

            let macroblocks_per_frame = f64::from(plan.target_width.div_ceil(16))
                * f64::from(plan.target_height.div_ceil(16));
            args.extend([
                "-c:v".to_string(),
                "libx264".to_string(),
                "-profile:v".to_string(),
                "high".to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
                "-preset".to_string(),
                "medium".to_string(),
                "-crf".to_string(),
                preset.crf.to_string(),
            ]);
            if macroblocks_per_frame <= 8_192.0
                && macroblocks_per_frame * plan.target_fps <= 245_760.0
            {
                args.extend(["-level:v".to_string(), "4.1".to_string()]);
            }

            if let Some(maxrate) = preset.maxrate_kbps {
                args.push("-maxrate".to_string());
                args.push(format!("{}k", maxrate));
                args.push("-bufsize".to_string());
                args.push(format!("{}k", maxrate.saturating_mul(2)));
            }

            if plan.audio_out_label.is_some() {
                args.extend([
                    "-c:a".to_string(),
                    "aac".to_string(),
                    "-b:a".to_string(),
                    "192k".to_string(),
                    "-ar".to_string(),
                    "48000".to_string(),
                    "-ac".to_string(),
                    "2".to_string(),
                ]);
            } else {
                args.push("-an".to_string());
            }

            args.extend([
                "-movflags".to_string(),
                "+faststart".to_string(),
                "-f".to_string(),
                "mp4".to_string(),
                "-progress".to_string(),
                "pipe:1".to_string(),
                "-nostats".to_string(),
                "-y".to_string(),
                temp_out_str.clone(),
            ]);
            Ok(args)
        };

        // FFmpeg 7+ (including bundled 9.1) uses `-/filter_complex <file>`;
        // fall back to legacy `-filter_complex_script <file>` on FFmpeg 6.x.
        let primary_args = build_args("-/filter_complex")?;
        match Self::run_ffmpeg_with_progress(
            &primary_args,
            plan.total_duration,
            control,
            "exporting video",
        )
        .await
        {
            Ok(()) => {}
            Err(AppError::Export(msg))
                if msg.contains("Unrecognized option '/filter_complex'")
                    || msg.contains("Unrecognized option '-/filter_complex'") =>
            {
                let legacy_args = build_args("-filter_complex_script")?;
                Self::run_ffmpeg_with_progress(
                    &legacy_args,
                    plan.total_duration,
                    control,
                    "exporting video",
                )
                .await?;
            }
            Err(e) => return Err(e),
        }

        control.check_cancelled()?;
        let size = Self::finalize_temp_output(&mut out_guard, output_path)?;
        Ok(size)
    }

    async fn run_ffmpeg_with_progress(
        args: &[String],
        total_duration: f64,
        control: &mut ExportControl,
        operation: &str,
    ) -> AppResult<()> {
        control.check_cancelled()?;
        let mut cmd = Command::new(crate::util::resolve_binary("ffmpeg"));
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ffmpeg_not_found_error(operation)
            } else {
                AppError::Export(format!("Failed to spawn ffmpeg: {}", e))
            }
        })?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Export("Failed to capture ffmpeg stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppError::Export("Failed to capture ffmpeg stderr".to_string()))?;

        let (progress_res, stderr_bytes, status) = tokio::select! {
            result = async {
                let (progress, stderr) = tokio::join!(
                    Self::read_progress_stream(stdout, total_duration, &control.progress),
                    Self::drain_bounded(stderr, MAX_STDERR_CAPTURE_BYTES),
                );
                (progress, stderr, child.wait().await)
            } => result,
            _ = async {
                if control.cancel.wait_for(|cancel| *cancel).await.is_err() {
                    std::future::pending::<()>().await;
                }
            } => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(AppError::ExportCancelled);
            }
        };
        let status =
            status.map_err(|e| AppError::Export(format!("Failed to wait for ffmpeg: {}", e)))?;

        if !status.success() {
            let stderr_text = String::from_utf8_lossy(&stderr_bytes);
            let detail = stderr_text.trim();
            return Err(AppError::Export(if detail.is_empty() {
                format!("ffmpeg {} failed", operation)
            } else {
                format!("ffmpeg {} failed: {}", operation, detail)
            }));
        }

        progress_res?;
        Ok(())
    }

    async fn read_progress_stream<R: tokio::io::AsyncRead + Unpin>(
        reader: R,
        total_duration: f64,
        progress_tx: &mpsc::Sender<ExportStatus>,
    ) -> AppResult<()> {
        let mut lines = BufReader::new(reader).lines();
        let mut last_percent: f64 = -1.0;

        while let Some(line) = lines
            .next_line()
            .await
            .map_err(|e| AppError::Export(format!("Failed to read ffmpeg progress: {}", e)))?
        {
            let trimmed = line.trim();
            let current_secs = if let Some(val) = trimmed.strip_prefix("out_time_us=") {
                val.parse::<f64>().ok().map(|us| us / 1_000_000.0)
            } else if let Some(val) = trimmed.strip_prefix("out_time_ms=") {
                // FFmpeg reports `out_time_ms` in microseconds despite the name.
                val.parse::<f64>().ok().map(|us| us / 1_000_000.0)
            } else {
                None
            };

            if let Some(secs) = current_secs {
                if total_duration > 0.0 && secs.is_finite() && secs >= 0.0 {
                    let pct = ((secs / total_duration) * 100.0).clamp(0.0, 99.5);
                    if (pct - last_percent).abs() >= 0.5 || last_percent < 0.0 {
                        last_percent = pct;
                        let _ = progress_tx.send(ExportStatus::Progress(pct)).await;
                    }
                }
            }
        }

        Ok(())
    }

    async fn drain_bounded<R: tokio::io::AsyncRead + Unpin>(
        mut reader: R,
        max_bytes: usize,
    ) -> Vec<u8> {
        let mut buf = VecDeque::new();
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if max_bytes == 0 {
                        continue;
                    }
                    if n >= max_bytes {
                        buf.clear();
                        buf.extend(&chunk[n - max_bytes..n]);
                    } else {
                        let overflow = buf.len().saturating_add(n).saturating_sub(max_bytes);
                        if overflow > 0 {
                            buf.drain(..overflow);
                        }
                        buf.extend(&chunk[..n]);
                    }
                }
            }
        }
        buf.into_iter().collect()
    }

    fn verify_non_empty_temp_output(temp_path: &Path) -> AppResult<u64> {
        let meta = std::fs::metadata(temp_path).map_err(|e| {
            AppError::Export(format!(
                "Export finished without producing output file: {}",
                e
            ))
        })?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(AppError::Export(
                "FFmpeg produced an empty output file".to_string(),
            ));
        }
        Ok(meta.len())
    }

    fn commit_temp_output(out_guard: &mut TempFileGuard, output_path: &Path) -> AppResult<()> {
        std::fs::rename(out_guard.path(), output_path).map_err(|err| {
            AppError::Export(format!(
                "Failed to finalize export file {}: {}",
                output_path.display(),
                err
            ))
        })?;
        out_guard.disarm();
        Ok(())
    }

    fn finalize_temp_output(out_guard: &mut TempFileGuard, output_path: &Path) -> AppResult<u64> {
        let size = Self::verify_non_empty_temp_output(out_guard.path())?;
        Self::commit_temp_output(out_guard, output_path)?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_clip(
        duration: f64,
        width: u32,
        height: u32,
        fps: f64,
        has_audio: bool,
    ) -> ResolvedTimelineClip {
        ResolvedTimelineClip {
            source_path: PathBuf::from("/tmp/clip.mp4"),
            trim_start: 0.0,
            trim_end: duration,
            probe: MediaProbeInfo {
                duration,
                width,
                height,
                fps,
                has_audio,
                video_codec: Some("h264".to_string()),
                audio_codec: if has_audio {
                    Some("aac".to_string())
                } else {
                    None
                },
                pix_fmt: Some("yuv420p".to_string()),
                sample_aspect_ratio: None,
                stream_copy_signature: Some(vec![serde_json::json!("1/90000")]),
            },
        }
    }

    #[test]
    fn test_export_presets_complete_and_even() {
        let presets = export_presets();
        assert_eq!(presets.len(), 6);
        for p in &presets {
            assert!(!p.label.is_empty());
            assert!(!p.filename_suffix.is_empty());
            if let (Some(w), Some(h)) = (p.width, p.height) {
                assert_eq!(w % 2, 0);
                assert_eq!(h % 2, 0);
            }
        }
        assert_eq!(
            resolve_target_dimensions(ExportPresetId::DesktopOriginal, 1919, 1079).unwrap(),
            (1920, 1080)
        );
        assert_eq!(
            resolve_target_dimensions(ExportPresetId::Vertical9x16, 1920, 1080).unwrap(),
            (1080, 1920)
        );
        assert_eq!(
            resolve_target_dimensions(ExportPresetId::InstagramSquare, 1920, 1080).unwrap(),
            (1080, 1080)
        );
        assert_eq!(
            resolve_target_dimensions(ExportPresetId::InstagramPortrait, 1920, 1080).unwrap(),
            (1080, 1350)
        );
        assert_eq!(
            resolve_target_dimensions(ExportPresetId::TwitterX, 1280, 720).unwrap(),
            (1920, 1080)
        );
        assert!(resolve_target_dimensions(ExportPresetId::DesktopOriginal, 0, 1080).is_err());
    }

    #[test]
    fn test_validate_trim_bounds_clamping_and_errors() {
        assert_eq!(validate_trim_bounds(1.0, 5.0, 10.0).unwrap(), (1.0, 5.0));
        // Small float overshoot within 0.05s tolerance clamps cleanly to duration
        assert_eq!(validate_trim_bounds(0.0, 10.03, 10.0).unwrap(), (0.0, 10.0));

        assert!(validate_trim_bounds(-0.1, 5.0, 10.0).is_err());
        assert!(validate_trim_bounds(5.0, 5.0, 10.0).is_err());
        assert!(validate_trim_bounds(5.0, 5.05, 10.0).is_err());
        assert!(validate_trim_bounds(0.0, 11.0, 10.0).is_err());
        assert!(validate_trim_bounds(f64::NAN, 5.0, 10.0).is_err());
        assert!(validate_trim_bounds(0.0, 5.0, 0.0).is_err());
    }

    #[test]
    fn test_compute_effective_transitions_ge2_clamping() {
        // Single clip -> no transitions
        assert!(compute_effective_transitions(&[5.0], 0.5).is_empty());

        // Normal clips -> full 0.5s crossfade
        assert_eq!(compute_effective_transitions(&[4.0, 4.0], 0.5), vec![0.5]);

        // Short middle clip (0.6s) clamps both adjacent fades to 0.6 * 0.4 = 0.24s
        let clamped = compute_effective_transitions(&[4.0, 0.6, 4.0], 0.5);
        assert_eq!(clamped.len(), 2);
        assert!((clamped[0] - 0.24).abs() < 1e-6);
        assert!((clamped[1] - 0.24).abs() < 1e-6);

        // Very short clip (0.2s -> max fade 0.08s < 0.1s) falls back to hard cut (0.0)
        assert_eq!(
            compute_effective_transitions(&[4.0, 0.2, 4.0], 0.5),
            vec![0.0, 0.0]
        );
    }

    #[test]
    fn test_stream_copy_fast_path_eligibility() {
        let c1 = sample_clip(5.0, 1920, 1080, 30.0, true);
        let c2 = sample_clip(6.0, 1920, 1080, 30.0, true);

        assert!(can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.0,
            &[c1.clone(), c2.clone()]
        ));

        // Disallowed on non-desktop preset or with transition
        assert!(!can_use_stream_copy_fast_path(
            ExportPresetId::YouTube1080p,
            0.0,
            &[c1.clone(), c2.clone()]
        ));
        assert!(!can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.5,
            &[c1.clone(), c2.clone()]
        ));

        // Disallowed when trimmed
        let mut trimmed = c2.clone();
        trimmed.trim_start = 1.0;
        assert!(!can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.0,
            &[c1.clone(), trimmed]
        ));

        // Disallowed when resolution or audio presence differs
        let silent = sample_clip(6.0, 1920, 1080, 30.0, false);
        assert!(!can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.0,
            &[c1.clone(), silent]
        ));
        let hd720 = sample_clip(6.0, 1280, 720, 30.0, true);
        assert!(!can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.0,
            &[c1, hd720]
        ));
    }

    #[test]
    fn test_platform_duration_warnings_ge8() {
        assert!(platform_duration_warnings(ExportPresetId::DesktopOriginal, 600.0).is_empty());
        assert!(platform_duration_warnings(ExportPresetId::YouTube1080p, 600.0).is_empty());

        assert!(platform_duration_warnings(ExportPresetId::Vertical9x16, 45.0).is_empty());
        assert_eq!(
            platform_duration_warnings(ExportPresetId::Vertical9x16, 75.0).len(),
            1
        );
        assert!(platform_duration_warnings(ExportPresetId::Vertical9x16, 120.0)[0].contains("90s"));
        assert!(platform_duration_warnings(ExportPresetId::Vertical9x16, 200.0)[0].contains("3m"));

        assert!(platform_duration_warnings(ExportPresetId::InstagramSquare, 55.0).is_empty());
        assert!(
            platform_duration_warnings(ExportPresetId::InstagramSquare, 70.0)[0].contains("60s")
        );
        assert!(
            platform_duration_warnings(ExportPresetId::InstagramPortrait, 70.0)[0].contains("60s")
        );

        assert!(platform_duration_warnings(ExportPresetId::TwitterX, 130.0).is_empty());
        assert!(platform_duration_warnings(ExportPresetId::TwitterX, 160.0)[0].contains("140s"));
    }

    #[test]
    fn test_build_filter_complex_framing_and_mixed_audio_ge1() {
        let with_audio = sample_clip(4.0, 1920, 1080, 60.0, true);
        let silent = sample_clip(3.0, 1280, 720, 30.0, false);

        let plan = build_filter_complex(
            &[with_audio.clone(), silent.clone()],
            ExportPresetId::Vertical9x16,
            FramingMode::BlurFill,
            0.5,
        )
        .unwrap();

        assert_eq!(plan.target_width, 1080);
        assert_eq!(plan.target_height, 1920);
        assert_eq!(plan.target_fps, 60.0);
        assert!((plan.total_duration - 6.5).abs() < 1e-6);
        assert_eq!(plan.video_out_label, "[vout]");
        assert_eq!(plan.audio_out_label.as_deref(), Some("[aout]"));
        assert!(plan.script.contains("gblur=sigma=24.0"));
        assert!(plan.script.contains("anullsrc=r=48000:cl=stereo"));
        assert!(plan
            .script
            .contains("xfade=transition=fade:duration=0.500:offset=3.500"));
        assert!(plan.script.contains("acrossfade=d=0.500"));

        // CenterCrop + video-only (no audio in any clip) + hard cuts
        let s1 = sample_clip(3.0, 1920, 1080, 30.0, false);
        let s2 = sample_clip(2.0, 1920, 1080, 30.0, false);
        let crop_plan = build_filter_complex(
            &[s1, s2],
            ExportPresetId::InstagramSquare,
            FramingMode::CenterCrop,
            0.0,
        )
        .unwrap();
        assert_eq!(crop_plan.audio_out_label, None);
        assert!(!crop_plan.script.contains("anullsrc"));
        assert!(crop_plan.script.contains("crop=1080:1080"));
        assert!(crop_plan.script.contains("concat=n=2:v=1:a=0[vout]"));

        // Letterbox + mixed clamped-cut and crossfade boundaries
        let a = sample_clip(3.0, 1920, 1080, 30.0, false);
        let tiny = sample_clip(0.2, 1920, 1080, 30.0, false);
        let b = sample_clip(3.0, 1920, 1080, 30.0, false);
        let c = sample_clip(3.0, 1920, 1080, 30.0, false);
        let mixed = build_filter_complex(
            &[a, tiny, b, c],
            ExportPresetId::TwitterX,
            FramingMode::Letterbox,
            0.5,
        )
        .unwrap();
        assert_eq!(mixed.effective_transitions, vec![0.0, 0.0, 0.5]);
        assert!(mixed.script.contains("pad=1920:1080"));
        assert!(mixed.script.contains("concat=n=2:v=1:a=0[vx1]"));
        assert!(mixed
            .script
            .contains("xfade=transition=fade:duration=0.500"));
    }

    #[test]
    fn test_parse_ffprobe_rate_and_json_with_rotation_and_attached_pic() {
        assert!((parse_ffprobe_rate("30000/1001").unwrap() - 29.97002997).abs() < 1e-4);
        assert_eq!(parse_ffprobe_rate("60/1"), Some(60.0));
        assert_eq!(parse_ffprobe_rate("0/0"), None);
        assert_eq!(parse_ffprobe_rate(""), None);

        let json = r#"{
            "format": { "duration": "12.5" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 500,
                    "height": 500,
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "pix_fmt": "yuv420p",
                    "width": 1920,
                    "height": 1080,
                    "avg_frame_rate": "60/1",
                    "side_data_list": [{ "rotation": -90 }]
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac"
                }
            ]
        }"#;

        let probe = parse_media_probe_json(json).unwrap();
        // Swapped due to -90 degree rotation, and skipped mjpeg attached_pic
        assert_eq!(probe.width, 1080);
        assert_eq!(probe.height, 1920);
        assert_eq!(probe.fps, 60.0);
        assert!(probe.has_audio);
        assert_eq!(probe.video_codec.as_deref(), Some("h264"));
        assert_eq!(probe.audio_codec.as_deref(), Some("aac"));
    }

    #[test]
    fn test_validate_output_path_rejects_input_and_source_collisions_ge7() {
        let dir = tempfile::TempDir::new().unwrap();
        let clip_file = dir.path().join("clip1.mp4");
        let source_file = dir.path().join("game.mp4");
        let export_file = dir.path().join("reel.mp4");
        std::fs::write(&clip_file, b"clip").unwrap();
        std::fs::write(&source_file, b"game").unwrap();

        let mut clip = sample_clip(5.0, 1920, 1080, 30.0, true);
        clip.source_path = clip_file.clone();

        assert!(
            Exporter::validate_output_path(&clip_file, &[clip.clone()], Some(&source_file))
                .is_err()
        );
        assert!(
            Exporter::validate_output_path(&source_file, &[clip.clone()], Some(&source_file))
                .is_err()
        );
        assert!(Exporter::validate_output_path(&export_file, &[clip], Some(&source_file)).is_ok());
    }

    #[test]
    fn test_temp_file_guard_cleans_up_on_drop_unless_disarmed() {
        let dir = tempfile::TempDir::new().unwrap();
        let p1 = dir.path().join("a.tmp");
        let p2 = dir.path().join("b.tmp");
        std::fs::write(&p1, b"tmp1").unwrap();
        std::fs::write(&p2, b"tmp2").unwrap();

        {
            let _g1 = TempFileGuard::new(p1.clone());
            let mut g2 = TempFileGuard::new(p2.clone());
            g2.disarm();
        }

        assert!(!p1.exists());
        assert!(p2.exists());
    }

    #[test]
    fn test_build_filter_complex_quantizes_frame_grid_offsets_and_audio() {
        // Repro for #32 #1: 7x 0.216s (rounds to 6 frames = 0.200s at 30fps) + 1.0s + 1.0s
        let mut clips: Vec<ResolvedTimelineClip> = (0..7)
            .map(|_| sample_clip(0.216, 1920, 1080, 30.0, true))
            .collect();
        clips.push(sample_clip(1.0, 1920, 1080, 30.0, true));
        clips.push(sample_clip(1.0, 1920, 1080, 30.0, true));

        let plan = build_filter_complex(
            &clips,
            ExportPresetId::DesktopOriginal,
            FramingMode::Letterbox,
            0.1,
        )
        .unwrap();

        // Video before final xfade is 7 * 0.200 + 1.000 = 2.400s -> offset must be 2.300s < 2.400s
        assert!(
            plan.script
                .contains("xfade=transition=fade:duration=0.100:offset=2.300"),
            "script={}",
            plan.script
        );
        assert!(plan.script.contains("apad=whole_dur=0.200000"));
        assert!((plan.total_duration - 3.3).abs() < 1e-6);

        // Non-frame-aligned trim_start aligns both video start_frame and audio atrim start
        let mut trimmed = sample_clip(2.0, 1920, 1080, 30.0, true);
        trimmed.trim_start = 0.517; // floor(0.517 * 30) = 15 -> 0.500s
        trimmed.trim_end = 1.517;
        let single_plan = build_filter_complex(
            &[trimmed],
            ExportPresetId::DesktopOriginal,
            FramingMode::Letterbox,
            0.0,
        )
        .unwrap();
        assert!(single_plan
            .script
            .contains("trim=start_frame=15:end_frame=45"));
        assert!(single_plan
            .script
            .contains("atrim=start=0.500000:end=1.500000,asetpts=PTS-0.500000/TB"));
        assert!((single_plan.total_duration - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_parse_media_probe_json_mkv_tags_duration_priority() {
        let json = r#"{
            "format": { "duration": "3.021000" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "pix_fmt": "yuv420p",
                    "width": 1920,
                    "height": 1080,
                    "avg_frame_rate": "30/1",
                    "tags": { "DURATION": "00:00:01.000000000" }
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "tags": { "DURATION": "00:00:03.000000000" }
                }
            ]
        }"#;
        let probe = parse_media_probe_json(json).unwrap();
        assert!((probe.duration - 1.0).abs() < 1e-6);
        // Video (1.0s) vs audio (3.0s) duration skew must disable stream copy
        assert!(probe.stream_copy_signature.is_none());

        // Localized DURATION-eng tag is parsed before format.duration fallback
        let localized = r#"{
            "format": { "duration": "120.0" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "vp9",
                    "width": 1280,
                    "height": 720,
                    "avg_frame_rate": "30/1",
                    "tags": { "DURATION-eng": "00:01:02.500000000" }
                }
            ]
        }"#;
        let probe_loc = parse_media_probe_json(localized).unwrap();
        assert!((probe_loc.duration - 62.5).abs() < 1e-6);
    }

    #[test]
    fn test_parse_media_probe_json_rejects_display_matrix_edit_list_and_av_skew() {
        let base_stream = |extra_v: &str, audio_dur: &str, packets: &str| {
            format!(
                r#"{{
                "format": {{ "duration": "3.000000" }},
                "streams": [
                    {{
                        "codec_type": "video",
                        "codec_name": "h264",
                        "pix_fmt": "yuv420p",
                        "width": 1920,
                        "height": 1080,
                        "avg_frame_rate": "30/1",
                        "time_base": "1/15360",
                        "duration": "3.000000",
                        "start_time": "0.000000",
                        "nb_frames": "90",
                        "has_b_frames": 2,
                        "extradata": "00000000: 01 64 00 28",
                        {extra_v}
                        "sample_aspect_ratio": "1:1"
                    }},
                    {{
                        "codec_type": "audio",
                        "codec_name": "aac",
                        "time_base": "1/44100",
                        "duration": "{audio_dur}",
                        "start_time": "0.000000",
                        "sample_rate": "44100",
                        "channels": 2,
                        "channel_layout": "stereo"
                    }}
                ],
                "packets": [{packets}]
            }}"#
            )
        };

        // Clean B-frame H.264 + single AAC Skip Samples priming packet -> eligible
        let clean_packets = r#"
            { "codec_type": "video", "pts_time": "0.000000", "dts_time": "-0.066667", "flags": "K__" },
            { "codec_type": "audio", "pts_time": "-0.023220", "dts_time": "-0.023220", "flags": "KD_", "side_data_list": [{ "side_data_type": "Skip Samples" }] },
            { "codec_type": "audio", "pts_time": "0.000000", "dts_time": "0.000000", "flags": "K__" }
        "#;
        let clean = parse_media_probe_json(&base_stream("", "3.000000", clean_packets)).unwrap();
        assert!(clean.stream_copy_signature.is_some());

        // Display Matrix with rotation: 0 (e.g. -display_vflip) -> rejected
        let vflip_extra =
            r#""side_data_list": [{ "side_data_type": "Display Matrix", "rotation": 0 }],"#;
        let vflip =
            parse_media_probe_json(&base_stream(vflip_extra, "3.000000", clean_packets)).unwrap();
        assert!(vflip.stream_copy_signature.is_none());

        // Edit-list discarded video pre-roll packet -> rejected
        let elst_packets = r#"
            { "codec_type": "video", "pts_time": "-2.000000", "dts_time": "-2.066667", "flags": "KD_" }
        "#;
        let elst = parse_media_probe_json(&base_stream("", "3.000000", elst_packets)).unwrap();
        assert!(elst.stream_copy_signature.is_none());

        // Video/audio duration skew > 0.1s -> rejected
        let skewed = parse_media_probe_json(&base_stream("", "1.000000", clean_packets)).unwrap();
        assert!(skewed.stream_copy_signature.is_none());
    }

    #[test]
    fn test_anamorphic_sar_desktop_original_dimensions() {
        // 720x480 with SAR 32:27 (16:9 NTSC widescreen) -> 854x480 square pixels
        let json_wide = r#"{
            "format": { "duration": "2.0" },
            "streams": [{
                "codec_type": "video",
                "codec_name": "h264",
                "pix_fmt": "yuv420p",
                "width": 720,
                "height": 480,
                "sample_aspect_ratio": "32:27",
                "avg_frame_rate": "30/1"
            }]
        }"#;
        let probe_wide = parse_media_probe_json(json_wide).unwrap();
        assert_eq!(probe_wide.sample_aspect_ratio, Some((32, 27)));
        let clip_wide = ResolvedTimelineClip {
            source_path: PathBuf::from("/tmp/wide.mp4"),
            trim_start: 0.0,
            trim_end: 2.0,
            probe: probe_wide,
        };
        let plan_wide = build_filter_complex(
            &[clip_wide],
            ExportPresetId::DesktopOriginal,
            FramingMode::Letterbox,
            0.0,
        )
        .unwrap();
        assert_eq!(
            (plan_wide.target_width, plan_wide.target_height),
            (854, 480)
        );

        // SAR < 1 (720x480 SAR 8:9 -> 4:3) scales height up to 720x540 (even, lossless horizontally)
        assert_eq!(
            resolve_target_dimensions_with_sar(
                ExportPresetId::DesktopOriginal,
                720,
                480,
                Some((8, 9))
            )
            .unwrap(),
            (720, 540)
        );
    }

    #[tokio::test]
    async fn test_drain_bounded_keeps_rolling_tail() {
        let mut payload = vec![b'A'; 10_000];
        payload.extend_from_slice(b"FATAL_FFMPEG_TAIL_ERROR");
        let captured = Exporter::drain_bounded(&payload[..], 64).await;
        assert_eq!(captured.len(), 64);
        assert!(captured.ends_with(b"FATAL_FFMPEG_TAIL_ERROR"));
    }

    #[test]
    fn test_escape_concat_path_absolutizes_relative_paths() {
        let escaped = escape_concat_path(Path::new("clips/my'clip.mp4")).unwrap();
        let expected_prefix = std::env::current_dir()
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\'', "'\\''");
        assert!(escaped.starts_with(&expected_prefix));
        assert!(
            escaped.ends_with("clips/my'\\''clip.mp4")
                || escaped.ends_with("clips\\my'\\''clip.mp4")
        );
    }

    #[test]
    fn test_stream_copy_eligible_when_transitions_inactive() {
        let c1 = sample_clip(5.0, 1920, 1080, 30.0, true);
        let tiny = sample_clip(0.2, 1920, 1080, 30.0, true);

        // Single clip with transition_secs > 0 has no active transitions -> eligible
        assert!(can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.5,
            std::slice::from_ref(&c1)
        ));

        // Clamped hard cut (0.2s * 0.4 = 0.08 < 0.1) has no active transitions -> eligible
        assert!(can_use_stream_copy_fast_path(
            ExportPresetId::DesktopOriginal,
            0.5,
            &[c1, tiny]
        ));
    }
}
