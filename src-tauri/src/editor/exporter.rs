use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::editor::filter_graph::{
    build_filter_complex, build_nle_filter_complex, NleFilterGraphPlan, StagedOverlayInput,
};
use crate::editor::model::{
    can_use_nle_stream_copy_fast_path, can_use_stream_copy_fast_path, preset_info, AudioProbeInfo,
    BoundaryTransition, CustomExportSettings, ExportContainer, ExportControl, ExportPresetId,
    ExportResult, ExportStatus, ExportVideoCodec, FilterGraphPlan, FramingMode, ImageProbeInfo,
    MediaProbeInfo, ResolvedAudioClip, ResolvedExportOverlay, ResolvedNleClip,
    ResolvedTimelineClip, MAX_OVERLAYS, MAX_OVERLAY_PNG_BYTES,
};
use crate::error::{ffmpeg_not_found_error, AppError, AppResult};

/// Maximum number of stderr bytes retained from FFmpeg for error reporting.
const MAX_STDERR_CAPTURE_BYTES: usize = 64 * 1024;

/// Standard 8-byte PNG magic header (`GE5`).
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Pure-Rust standard base64 decoder with strict PNG magic + size-cap enforcement (`GE5`).
pub fn decode_overlay_png_base64(raw: &str) -> AppResult<Vec<u8>> {
    let trimmed = raw.trim();
    let payload = trimmed
        .strip_prefix("data:image/png;base64,")
        .or_else(|| trimmed.strip_prefix("data:image/png;BASE64,"))
        .unwrap_or(trimmed);

    // Strip ASCII whitespace while checking encoded length upper bound first.
    let mut clean = Vec::with_capacity(payload.len().min((MAX_OVERLAY_PNG_BYTES / 3) * 4 + 8));
    for &b in payload.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        clean.push(b);
        if (clean.len() / 4) * 3 > MAX_OVERLAY_PNG_BYTES + 3 {
            return Err(AppError::Validation(format!(
                "Overlay PNG exceeds maximum allowed size ({} bytes)",
                MAX_OVERLAY_PNG_BYTES
            )));
        }
    }

    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err(AppError::Validation(
            "Invalid base64 encoding for overlay PNG".to_string(),
        ));
    }

    let decode_char = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (chunk_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (chunk_idx + 1) * 4 == clean.len();
        let a = decode_char(chunk[0]).ok_or_else(|| {
            AppError::Validation("Invalid base64 character in overlay PNG".to_string())
        })?;
        let b = decode_char(chunk[1]).ok_or_else(|| {
            AppError::Validation("Invalid base64 character in overlay PNG".to_string())
        })?;

        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if (c_pad || d_pad) && !is_last {
            return Err(AppError::Validation(
                "Unexpected base64 padding in overlay PNG".to_string(),
            ));
        }
        if c_pad && !d_pad {
            return Err(AppError::Validation(
                "Malformed base64 padding in overlay PNG".to_string(),
            ));
        }

        out.push((a << 2) | (b >> 4));
        if !c_pad {
            let c = decode_char(chunk[2]).ok_or_else(|| {
                AppError::Validation("Invalid base64 character in overlay PNG".to_string())
            })?;
            out.push((b << 4) | (c >> 2));
            if !d_pad {
                let d = decode_char(chunk[3]).ok_or_else(|| {
                    AppError::Validation("Invalid base64 character in overlay PNG".to_string())
                })?;
                out.push((c << 6) | d);
            }
        }

        if out.len() > MAX_OVERLAY_PNG_BYTES {
            return Err(AppError::Validation(format!(
                "Overlay PNG exceeds maximum allowed size ({} bytes)",
                MAX_OVERLAY_PNG_BYTES
            )));
        }
    }

    if out.len() < PNG_MAGIC.len() || &out[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err(AppError::Validation(
            "Overlay payload is not a valid PNG image".to_string(),
        ));
    }

    Ok(out)
}

/// RAII guard that removes a temporary export/script/concat/overlay file unless disarmed.
pub(crate) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    #[cfg(test)]
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn write(path: PathBuf, contents: &str) -> AppResult<Self> {
        Self::write_bytes(path, contents.as_bytes())
    }

    pub(crate) fn write_bytes(path: PathBuf, bytes: &[u8]) -> AppResult<Self> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let guard = Self { path: Some(path) };
        let result = file.write_all(bytes);
        drop(file);
        result?;
        Ok(guard)
    }

    pub(crate) fn reserve(path: PathBuf) -> AppResult<Self> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self { path: Some(path) })
    }

    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().expect("TempFileGuard still armed")
    }

    pub(crate) fn disarm(&mut self) {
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
pub(crate) fn unique_sibling_temp_path(base_path: &Path, suffix: &str) -> AppResult<PathBuf> {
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
pub(crate) fn escape_concat_path(path: &Path) -> AppResult<String> {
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
pub(crate) fn parse_ffmpeg_duration_tag(raw: &str) -> Option<f64> {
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
pub(crate) fn parse_stream_duration(stream: &serde_json::Value) -> Option<f64> {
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

/// Maximum number of packets requested from `ffprobe` when checking for edit-list
/// pre-roll / missing-PTS packets across both video and audio streams.
const PROBE_PACKET_LIMIT: usize = 256;

fn has_edit_list_preroll_packets(
    root: &serde_json::Value,
    has_b_frames: i64,
    fps: f64,
    has_audio: bool,
) -> bool {
    let Some(packets) = root.get("packets").and_then(|p| p.as_array()) else {
        return false;
    };

    let max_video_bframe_reorder = if has_b_frames > 0 {
        (has_b_frames as f64) / fps.max(1.0) + 0.01
    } else {
        0.001
    };

    let mut video_packets_seen = 0usize;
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
            video_packets_seen += 1;
            // Reject discarded/pre-roll packets and PTS-less video packets (e.g. AVI B-frame
            // streams where muxing directly into MP4 drops presentation ordering).
            if is_discard
                || pts_time.is_none()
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

    // If the packet probe hit the read cap without observing both streams (e.g., deeply
    // non-interleaved chunks), conservatively disable stream-copy rather than missing
    // edit-list pre-roll packets on the unseen stream.
    packets.len() >= PROBE_PACKET_LIMIT
        && (video_packets_seen == 0 || (has_audio && audio_packets_seen == 0))
}

/// Parse an ffprobe rational or decimal frame-rate string (e.g. `"30000/1001"`, `"60/1"`).
pub(crate) fn parse_ffprobe_rate(rate: &str) -> Option<f64> {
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
pub(crate) fn parse_media_probe_json(json_str: &str) -> AppResult<MediaProbeInfo> {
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

    let valid_fps = |rate: f64| rate.is_finite() && (1.0..=240.0).contains(&rate);
    let fps = v
        .get("avg_frame_rate")
        .and_then(|x| x.as_str())
        .and_then(parse_ffprobe_rate)
        .filter(|&r| valid_fps(r))
        .or_else(|| {
            v.get("r_frame_rate")
                .and_then(|x| x.as_str())
                .and_then(parse_ffprobe_rate)
                .filter(|&r| valid_fps(r))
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
    let has_preroll_packets = has_edit_list_preroll_packets(&root, has_b_frames, fps, has_audio);

    let is_pts_less_container = root
        .get("format")
        .and_then(|f| f.get("format_name"))
        .and_then(|n| n.as_str())
        .is_some_and(|names| {
            names
                .split(',')
                .any(|n| n.trim().eq_ignore_ascii_case("avi"))
        });
    let is_non_avc_bitstream = v
        .get("is_avc")
        .and_then(|x| x.as_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("false") || s == "0");

    let stream_copy_signature = (rotation == 0
        && !has_display_matrix
        && !has_duration_skew
        && !has_start_time_skew
        && !has_nb_frames_skew
        && !has_preroll_packets
        && !is_pts_less_container
        && !is_non_avc_bitstream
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
                    stream["codec_tag_string"],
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

fn parse_audio_probe_json(json_str: &str) -> AppResult<AudioProbeInfo> {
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

    let audio_stream = streams
        .iter()
        .find(|s| {
            s.get("codec_type")
                .and_then(|v| v.as_str())
                .is_some_and(|t| t == "audio")
        })
        .ok_or_else(|| AppError::Export("Audio file contains no audio stream".to_string()))?;

    let duration = parse_stream_duration(audio_stream)
        .or(format_duration)
        .ok_or_else(|| AppError::Export("Could not determine audio duration".to_string()))?;

    let sample_rate = audio_stream
        .get("sample_rate")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<u32>().ok());
    let channels = audio_stream
        .get("channels")
        .and_then(|x| x.as_u64())
        .and_then(|c| u32::try_from(c).ok());
    let audio_codec = audio_stream
        .get("codec_name")
        .and_then(|x| x.as_str())
        .map(|s| s.to_ascii_lowercase());

    Ok(AudioProbeInfo {
        duration,
        sample_rate,
        channels,
        audio_codec,
    })
}

fn extract_rotation_degrees(obj: &serde_json::Value) -> Option<i32> {
    let side_data_rotation = obj
        .get("side_data_list")
        .and_then(|list| list.as_array())
        .and_then(|arr| {
            arr.iter()
                .find_map(|entry| entry.get("rotation").and_then(|r| r.as_i64()))
        })
        .map(|r| r as i32);
    if side_data_rotation.is_some() {
        return side_data_rotation;
    }
    obj.get("tags")
        .and_then(|t| t.get("rotate"))
        .and_then(|r| r.as_str())
        .and_then(|s| s.parse::<i32>().ok())
}

fn parse_image_probe_json_with_rotation(
    json_str: &str,
) -> AppResult<(ImageProbeInfo, Option<i32>)> {
    let root: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|e| AppError::Export(format!("Failed to parse ffprobe JSON: {}", e)))?;

    let streams = root
        .get("streams")
        .and_then(|s| s.as_array())
        .ok_or_else(|| AppError::Export("ffprobe output missing streams array".to_string()))?;

    let stream = streams
        .iter()
        .find(|s| {
            s.get("codec_type")
                .and_then(|v| v.as_str())
                .is_some_and(|t| t == "video")
        })
        .ok_or_else(|| AppError::Export("File does not contain a readable image".to_string()))?;

    let mut width = stream
        .get("width")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .unwrap_or(0);
    let mut height = stream
        .get("height")
        .and_then(|x| x.as_u64())
        .and_then(|x| u32::try_from(x).ok())
        .unwrap_or(0);

    let frame_rotation = root
        .get("frames")
        .and_then(|f| f.as_array())
        .and_then(|arr| arr.first())
        .and_then(extract_rotation_degrees);
    let rotation = frame_rotation.or_else(|| extract_rotation_degrees(stream));

    if let Some(rot) = rotation {
        let norm = rot.rem_euclid(360);
        if norm == 90 || norm == 270 {
            std::mem::swap(&mut width, &mut height);
        }
    }

    if width == 0 || height == 0 {
        return Err(AppError::Export(
            "Image has invalid dimensions (0x0)".to_string(),
        ));
    }

    Ok((ImageProbeInfo { width, height }, rotation))
}

/// Inspect a JPEG file's EXIF APP1 IFD0 Orientation tag (`0x0112`) and return
/// `true` if the orientation swaps width and height (values 5, 6, 7, or 8).
fn jpeg_exif_orientation_swaps_axes(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut file, 256 * 1024), &mut buf);
    if buf.len() < 4 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return false;
    }

    let mut pos = 2usize;
    while pos + 2 <= buf.len() {
        while pos < buf.len() && buf[pos] == 0xFF {
            pos += 1;
        }
        if pos >= buf.len() {
            break;
        }
        let marker = buf[pos];
        pos += 1;

        // EOI (0xD9) or SOS (0xDA): stop scanning metadata segments.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        // Standalone markers without a length field (RST0..RST7, SOI, TEM).
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > buf.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([buf[pos], buf[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > buf.len() {
            break;
        }
        let payload = &buf[pos + 2..pos + seg_len];
        pos += seg_len;

        // APP1 EXIF segment: "Exif\0\0" followed by TIFF header.
        if marker == 0xE1 && payload.len() >= 14 && &payload[..6] == b"Exif\0\0" {
            let tiff = &payload[6..];
            let little_endian = match &tiff[..2] {
                b"II" => true,
                b"MM" => false,
                _ => continue,
            };
            let read_u16 = |data: &[u8], off: usize| -> Option<u16> {
                let b: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
                Some(if little_endian {
                    u16::from_le_bytes(b)
                } else {
                    u16::from_be_bytes(b)
                })
            };
            let read_u32 = |data: &[u8], off: usize| -> Option<u32> {
                let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
                Some(if little_endian {
                    u32::from_le_bytes(b)
                } else {
                    u32::from_be_bytes(b)
                })
            };

            if read_u16(tiff, 2) != Some(42) {
                continue;
            }
            let Some(ifd_off) = read_u32(tiff, 4).map(|v| v as usize) else {
                continue;
            };
            let Some(entry_count) = read_u16(tiff, ifd_off).map(usize::from) else {
                continue;
            };
            for i in 0..entry_count {
                let entry_off = ifd_off.saturating_add(2).saturating_add(i * 12);
                if entry_off + 12 > tiff.len() {
                    break;
                }
                if read_u16(tiff, entry_off) == Some(0x0112) {
                    let field_type = read_u16(tiff, entry_off + 2);
                    let count = read_u32(tiff, entry_off + 4);
                    if field_type == Some(3) && count.is_some_and(|c| c >= 1) {
                        if let Some(orientation) = read_u16(tiff, entry_off + 8) {
                            return matches!(orientation, 5..=8);
                        }
                    }
                    return false;
                }
            }
        }
    }

    false
}

/// Canonicalize a destination path even when the target file does not yet exist
/// by canonicalizing its existing parent directory and appending the filename.
pub(crate) fn canonicalize_destination(output_path: &Path) -> AppResult<PathBuf> {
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
    if output_path.is_dir() {
        return Err(AppError::Validation(format!(
            "Export path is an existing directory: {}",
            output_path.display()
        )));
    }

    if let Ok(existing) = std::fs::canonicalize(output_path) {
        return Ok(existing);
    }
    let canonical_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    Ok(canonical_parent.join(file_name))
}

/// Reject known container file extensions that conflict with the chosen `ExportContainer`.
pub(crate) fn validate_output_container_extension(
    output_path: &Path,
    container: ExportContainer,
) -> AppResult<()> {
    let Some(ext) = output_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return Ok(());
    };

    let mismatched = match container {
        ExportContainer::Mp4 => matches!(
            ext.as_str(),
            "webm" | "mkv" | "mov" | "avi" | "flv" | "ts" | "m2ts" | "ogv" | "ogg" | "wmv"
        ),
        ExportContainer::Webm => matches!(
            ext.as_str(),
            "mp4" | "m4v" | "mov" | "mkv" | "avi" | "flv" | "ts" | "m2ts" | "ogv" | "ogg" | "wmv"
        ),
    };

    if mismatched {
        let expected = match container {
            ExportContainer::Mp4 => "MP4 (.mp4)",
            ExportContainer::Webm => "WebM (.webm)",
        };
        return Err(AppError::Validation(format!(
            "Output file extension '.{}' does not match selected container {}",
            ext, expected
        )));
    }

    Ok(())
}

/// Distinguishes permanent spawn/IO/finalization/cancellation errors (abort
/// immediately without re-encoding) from retryable stream-copy muxing failures.
pub(crate) enum StreamCopyError {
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

        let packet_interval = format!("%+#{PROBE_PACKET_LIMIT}");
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
            &packet_interval,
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

    /// Probe duration, sample rate, channel count, and codec of an audio file via `ffprobe`.
    pub async fn probe_audio(path: &Path) -> AppResult<AudioProbeInfo> {
        let meta = tokio::fs::metadata(path).await.map_err(|e| {
            AppError::Export(format!("Cannot access audio '{}': {}", path.display(), e))
        })?;
        if !meta.is_file() {
            return Err(AppError::Export(format!(
                "Audio path is not a regular file: {}",
                path.display()
            )));
        }

        let path_str = path.to_str().ok_or_else(|| {
            AppError::Export("Audio path contains non-UTF8 characters".to_string())
        })?;

        let mut cmd = Command::new(crate::util::resolve_binary("ffprobe"));
        cmd.args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
            path_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        let output = cmd.output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ffmpeg_not_found_error("probing audio metadata")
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

        parse_audio_probe_json(&String::from_utf8_lossy(&output.stdout))
    }

    /// Probe pixel dimensions of a still image file via `ffprobe`.
    pub async fn probe_image(path: &Path) -> AppResult<ImageProbeInfo> {
        let meta = tokio::fs::metadata(path).await.map_err(|e| {
            AppError::Export(format!("Cannot access image '{}': {}", path.display(), e))
        })?;
        if !meta.is_file() {
            return Err(AppError::Export(format!(
                "Image path is not a regular file: {}",
                path.display()
            )));
        }

        let path_str = path.to_str().ok_or_else(|| {
            AppError::Export("Image path contains non-UTF8 characters".to_string())
        })?;

        let mut cmd = Command::new(crate::util::resolve_binary("ffprobe"));
        cmd.args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_frames",
            "-read_intervals",
            "%+#1",
        ]);
        if let Some(demuxer) = detect_image_format(path).ffprobe_demuxer() {
            cmd.args(["-f", demuxer]);
        }
        cmd.args(["-i", path_str])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        let output = cmd.output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ffmpeg_not_found_error("probing image metadata")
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

        let (mut info, probe_rotation) =
            parse_image_probe_json_with_rotation(&String::from_utf8_lossy(&output.stdout))?;
        if probe_rotation.is_none() && jpeg_exif_orientation_swaps_axes(path) {
            std::mem::swap(&mut info.width, &mut info.height);
        }
        Ok(info)
    }

    /// Reject export paths that collide with any v1 input clip or active source video.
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

    /// Reject export paths that collide with ANY resolved input path (video clips,
    /// external audio clips, image overlays, or active source video) (`GE5`).
    pub fn validate_nle_output_path(
        output_path: &Path,
        clips: &[ResolvedNleClip],
        audio_clips: &[ResolvedAudioClip],
        overlays: &[ResolvedExportOverlay],
        active_source_video: Option<&Path>,
    ) -> AppResult<PathBuf> {
        let canonical_dest = canonicalize_destination(output_path)?;

        for clip in clips {
            let canonical_in = std::fs::canonicalize(&clip.source_path)
                .unwrap_or_else(|_| clip.source_path.clone());
            if canonical_in == canonical_dest {
                return Err(AppError::Validation(
                    "Export destination cannot overwrite an input video clip".to_string(),
                ));
            }
        }

        for audio in audio_clips {
            let canonical_in = std::fs::canonicalize(&audio.source_path)
                .unwrap_or_else(|_| audio.source_path.clone());
            if canonical_in == canonical_dest {
                return Err(AppError::Validation(
                    "Export destination cannot overwrite an input audio file".to_string(),
                ));
            }
        }

        for overlay in overlays {
            if let ResolvedExportOverlay::ImageAsset { source_path, .. } = overlay {
                let canonical_in =
                    std::fs::canonicalize(source_path).unwrap_or_else(|_| source_path.clone());
                if canonical_in == canonical_dest {
                    return Err(AppError::Validation(
                        "Export destination cannot overwrite an input overlay image".to_string(),
                    ));
                }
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

    /// Export a legacy v1 highlight reel to `output_path`, emitting real-time `ExportStatus` events.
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
        let canonical_dest = Self::validate_output_path(output_path, clips, active_source_video)?;
        validate_output_container_extension(&canonical_dest, ExportContainer::Mp4)?;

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

        let has_active_transitions = plan.effective_transitions.iter().any(|&t| t > 0.0);
        if !has_active_transitions && can_use_stream_copy_fast_path(preset_id, 0.0, clips) {
            let source_paths: Vec<&Path> = clips.iter().map(|c| c.source_path.as_path()).collect();
            match Self::run_stream_copy_concat_paths(
                &source_paths,
                &canonical_dest,
                plan.total_duration,
                control,
            )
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

        match Self::run_normalized_export(clips, preset_id, &plan, &canonical_dest, control).await {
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

    /// Export a Pro NLE Core timeline with per-clip effects, transitions, audio tracks,
    /// overlays, and custom MP4/WebM settings (`GE1`–`GE5`, `GE9`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn export_nle(
        clips: &[ResolvedNleClip],
        transitions: &[BoundaryTransition],
        audio_clips: &[ResolvedAudioClip],
        overlays: &[ResolvedExportOverlay],
        preset_id: ExportPresetId,
        framing_mode: FramingMode,
        custom_export: Option<&CustomExportSettings>,
        output_path: &Path,
        active_source_video: Option<&Path>,
        control: &mut ExportControl,
    ) -> AppResult<ExportResult> {
        control.check_cancelled()?;
        if overlays.len() > MAX_OVERLAYS {
            return Err(AppError::Validation(format!(
                "Too many overlays ({}); maximum supported is {}",
                overlays.len(),
                MAX_OVERLAYS
            )));
        }

        let canonical_dest = Self::validate_nle_output_path(
            output_path,
            clips,
            audio_clips,
            overlays,
            active_source_video,
        )?;
        let container = custom_export
            .map(|c| c.container)
            .unwrap_or(ExportContainer::Mp4);
        validate_output_container_extension(&canonical_dest, container)?;

        // Verify all video, audio, and image files exist before staging or spawning FFmpeg.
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
        for audio in audio_clips {
            let meta = tokio::fs::metadata(&audio.source_path).await.map_err(|e| {
                AppError::Export(format!(
                    "Missing or unreadable audio file '{}': {}",
                    audio.source_path.display(),
                    e
                ))
            })?;
            if !meta.is_file() {
                return Err(AppError::Export(format!(
                    "Audio path is not a regular file: {}",
                    audio.source_path.display()
                )));
            }
        }
        for overlay in overlays {
            if let ResolvedExportOverlay::ImageAsset { source_path, .. } = overlay {
                let meta = tokio::fs::metadata(source_path).await.map_err(|e| {
                    AppError::Export(format!(
                        "Missing or unreadable overlay image '{}': {}",
                        source_path.display(),
                        e
                    ))
                })?;
                if !meta.is_file() {
                    return Err(AppError::Export(format!(
                        "Overlay image path is not a regular file: {}",
                        source_path.display()
                    )));
                }
            }
        }

        let staged_meta: Vec<StagedOverlayInput> = overlays
            .iter()
            .map(|ov| match ov {
                ResolvedExportOverlay::RasterizedPng {
                    start_time,
                    end_time,
                    opacity,
                    ..
                } => StagedOverlayInput {
                    start_time: *start_time,
                    end_time: *end_time,
                    opacity: *opacity,
                    rect: None,
                },
                ResolvedExportOverlay::ImageAsset {
                    start_time,
                    end_time,
                    x,
                    y,
                    width,
                    height,
                    opacity,
                    ..
                } => StagedOverlayInput {
                    start_time: *start_time,
                    end_time: *end_time,
                    opacity: *opacity,
                    rect: Some((*x, *y, *width, *height)),
                },
            })
            .collect();

        let nle_plan = build_nle_filter_complex(
            clips,
            transitions,
            audio_clips,
            &staged_meta,
            preset_id,
            framing_mode,
            custom_export,
        )?;

        let _ = control
            .progress
            .send(ExportStatus::Started {
                total_duration: nle_plan.plan.total_duration,
            })
            .await;

        let has_active_transitions = nle_plan.plan.effective_transitions.iter().any(|&t| t > 0.0);
        if !has_active_transitions
            && can_use_nle_stream_copy_fast_path(
                preset_id,
                clips,
                transitions,
                audio_clips,
                overlays,
                custom_export,
            )
        {
            let source_paths: Vec<&Path> = clips.iter().map(|c| c.source_path.as_path()).collect();
            match Self::run_stream_copy_concat_paths(
                &source_paths,
                &canonical_dest,
                nle_plan.plan.total_duration,
                control,
            )
            .await
            {
                Ok(file_size_bytes) => {
                    let result = ExportResult {
                        output_path: output_path.to_string_lossy().to_string(),
                        duration: nle_plan.plan.total_duration,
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
                        "[editor] NLE stream-copy concat failed ({}), falling back to normalized encode",
                        e
                    );
                }
            }
        }

        // Stage active RasterizedPng overlays into RAII `TempFileGuard`-managed temp files (`GE5`).
        let mut temp_overlay_guards: Vec<TempFileGuard> = Vec::new();
        let mut active_overlay_paths: Vec<PathBuf> =
            Vec::with_capacity(nle_plan.active_overlay_indices.len());
        let staging_res: AppResult<()> = (|| {
            for &orig_idx in &nle_plan.active_overlay_indices {
                match &overlays[orig_idx] {
                    ResolvedExportOverlay::RasterizedPng { png_bytes, .. } => {
                        let tmp_path = unique_sibling_temp_path(&canonical_dest, "overlay.png")?;
                        let guard = TempFileGuard::write_bytes(tmp_path.clone(), png_bytes)?;
                        active_overlay_paths.push(tmp_path);
                        temp_overlay_guards.push(guard);
                    }
                    ResolvedExportOverlay::ImageAsset { source_path, .. } => {
                        active_overlay_paths.push(source_path.clone());
                    }
                }
            }
            Ok(())
        })();

        if let Err(e) = staging_res {
            drop(temp_overlay_guards);
            control.check_cancelled()?;
            let _ = control
                .progress
                .send(ExportStatus::Failed(e.to_string()))
                .await;
            return Err(e);
        }

        let export_res = Self::run_nle_normalized_export(
            clips,
            audio_clips,
            &active_overlay_paths,
            preset_id,
            custom_export,
            &nle_plan,
            &canonical_dest,
            control,
        )
        .await;

        // Explicitly drop temp overlay PNGs immediately after FFmpeg completes/fails/cancels.
        drop(temp_overlay_guards);

        match export_res {
            Ok(file_size_bytes) => {
                let result = ExportResult {
                    output_path: output_path.to_string_lossy().to_string(),
                    duration: nle_plan.plan.total_duration,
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

    pub(crate) async fn run_stream_copy_concat_paths(
        source_paths: &[&Path],
        output_path: &Path,
        total_duration: f64,
        control: &mut ExportControl,
    ) -> Result<u64, StreamCopyError> {
        let list_path = unique_sibling_temp_path(output_path, "concat.txt")
            .map_err(StreamCopyError::Permanent)?;
        let mut list_content = String::new();
        for path in source_paths {
            let escaped = escape_concat_path(path).map_err(|e| match &e {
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
                args.push("-reinit_filter:v".to_string());
                args.push("0".to_string());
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

    #[allow(clippy::too_many_arguments)]
    async fn run_nle_normalized_export(
        clips: &[ResolvedNleClip],
        audio_clips: &[ResolvedAudioClip],
        active_overlay_paths: &[PathBuf],
        preset_id: ExportPresetId,
        custom_export: Option<&CustomExportSettings>,
        nle_plan: &NleFilterGraphPlan,
        output_path: &Path,
        control: &mut ExportControl,
    ) -> AppResult<u64> {
        let preset = preset_info(preset_id);
        let plan = &nle_plan.plan;

        let container = custom_export
            .map(|c| c.container)
            .unwrap_or(ExportContainer::Mp4);
        let video_codec = custom_export
            .map(|c| c.video_codec)
            .unwrap_or(ExportVideoCodec::H264);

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

            // 1. Video clip inputs: 0 .. clips.len()
            // Pass `-reinit_filter:v 0` (video streams only) so mid-stream adaptive video
            // resolution changes (e.g. Facebook/DASH MP4s) never reset the filtergraph's PTS,
            // while allowing audio streams to reinit cleanly on sample-rate/channel changes.
            for clip in clips {
                let input_str = clip.source_path.to_str().ok_or_else(|| {
                    AppError::Export("Clip path contains non-UTF8 characters".to_string())
                })?;
                args.push("-reinit_filter:v".to_string());
                args.push("0".to_string());
                args.push("-i".to_string());
                args.push(input_str.to_string());
            }

            // 2. Active external audio inputs
            for &idx in &nle_plan.active_audio_indices {
                let input_str = audio_clips[idx].source_path.to_str().ok_or_else(|| {
                    AppError::Export("Audio path contains non-UTF8 characters".to_string())
                })?;
                args.push("-i".to_string());
                args.push(input_str.to_string());
            }

            // 3. Active still-image overlay inputs, looped and bounded to `total_duration` (`GE5`)
            let loop_dur = format!("{:.6}", plan.total_duration.max(0.05));
            let loop_fps = format!("{:.3}", plan.target_fps);
            for ov_path in active_overlay_paths {
                let input_str = ov_path.to_str().ok_or_else(|| {
                    AppError::Export("Overlay path contains non-UTF8 characters".to_string())
                })?;
                match detect_image_format(ov_path) {
                    DetectedImageFormat::Gif => {
                        // FFmpeg 6.x `image2` does not map `.gif` to the GIF decoder; use the
                        // dedicated `gif` demuxer (which opens filenames literally, ignoring `%`)
                        // with `-stream_loop -1` so single-frame and animated GIFs stay live.
                        args.extend([
                            "-f".to_string(),
                            "gif".to_string(),
                            "-stream_loop".to_string(),
                            "-1".to_string(),
                            "-t".to_string(),
                            loop_dur.clone(),
                            "-i".to_string(),
                            input_str.to_string(),
                        ]);
                    }
                    other => {
                        args.extend([
                            "-f".to_string(),
                            "image2".to_string(),
                            "-pattern_type".to_string(),
                            "none".to_string(),
                            "-loop".to_string(),
                            "1".to_string(),
                            "-framerate".to_string(),
                            loop_fps.clone(),
                            "-t".to_string(),
                            loop_dur.clone(),
                        ]);
                        // Pass explicit decoder from magic bytes so extension-mismatched files
                        // (e.g., PNG or WebP saved as `.jpg`) decode cleanly instead of looping
                        // infinitely in `image2`'s extension-guessed decoder.
                        if let Some(decoder) = other.ffmpeg_decoder() {
                            args.extend(["-c:v".to_string(), decoder.to_string()]);
                        }
                        args.extend(["-i".to_string(), input_str.to_string()]);
                    }
                }
            }

            args.push(script_flag.to_string());
            args.push(script_str.to_string());
            args.push("-map".to_string());
            args.push(plan.video_out_label.clone());

            if let Some(ref audio_label) = plan.audio_out_label {
                args.push("-map".to_string());
                args.push(audio_label.clone());
            }

            let effective_crf = custom_export.and_then(|c| c.crf).unwrap_or(preset.crf);
            let custom_bitrate = custom_export.and_then(|c| c.video_bitrate_kbps);

            match (container, video_codec) {
                (ExportContainer::Mp4, ExportVideoCodec::H264) => {
                    let macroblocks_per_frame = f64::from(plan.target_width.div_ceil(16))
                        * f64::from(plan.target_height.div_ceil(16));
                    args.extend([
                        "-c:v".to_string(),
                        "libx264".to_string(),
                        "-pix_fmt".to_string(),
                        "yuv420p".to_string(),
                        "-preset".to_string(),
                        "medium".to_string(),
                    ]);
                    // x264's lossless mode requires High 4:4:4 Predictive even for
                    // yuv420p input; let x264 select it when CRF 0 is requested.
                    if custom_bitrate.is_some() || effective_crf != 0 {
                        args.extend(["-profile:v".to_string(), "high".to_string()]);
                    }
                    if let Some(bitrate) = custom_bitrate {
                        args.extend(["-b:v".to_string(), format!("{bitrate}k")]);
                    } else {
                        args.extend(["-crf".to_string(), effective_crf.to_string()]);
                    }
                    if macroblocks_per_frame <= 8_192.0
                        && macroblocks_per_frame * plan.target_fps <= 245_760.0
                    {
                        args.extend(["-level:v".to_string(), "4.1".to_string()]);
                    }
                    if custom_bitrate.is_none() {
                        if let Some(maxrate) = preset.maxrate_kbps {
                            args.push("-maxrate".to_string());
                            args.push(format!("{}k", maxrate));
                            args.push("-bufsize".to_string());
                            args.push(format!("{}k", maxrate.saturating_mul(2)));
                        }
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
                    ]);
                }
                (ExportContainer::Webm, ExportVideoCodec::Vp9) => {
                    let vp9_crf = custom_export.and_then(|c| c.crf).unwrap_or(30);
                    args.extend([
                        "-c:v".to_string(),
                        "libvpx-vp9".to_string(),
                        "-pix_fmt".to_string(),
                        "yuv420p".to_string(),
                        "-deadline".to_string(),
                        "good".to_string(),
                        "-cpu-used".to_string(),
                        "4".to_string(),
                        "-row-mt".to_string(),
                        "1".to_string(),
                    ]);
                    if let Some(bitrate) = custom_bitrate {
                        args.extend(["-b:v".to_string(), format!("{bitrate}k")]);
                    } else {
                        args.extend([
                            "-crf".to_string(),
                            vp9_crf.to_string(),
                            "-b:v".to_string(),
                            "0".to_string(),
                        ]);
                    }

                    if plan.audio_out_label.is_some() {
                        args.extend([
                            "-c:a".to_string(),
                            "libopus".to_string(),
                            "-b:a".to_string(),
                            "160k".to_string(),
                            "-ar".to_string(),
                            "48000".to_string(),
                            "-ac".to_string(),
                            "2".to_string(),
                        ]);
                    } else {
                        args.push("-an".to_string());
                    }

                    args.extend(["-f".to_string(), "webm".to_string()]);
                }
                _ => {
                    return Err(AppError::Validation(format!(
                        "Unsupported container/codec pair: {:?}/{:?}",
                        container, video_codec
                    )));
                }
            }

            args.extend([
                "-progress".to_string(),
                "pipe:1".to_string(),
                "-nostats".to_string(),
                "-y".to_string(),
                temp_out_str.clone(),
            ]);
            Ok(args)
        };

        let primary_args = build_args("-/filter_complex")?;
        match Self::run_ffmpeg_with_progress(
            &primary_args,
            plan.total_duration,
            control,
            "exporting NLE video",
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
                    "exporting NLE video",
                )
                .await?;
            }
            Err(e) => return Err(e),
        }

        control.check_cancelled()?;
        let size = Self::finalize_temp_output(&mut out_guard, output_path)?;
        Ok(size)
    }

    pub(crate) async fn run_ffmpeg_with_progress(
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
                    Self::drain_head_and_tail(stderr, MAX_STDERR_CAPTURE_BYTES),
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
                val.parse::<f64>().ok().map(|us| us / 1_000_000.0)
            } else {
                None
            };

            if let Some(secs) = current_secs {
                if total_duration > 0.0 && secs.is_finite() && secs >= 0.0 {
                    let pct = ((secs / total_duration) * 100.0).clamp(0.0, 99.5);
                    if last_percent < 0.0 || pct - last_percent >= 0.5 {
                        last_percent = pct;
                        let _ = progress_tx.send(ExportStatus::Progress(pct)).await;
                    }
                }
            }
        }

        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn drain_bounded<R: tokio::io::AsyncRead + Unpin>(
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

    /// Capture both the first quarter (head) and last three-quarters (tail) of FFmpeg stderr
    /// within `max_bytes`, so repeated mid-export warnings never evict the initial error cause.
    pub(crate) async fn drain_head_and_tail<R: tokio::io::AsyncRead + Unpin>(
        mut reader: R,
        max_bytes: usize,
    ) -> Vec<u8> {
        if max_bytes == 0 {
            let mut sink = [0u8; 4096];
            while matches!(reader.read(&mut sink).await, Ok(n) if n > 0) {}
            return Vec::new();
        }
        let head_cap = (max_bytes / 4).max(1);
        let tail_cap = max_bytes.saturating_sub(head_cap);
        let mut head = Vec::with_capacity(head_cap.min(16 * 1024));
        let mut tail: VecDeque<u8> = VecDeque::new();
        let mut dropped_bytes: usize = 0;
        let mut chunk = [0u8; 4096];

        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut slice = &chunk[..n];
                    if head.len() < head_cap {
                        let take = (head_cap - head.len()).min(slice.len());
                        head.extend_from_slice(&slice[..take]);
                        slice = &slice[take..];
                    }
                    if slice.is_empty() || tail_cap == 0 {
                        dropped_bytes = dropped_bytes.saturating_add(slice.len());
                        continue;
                    }
                    if slice.len() >= tail_cap {
                        dropped_bytes = dropped_bytes
                            .saturating_add(tail.len())
                            .saturating_add(slice.len() - tail_cap);
                        tail.clear();
                        tail.extend(&slice[slice.len() - tail_cap..]);
                    } else {
                        let overflow = tail
                            .len()
                            .saturating_add(slice.len())
                            .saturating_sub(tail_cap);
                        if overflow > 0 {
                            tail.drain(..overflow);
                            dropped_bytes = dropped_bytes.saturating_add(overflow);
                        }
                        tail.extend(slice);
                    }
                }
            }
        }

        if dropped_bytes == 0 {
            head.extend(tail);
            return head;
        }
        let marker = format!("\n... [truncated {dropped_bytes} bytes of ffmpeg stderr] ...\n");
        head.extend_from_slice(marker.as_bytes());
        head.extend(tail);
        head
    }

    pub(crate) fn verify_non_empty_temp_output(temp_path: &Path) -> AppResult<u64> {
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

    pub(crate) fn commit_temp_output(
        out_guard: &mut TempFileGuard,
        output_path: &Path,
    ) -> AppResult<()> {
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

    pub(crate) fn finalize_temp_output(
        out_guard: &mut TempFileGuard,
        output_path: &Path,
    ) -> AppResult<u64> {
        let size = Self::verify_non_empty_temp_output(out_guard.path())?;
        Self::commit_temp_output(out_guard, output_path)?;
        Ok(size)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectedImageFormat {
    Gif,
    Png,
    Jpeg,
    Webp,
    Bmp,
    Tiff,
    Unknown,
}

impl DetectedImageFormat {
    fn ffmpeg_decoder(self) -> Option<&'static str> {
        match self {
            Self::Png => Some("png"),
            Self::Jpeg => Some("mjpeg"),
            Self::Webp => Some("webp"),
            Self::Bmp => Some("bmp"),
            Self::Tiff => Some("tiff"),
            Self::Gif | Self::Unknown => None,
        }
    }

    fn ffprobe_demuxer(self) -> Option<&'static str> {
        match self {
            Self::Gif => Some("gif"),
            Self::Png => Some("png_pipe"),
            Self::Jpeg => Some("jpeg_pipe"),
            Self::Webp => Some("webp_pipe"),
            Self::Bmp => Some("bmp_pipe"),
            Self::Tiff => Some("tiff_pipe"),
            Self::Unknown => None,
        }
    }
}

/// Detect still/animated image format from magic header bytes, falling back to
/// `.gif` extension detection only if magic bytes cannot be inspected.
fn detect_image_format(path: &Path) -> DetectedImageFormat {
    if let Ok(mut f) = std::fs::File::open(path) {
        let mut magic = [0u8; 12];
        let mut read = 0usize;
        while read < magic.len() {
            match std::io::Read::read(&mut f, &mut magic[read..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => read += n,
            }
        }
        let header = &magic[..read];
        if header.len() >= 6 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
            return DetectedImageFormat::Gif;
        }
        if header.len() >= PNG_MAGIC.len() && &header[..PNG_MAGIC.len()] == PNG_MAGIC {
            return DetectedImageFormat::Png;
        }
        if header.len() >= 3 && &header[..3] == b"\xff\xd8\xff" {
            return DetectedImageFormat::Jpeg;
        }
        if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
            return DetectedImageFormat::Webp;
        }
        if header.len() >= 2 && &header[..2] == b"BM" {
            return DetectedImageFormat::Bmp;
        }
        if header.len() >= 4 && (&header[..4] == b"II*\0" || &header[..4] == b"MM\0*") {
            return DetectedImageFormat::Tiff;
        }
        return DetectedImageFormat::Unknown;
    }

    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
    {
        DetectedImageFormat::Gif
    } else {
        DetectedImageFormat::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_detect_image_format_by_magic_ignores_mismatched_extension() {
        let dir = TempDir::new().unwrap();

        let png_as_jpg = dir.path().join("logo.jpg");
        std::fs::write(&png_as_jpg, PNG_MAGIC).unwrap();
        assert_eq!(detect_image_format(&png_as_jpg), DetectedImageFormat::Png);

        let png_as_gif = dir.path().join("logo.gif");
        std::fs::write(&png_as_gif, PNG_MAGIC).unwrap();
        assert_eq!(detect_image_format(&png_as_gif), DetectedImageFormat::Png);

        let jpg_as_png = dir.path().join("photo.png");
        std::fs::write(&jpg_as_png, b"\xff\xd8\xff\xe0").unwrap();
        assert_eq!(detect_image_format(&jpg_as_png), DetectedImageFormat::Jpeg);

        let webp_as_jpg = dir.path().join("sticker.jpg");
        std::fs::write(&webp_as_jpg, b"RIFF\x1a\x00\x00\x00WEBP").unwrap();
        assert_eq!(detect_image_format(&webp_as_jpg), DetectedImageFormat::Webp);

        let gif_as_png = dir.path().join("anim.png");
        std::fs::write(&gif_as_png, b"GIF89a\x01\x00").unwrap();
        assert_eq!(detect_image_format(&gif_as_png), DetectedImageFormat::Gif);
    }

    #[test]
    fn test_parse_media_probe_json_rejects_avi_and_missing_video_pts_from_stream_copy() {
        let avi_json = r#"{
            "format": { "format_name": "avi", "duration": "2.050000" },
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "codec_tag_string": "H264",
                    "is_avc": "false",
                    "pix_fmt": "yuv420p",
                    "width": 320,
                    "height": 240,
                    "avg_frame_rate": "30/1",
                    "time_base": "1/30",
                    "duration": "2.000000",
                    "start_time": "0.000000",
                    "nb_frames": "60",
                    "has_b_frames": 2,
                    "extradata": "00000000: 00 00 00 01",
                    "sample_aspect_ratio": "1:1"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "mp3",
                    "time_base": "32/1225",
                    "duration": "2.050000",
                    "start_time": "0.000000",
                    "sample_rate": "44100",
                    "channels": 1
                }
            ],
            "packets": [
                { "codec_type": "video", "dts_time": "0.000000", "flags": "K__" },
                { "codec_type": "audio", "pts_time": "0.000000", "dts_time": "0.000000", "flags": "K__" }
            ]
        }"#;
        let probe = parse_media_probe_json(avi_json).unwrap();
        assert!(
            probe.stream_copy_signature.is_none(),
            "PTS-less / AVI B-frame stream must not be eligible for MP4 stream copy"
        );
    }

    #[test]
    fn test_parse_media_probe_json_bounds_filters_bogus_timebase_fps() {
        let bogus_avg = r#"{
            "format": { "duration": "2.0" },
            "streams": [{
                "codec_type": "video",
                "codec_name": "h264",
                "width": 1280,
                "height": 720,
                "avg_frame_rate": "1000/1",
                "r_frame_rate": "60/1"
            }]
        }"#;
        let probe = parse_media_probe_json(bogus_avg).unwrap();
        assert!((probe.fps - 60.0).abs() < 1e-6);

        let bogus_both = r#"{
            "format": { "duration": "2.0" },
            "streams": [{
                "codec_type": "video",
                "codec_name": "vp9",
                "width": 1280,
                "height": 720,
                "avg_frame_rate": "0/0",
                "r_frame_rate": "90000/1"
            }]
        }"#;
        let probe2 = parse_media_probe_json(bogus_both).unwrap();
        assert!((probe2.fps - 30.0).abs() < 1e-6);
    }

    #[test]
    fn test_parse_image_probe_json_and_exif_orientation_swap() {
        let frame_rot = r#"{
            "frames": [{
                "side_data_list": [{ "side_data_type": "3x3 displaymatrix", "rotation": -90 }]
            }],
            "streams": [{
                "codec_type": "video",
                "width": 320,
                "height": 160
            }]
        }"#;
        let (info, rot) = parse_image_probe_json_with_rotation(frame_rot).unwrap();
        assert_eq!((info.width, info.height), (160, 320));
        assert_eq!(rot, Some(-90));

        // Synthetic JPEG with APP1 EXIF Orientation = 6 (90 deg CW) in little-endian TIFF
        let dir = TempDir::new().unwrap();
        let jpg_path = dir.path().join("orient6.jpg");
        let mut f = std::fs::File::create(&jpg_path).unwrap();
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&6u16.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let seg_len = (2 + 6 + tiff.len()) as u16;
        f.write_all(&[0xFF, 0xD8, 0xFF, 0xE1]).unwrap();
        f.write_all(&seg_len.to_be_bytes()).unwrap();
        f.write_all(b"Exif\0\0").unwrap();
        f.write_all(&tiff).unwrap();
        f.write_all(&[0xFF, 0xD9]).unwrap();
        drop(f);
        assert!(jpeg_exif_orientation_swaps_axes(&jpg_path));
    }

    #[test]
    fn test_canonicalize_destination_rejects_existing_directory() {
        let dir = TempDir::new().unwrap();
        let subdir = dir.path().join("existing_dir.mp4");
        std::fs::create_dir(&subdir).unwrap();
        let err = canonicalize_destination(&subdir).unwrap_err();
        assert!(err.to_string().contains("existing directory"), "{err}");
    }

    #[test]
    fn test_validate_output_container_extension() {
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.mp4"),
            ExportContainer::Mp4
        )
        .is_ok());
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.m4v"),
            ExportContainer::Mp4
        )
        .is_ok());
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.webm"),
            ExportContainer::Mp4
        )
        .is_err());
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.mkv"),
            ExportContainer::Mp4
        )
        .is_err());
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.webm"),
            ExportContainer::Webm
        )
        .is_ok());
        assert!(validate_output_container_extension(
            Path::new("/tmp/out.mp4"),
            ExportContainer::Webm
        )
        .is_err());
        assert!(
            validate_output_container_extension(Path::new("/tmp/out"), ExportContainer::Mp4)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_read_progress_stream_is_monotonic() {
        let stream =
            "out_time_us=1000000\nout_time_us=5000000\nout_time_us=2000000\nout_time_us=6000000\n";
        let (tx, mut rx) = mpsc::channel(16);
        Exporter::read_progress_stream(stream.as_bytes(), 10.0, &tx)
            .await
            .unwrap();
        drop(tx);
        let mut percents = Vec::new();
        while let Some(status) = rx.recv().await {
            if let ExportStatus::Progress(p) = status {
                percents.push(p);
            }
        }
        assert_eq!(percents, vec![10.0, 50.0, 60.0]);
    }

    #[test]
    fn test_has_edit_list_preroll_packets_flags_unobserved_stream_at_cap() {
        let packets: Vec<serde_json::Value> = (0..PROBE_PACKET_LIMIT)
            .map(|i| {
                serde_json::json!({
                    "codec_type": "video",
                    "pts_time": format!("{:.6}", i as f64 / 30.0),
                    "dts_time": format!("{:.6}", i as f64 / 30.0),
                    "flags": "K__"
                })
            })
            .collect();
        let root = serde_json::json!({ "packets": packets });
        assert!(has_edit_list_preroll_packets(&root, 0, 30.0, true));
        assert!(!has_edit_list_preroll_packets(&root, 0, 30.0, false));
    }
}
