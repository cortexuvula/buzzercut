use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::editor::exporter::{unique_sibling_temp_path, Exporter, TempFileGuard};
use crate::error::{ffmpeg_not_found_error, AppError, AppResult};

/// Maximum stderr bytes retained from FFmpeg during waveform extraction.
const MAX_WAVEFORM_STDERR_BYTES: usize = 64 * 1024;

/// Subdirectory inside `clips_dir` where editor thumbnails, waveform peaks, and
/// transcoded audio previews are cached (`GE6`).
pub const EDITOR_CACHE_SUBDIR: &str = "editor_cache";

/// Default and maximum thumbnail frames per contact-sheet strip.
pub const DEFAULT_THUMBNAIL_COUNT: u32 = 8;
pub const MAX_THUMBNAIL_COUNT: u32 = 24;
pub const THUMBNAIL_TILE_HEIGHT: u32 = 90;

/// Default and bounded waveform peak bin counts.
pub const DEFAULT_WAVEFORM_BINS: u32 = 120;
pub const MIN_WAVEFORM_BINS: u32 = 16;
pub const MAX_WAVEFORM_BINS: u32 = 512;

/// Contact-sheet JPEG strip metadata returned by `get_clip_thumbnails`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipThumbnailStrip {
    pub asset_id: String,
    pub stream_url: String,
    pub count: u32,
    pub tile_width: u32,
    pub tile_height: u32,
}

/// Normalized audio waveform peak data returned by `get_audio_waveform`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioWaveformData {
    pub asset_id: String,
    pub peaks: Vec<f32>,
    pub duration: f64,
}

/// Return `<clips_dir>/editor_cache`.
pub fn editor_cache_dir(clips_dir: &Path) -> PathBuf {
    clips_dir.join(EDITOR_CACHE_SUBDIR)
}

/// Stable 128-bit FNV-1a hash (deterministic across Rust versions and platforms).
fn fnv1a_128(parts: &[&[u8]]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for part in parts {
        for &byte in *part {
            hash ^= u128::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{:032x}", hash)
}

/// Compute a deterministic cache key from `(canonical_path, file_size, mtime, variant)` (`GE6`).
pub fn cache_key_for_media(canonical_path: &Path, variant: &str) -> AppResult<String> {
    let meta = std::fs::metadata(canonical_path).map_err(|e| {
        AppError::Export(format!(
            "Cannot read metadata for '{}': {}",
            canonical_path.display(),
            e
        ))
    })?;
    let size_bytes = meta.len().to_le_bytes();
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .to_le_bytes();
    let path_str = canonical_path.to_string_lossy();
    Ok(fnv1a_128(&[
        path_str.as_bytes(),
        &size_bytes,
        &mtime_nanos,
        variant.as_bytes(),
    ]))
}

/// Compute deterministic tile width/height for a contact-sheet thumbnail strip.
pub fn thumbnail_tile_dimensions(width: u32, height: u32) -> (u32, u32) {
    let tile_h = THUMBNAIL_TILE_HEIGHT;
    let raw_w = if width > 0 && height > 0 {
        ((f64::from(tile_h) * f64::from(width)) / f64::from(height)).round() as u32
    } else {
        160
    };
    let clamped = raw_w.clamp(40, 240);
    let even_w = if clamped.is_multiple_of(2) {
        clamped
    } else {
        clamped + 1
    };
    (even_w, tile_h)
}

/// Compute the deterministic thumbnail strip cache path for a media file.
pub fn thumbnail_cache_path(
    clips_dir: &Path,
    canonical_path: &Path,
    count: u32,
) -> AppResult<PathBuf> {
    let variant = format!("thumb_v2_n{count}");
    let key = cache_key_for_media(canonical_path, &variant)?;
    Ok(editor_cache_dir(clips_dir).join(format!("{key}.jpg")))
}

/// Minimum normalization denominator (-26 dBFS, 20x max gain) so un-mastered
/// voiceover recordings normalize clearly while pure silence / room noise stays bounded.
const MIN_WAVEFORM_NORM_PEAK: f32 = 0.05;

/// Normalize waveform peaks into `[0.0, 1.0]` with gain capped at `1 / MIN_WAVEFORM_NORM_PEAK`.
fn normalize_waveform_peaks(peaks: &mut [f32]) {
    let max_peak = peaks.iter().copied().fold(0.0_f32, f32::max);
    if max_peak > 1e-4 {
        let inv = 1.0_f32 / max_peak.max(MIN_WAVEFORM_NORM_PEAK);
        for p in peaks {
            *p = (*p * inv).clamp(0.0, 1.0);
        }
    }
}

/// Compute the deterministic waveform peaks JSON cache path for a media file.
pub fn waveform_cache_path(
    clips_dir: &Path,
    canonical_path: &Path,
    bins: u32,
) -> AppResult<PathBuf> {
    let variant = format!("wave_v3_b{bins}");
    let key = cache_key_for_media(canonical_path, &variant)?;
    Ok(editor_cache_dir(clips_dir).join(format!("{key}.peaks.json")))
}

/// Compute the deterministic audio preview cache path for a non-web-playable audio file.
pub fn audio_preview_cache_path(clips_dir: &Path, canonical_path: &Path) -> AppResult<PathBuf> {
    let key = cache_key_for_media(canonical_path, "audio_preview_v1")?;
    Ok(editor_cache_dir(clips_dir).join(format!("{key}.preview.m4a")))
}

/// Returns true if an audio file can be played directly in HTML5 `<audio>` across
/// macOS WKWebView, Windows WebView2, and Linux WebKitGTK.
pub fn can_play_audio_directly(path: &Path, audio_codec: Option<&str>) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let codec = audio_codec.map(|c| c.to_ascii_lowercase());
    match (ext.as_deref(), codec.as_deref()) {
        (Some("mp3"), Some("mp3") | None) => true,
        (Some("wav"), Some(c)) if c.starts_with("pcm_") => true,
        (Some("wav"), None) => true,
        (Some("m4a" | "aac"), Some("aac") | None) => true,
        _ => false,
    }
}

/// Refresh mtime on a cache hit so background cleanup keeps active cache files fresh.
fn touch_mtime(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Atomically publish a temp file to `target_path` without pre-deleting an
/// existing destination file.
fn publish_temp_file(guard: &mut TempFileGuard, target_path: &Path) -> AppResult<()> {
    std::fs::rename(guard.path(), target_path).map_err(|e| {
        AppError::Export(format!(
            "Failed to publish cache file '{}': {}",
            target_path.display(),
            e
        ))
    })?;
    guard.disarm();
    Ok(())
}

/// Generate (or reuse cached) JPEG contact-sheet thumbnail strip for a video file (`GE6`).
///
/// Caller must hold `Controller::conversion_lock_for(cache_path)` so concurrent
/// callers targeting the same deterministic path are serialized cleanly.
pub async fn generate_thumbnail_strip(
    source_path: &Path,
    duration: f64,
    width: u32,
    height: u32,
    count: u32,
    cache_path: &Path,
) -> AppResult<(u32, u32, u32)> {
    let clamped_count = count.clamp(1, MAX_THUMBNAIL_COUNT);
    let (tile_w, tile_h) = thumbnail_tile_dimensions(width, height);

    if let Ok(meta) = tokio::fs::metadata(cache_path).await {
        if meta.is_file() && meta.len() > 0 {
            touch_mtime(cache_path);
            return Ok((clamped_count, tile_w, tile_h));
        }
    }

    if let Some(parent) = cache_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let source_str = source_path
        .to_str()
        .ok_or_else(|| AppError::Export("Source path contains non-UTF8 characters".to_string()))?;

    let tmp_path = unique_sibling_temp_path(cache_path, "thumb.jpg")?;
    let tmp_str = tmp_path
        .to_str()
        .ok_or_else(|| AppError::Export("Temp thumbnail path contains non-UTF8".to_string()))?
        .to_string();
    let mut guard = TempFileGuard::reserve(tmp_path)?;

    let safe_dur = if duration.is_finite() && duration > 0.1 {
        duration
    } else {
        0.1
    };
    let sample_fps = (f64::from(clamped_count) / safe_dur).min(60.0);
    let vf = format!(
        "fps={sample_fps:.12},scale=w='if(gte(dar,{tile_w}/{tile_h}),{tile_w},max(2,2*floor({tile_h}*dar/2)))':h='if(gte(dar,{tile_w}/{tile_h}),max(2,2*floor({tile_w}/dar/2)),{tile_h})',setsar=1,pad={tile_w}:{tile_h}:(ow-iw)/2:(oh-ih)/2:color=black,tile={clamped_count}x1"
    );

    let mut cmd = Command::new(crate::util::resolve_binary("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-i",
        source_str,
        "-map",
        "0:V:0",
        "-vf",
        &vf,
        "-frames:v",
        "1",
        "-q:v",
        "5",
        "-f",
        "image2",
        "-update",
        "1",
        "-vcodec",
        "mjpeg",
        "-y",
        &tmp_str,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    let output = cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ffmpeg_not_found_error("generating clip thumbnails")
        } else {
            AppError::Export(format!("Failed to spawn ffmpeg for thumbnails: {}", e))
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Export(format!(
            "Thumbnail generation failed for '{}': {}",
            source_path.display(),
            stderr.trim()
        )));
    }

    let meta = tokio::fs::metadata(guard.path()).await?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(AppError::Export(
            "FFmpeg produced an empty thumbnail strip".to_string(),
        ));
    }

    publish_temp_file(&mut guard, cache_path)?;
    Ok((clamped_count, tile_w, tile_h))
}

/// Generate (or reuse cached) normalized audio waveform peaks for a video or audio file (`GE6`).
///
/// Caller must hold `Controller::conversion_lock_for(cache_path)` so concurrent
/// callers targeting the same deterministic path are serialized cleanly.
pub async fn generate_waveform_peaks(
    source_path: &Path,
    duration: f64,
    has_audio: bool,
    bins: u32,
    cache_path: &Path,
) -> AppResult<Vec<f32>> {
    let bin_count = bins.clamp(MIN_WAVEFORM_BINS, MAX_WAVEFORM_BINS) as usize;

    if let Ok(raw) = tokio::fs::read_to_string(cache_path).await {
        if let Ok(parsed) = serde_json::from_str::<Vec<f32>>(&raw) {
            if parsed.len() == bin_count {
                touch_mtime(cache_path);
                return Ok(parsed);
            }
        }
    }

    if let Some(parent) = cache_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let peaks = if !has_audio {
        vec![0.0_f32; bin_count]
    } else {
        let source_str = source_path.to_str().ok_or_else(|| {
            AppError::Export("Source path contains non-UTF8 characters".to_string())
        })?;

        let mut cmd = Command::new(crate::util::resolve_binary("ffmpeg"));
        let duration_arg = format!("{:.6}", duration.max(0.05));
        cmd.args([
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-i",
            source_str,
            "-map",
            "0:a:0",
            "-vn",
            "-af",
            "aresample=8000:async=1:first_pts=0",
            "-t",
            &duration_arg,
            "-ac",
            "1",
            "-ar",
            "8000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ffmpeg_not_found_error("extracting audio waveform")
            } else {
                AppError::Export(format!("Failed to spawn ffmpeg for waveform: {}", e))
            }
        })?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::Export("Failed to capture waveform stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppError::Export("Failed to capture waveform stderr".to_string()))?;

        let expected_samples = (duration.max(0.05) * 8_000.0).max(bin_count as f64);
        let mut bins_vec = vec![0.0_f32; bin_count];

        let read_pcm = async {
            let mut buf = [0u8; 8192];
            let mut carry = [0u8; 4];
            let mut carry_len = 0usize;
            let mut sample_idx: u64 = 0;

            loop {
                let n = stdout.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                let mut slice = &buf[..n];
                if carry_len > 0 {
                    let needed = 4 - carry_len;
                    if slice.len() < needed {
                        carry[carry_len..carry_len + slice.len()].copy_from_slice(slice);
                        carry_len += slice.len();
                        continue;
                    }
                    carry[carry_len..4].copy_from_slice(&slice[..needed]);
                    let sample = f32::from_le_bytes(carry).abs();
                    if sample.is_finite() {
                        let b = (((sample_idx as f64) / expected_samples) * (bin_count as f64))
                            .floor() as usize;
                        let idx = b.min(bin_count - 1);
                        if sample > bins_vec[idx] {
                            bins_vec[idx] = sample;
                        }
                    }
                    sample_idx += 1;
                    carry_len = 0;
                    slice = &slice[needed..];
                }

                let (chunks, rem) = slice.as_chunks::<4>();
                for &chunk in chunks {
                    let sample = f32::from_le_bytes(chunk).abs();
                    if sample.is_finite() {
                        let b = (((sample_idx as f64) / expected_samples) * (bin_count as f64))
                            .floor() as usize;
                        let idx = b.min(bin_count - 1);
                        if sample > bins_vec[idx] {
                            bins_vec[idx] = sample;
                        }
                    }
                    sample_idx += 1;
                }
                if !rem.is_empty() {
                    carry[..rem.len()].copy_from_slice(rem);
                    carry_len = rem.len();
                }
            }
            Ok::<_, std::io::Error>(())
        };

        let read_err = Exporter::drain_head_and_tail(stderr, MAX_WAVEFORM_STDERR_BYTES);

        let (pcm_res, err_bytes) = tokio::join!(read_pcm, read_err);
        let status = child
            .wait()
            .await
            .map_err(|e| AppError::Export(format!("Failed to wait for waveform ffmpeg: {}", e)))?;
        pcm_res?;

        if !status.success() {
            let stderr_text = String::from_utf8_lossy(&err_bytes);
            return Err(AppError::Export(format!(
                "Waveform extraction failed for '{}': {}",
                source_path.display(),
                stderr_text.trim()
            )));
        }

        // Normalize peaks cleanly into [0.0, 1.0] (capped at 20x gain for quiet speech).
        normalize_waveform_peaks(&mut bins_vec);
        bins_vec
    };

    let json = serde_json::to_string(&peaks)
        .map_err(|e| AppError::Export(format!("Failed to serialize waveform peaks: {}", e)))?;
    let tmp_path = unique_sibling_temp_path(cache_path, "peaks.tmp")?;
    let mut guard = TempFileGuard::write(tmp_path, &json)?;
    publish_temp_file(&mut guard, cache_path)?;

    Ok(peaks)
}

/// Transcode a non-web-playable audio file (e.g. FLAC/OGG/Opus) to `.preview.m4a`
/// in `<clips_dir>/editor_cache/` for cross-platform HTML5 `<audio>` playback (`GE6`).
pub async fn ensure_audio_preview(
    source_path: &Path,
    audio_codec: Option<&str>,
    cache_path: &Path,
) -> AppResult<PathBuf> {
    if can_play_audio_directly(source_path, audio_codec) {
        return Ok(source_path.to_path_buf());
    }

    if let Ok(meta) = tokio::fs::metadata(cache_path).await {
        if meta.is_file() && meta.len() > 0 {
            touch_mtime(cache_path);
            return Ok(cache_path.to_path_buf());
        }
    }

    if let Some(parent) = cache_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let source_str = source_path
        .to_str()
        .ok_or_else(|| AppError::Export("Audio path contains non-UTF8 characters".to_string()))?;

    let tmp_path = unique_sibling_temp_path(cache_path, "audio.m4a.tmp")?;
    let tmp_str = tmp_path
        .to_str()
        .ok_or_else(|| AppError::Export("Temp audio path contains non-UTF8".to_string()))?
        .to_string();
    let mut guard = TempFileGuard::reserve(tmp_path)?;

    let mut cmd = Command::new(crate::util::resolve_binary("ffmpeg"));
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-v",
        "error",
        "-i",
        source_str,
        "-map",
        "0:a:0",
        "-vn",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-ar",
        "48000",
        "-ac",
        "2",
        "-movflags",
        "+faststart",
        "-f",
        "mp4",
        "-y",
        &tmp_str,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    let output = cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ffmpeg_not_found_error("converting audio preview")
        } else {
            AppError::Export(format!("Failed to spawn ffmpeg for audio preview: {}", e))
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Export(format!(
            "Audio preview conversion failed for '{}': {}",
            source_path.display(),
            stderr.trim()
        )));
    }

    let meta = tokio::fs::metadata(guard.path()).await?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(AppError::Export(
            "FFmpeg produced an empty audio preview".to_string(),
        ));
    }

    publish_temp_file(&mut guard, cache_path)?;
    Ok(cache_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_normalize_waveform_peaks_boosts_quiet_speech_and_bounds_noise() {
        // Quiet un-mastered voiceover (-18 dBFS ~ 0.125 peak) normalizes to full height.
        let mut speech = vec![0.0, 0.0625, 0.125, 0.03125];
        normalize_waveform_peaks(&mut speech);
        assert!((speech[2] - 1.0).abs() < 1e-5, "speech={speech:?}");
        assert!((speech[1] - 0.5).abs() < 1e-5, "speech={speech:?}");
        assert!((speech[3] - 0.25).abs() < 1e-5, "speech={speech:?}");

        // Very quiet speech (-24 dBFS ~ 0.063 peak) also normalizes cleanly.
        let mut soft_speech = vec![0.02, 0.063, 0.0315];
        normalize_waveform_peaks(&mut soft_speech);
        assert!((soft_speech[1] - 1.0).abs() < 1e-5);
        assert!((soft_speech[2] - 0.5).abs() < 1e-3);

        // Near-silent room noise (-60 dBFS = 0.001) is capped at 20x gain (0.02), not 1.0.
        let mut noise = vec![0.0005, 0.001, 0.0002];
        normalize_waveform_peaks(&mut noise);
        assert!(
            (noise[1] - 0.02).abs() < 1e-5,
            "Noise floor should stay bounded at 20x gain, got {noise:?}"
        );

        // Digital silence stays zero.
        let mut silence = vec![0.0, 0.0, 0.0];
        normalize_waveform_peaks(&mut silence);
        assert_eq!(silence, vec![0.0, 0.0, 0.0]);
    }

    #[tokio::test]
    async fn test_generate_waveform_peaks_normalizes_quiet_wav_and_bounds_near_silence() {
        let dir = TempDir::new().unwrap();
        let speech_wav = dir.path().join("quiet_speech.wav");
        let noise_wav = dir.path().join("near_silence.wav");

        // Create a -20 dBFS (exact amplitude 0.1) mono 16-bit PCM WAV via FFmpeg.
        let status = Command::new(crate::util::resolve_binary("ffmpeg"))
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.1*sin(2*PI*440*t):s=48000:d=0.5",
                "-ac",
                "1",
                "-c:a",
                "pcm_s16le",
                "-y",
                speech_wav.to_str().unwrap(),
            ])
            .status()
            .await
            .unwrap();
        assert!(status.success());

        // Create a -60 dBFS (exact amplitude 0.001) mono 16-bit PCM WAV via FFmpeg.
        let status = Command::new(crate::util::resolve_binary("ffmpeg"))
            .args([
                "-hide_banner",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=0.001*sin(2*PI*440*t):s=48000:d=0.5",
                "-ac",
                "1",
                "-c:a",
                "pcm_s16le",
                "-y",
                noise_wav.to_str().unwrap(),
            ])
            .status()
            .await
            .unwrap();
        assert!(status.success());

        let speech_cache = waveform_cache_path(dir.path(), &speech_wav, 32).unwrap();
        let speech_peaks = generate_waveform_peaks(&speech_wav, 0.5, true, 32, &speech_cache)
            .await
            .unwrap();
        let speech_max = speech_peaks.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            speech_max > 0.95,
            "Expected -20 dBFS WAV peaks to normalize near 1.0, got {speech_max}"
        );

        let noise_cache = waveform_cache_path(dir.path(), &noise_wav, 32).unwrap();
        let noise_peaks = generate_waveform_peaks(&noise_wav, 0.5, true, 32, &noise_cache)
            .await
            .unwrap();
        let noise_max = noise_peaks.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            noise_max < 0.05,
            "Expected -60 dBFS WAV noise floor to remain bounded (< 0.05), got {noise_max}"
        );
    }
}
