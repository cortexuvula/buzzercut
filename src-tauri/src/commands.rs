use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Local;
use tauri::{Emitter, State};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Duration;

use crate::clipper::{ClipResult, Clipper};
use crate::controller::{
    ActiveVoiceoverSession, Controller, RegisteredAudioAsset, RegisteredEditorAsset,
    RegisteredImageAsset, RegisteredThumbnailAsset, VoiceoverSessionState,
};
use crate::converter::{ConversionStatus, Converter};
use crate::editor::{
    decode_overlay_png_base64, export_presets, media_cache, validate_transition_secs,
    AudioWaveformData, BoundaryTransition, ClipThumbnailStrip, ColorAdjustments,
    CustomExportSettings, EditorDraft, EditorProject, EditorProjectSummary, ExportControl,
    ExportOverlaySpec, ExportPresetId, ExportPresetInfo, ExportRequest, ExportResult, ExportStatus,
    Exporter, FramingMode, NleExportRequest, NormalizedCrop, OverlayItem, OverlayKind,
    ResolvedAudioClip, ResolvedExportOverlay, ResolvedNleClip, ResolvedTimelineClip,
    EDITOR_PROJECT_SCHEMA_VERSION, MAX_OVERLAYS, MAX_TRANSITION_SECS, MIN_CLIP_DURATION_SECS,
};
use crate::error::AppError;
use crate::settings::Settings;
use crate::storage::Clip;
use crate::video_server::VideoServer;
use crate::voiceover::{
    self, AudioCaptureBackend, AudioInputDevice, CpalCaptureBackend, VoiceoverEvent,
    VoiceoverLevelEvent, VoiceoverRecorderHandle,
};

const CONVERSION_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);
const CLIP_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);
const EXPORT_CANCEL_GRACE: Duration = Duration::from_secs(5);
const GLOBAL_DRAFT_KEY: &str = "__global__";

/// Prepared clip/media asset ready for Video Editor preview and export.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PreparedEditorClip {
    pub asset_id: String,
    pub clip_id: Option<i64>,
    pub source_path: String,
    pub file_name: String,
    pub stream_url: String,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub sample_aspect_ratio: Option<(u32, u32)>,
    pub fps: f64,
    pub has_audio: bool,
    pub missing: bool,
}

/// Hydrated timeline item inside a loaded editor draft.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorDraftItem {
    pub clip: PreparedEditorClip,
    pub trim_start: f64,
    pub trim_end: f64,
}

/// Hydrated editor draft returned by `load_editor_draft`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorDraft {
    pub source_video_path: String,
    pub items: Vec<LoadedEditorDraftItem>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    pub transition_secs: f64,
    pub updated_at: Option<String>,
}

/// Metadata returned immediately when a voiceover recording starts.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VoiceoverStartInfo {
    pub device_name: String,
    pub file_name: String,
}

#[derive(Clone, serde::Serialize)]
struct VoiceoverLevelNotification {
    recording_id: String,
    #[serde(flatten)]
    level: VoiceoverLevelEvent,
}

#[derive(Clone, serde::Serialize)]
struct VoiceoverErrorNotification {
    recording_id: String,
    message: String,
}

/// Prepared external audio asset ready for NLE preview and export (`GE4`, `GE6`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PreparedAudioAsset {
    pub asset_id: String,
    pub source_path: String,
    pub file_name: String,
    pub stream_url: String,
    pub duration: f64,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub missing: bool,
}

/// Prepared external image/logo asset ready for NLE preview and export (`GE5`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PreparedImageAsset {
    pub asset_id: String,
    pub source_path: String,
    pub file_name: String,
    pub stream_url: String,
    pub width: u32,
    pub height: u32,
    pub missing: bool,
}

/// Hydrated video clip inside a loaded v2 `EditorProject`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorProjectClip {
    pub id: String,
    pub clip: PreparedEditorClip,
    pub trim_start: f64,
    pub trim_end: f64,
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

/// Hydrated external audio clip inside a loaded v2 `EditorProject`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorProjectAudio {
    pub id: String,
    pub audio: PreparedAudioAsset,
    pub track_index: u8,
    pub timeline_offset: f64,
    pub trim_start: f64,
    pub trim_end: f64,
    pub volume: f64,
    pub muted: bool,
    pub fade_in: f64,
    pub fade_out: f64,
    pub duck_under_video: bool,
}

/// Hydrated overlay entry inside a loaded v2 `EditorProject`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorProjectOverlay {
    pub item: OverlayItem,
    pub image_asset: Option<PreparedImageAsset>,
}

/// Hydrated v2 project returned by `load_editor_project` (`GE7`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedEditorProject {
    pub id: String,
    pub name: String,
    pub source_video_path: Option<String>,
    pub schema_version: u32,
    pub clips: Vec<LoadedEditorProjectClip>,
    pub transitions: Vec<BoundaryTransition>,
    pub audio_clips: Vec<LoadedEditorProjectAudio>,
    pub overlays: Vec<LoadedEditorProjectOverlay>,
    pub preset_id: ExportPresetId,
    pub framing_mode: FramingMode,
    pub custom_export: Option<CustomExportSettings>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Response from opening a video, including playback path, authenticated stream
/// URL, and probed metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OpenVideoResponse {
    /// Path to the video file to play (may be converted)
    pub play_path: String,
    /// Original canonicalized source path (for clipping and clip history)
    pub source_path: String,
    /// Ready authenticated local HTTP URL from `VideoServer`
    pub stream_url: String,
    /// Video duration in seconds
    pub duration: f64,
    /// Whether conversion was performed
    pub converted: bool,
    /// Saved playback timestamp in seconds to resume from (0.0 if fresh or near end)
    #[serde(default)]
    pub resume_position: f64,
}

/// Summary of a recently opened source video for the Start Hub.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RecentVideoEntry {
    pub video_path: String,
    pub file_name: String,
    pub last_position: f64,
    pub duration: f64,
    pub last_opened_at: String,
    pub clip_count: usize,
    pub exists: bool,
}

/// Aggregated startup state for the adaptive Start Hub and saved-clips sidebar.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StartupOverview {
    pub recent_videos: Vec<RecentVideoEntry>,
    pub clips: Vec<Clip>,
    pub projects: Vec<EditorProjectSummary>,
    #[serde(default)]
    pub missing_sources: Vec<String>,
}

/// Wrapper around a `tokio::task::JoinHandle` that aborts the spawned task on
/// drop. Prevents orphaned FFmpeg tasks when a command future is cancelled or
/// times out.
struct AbortOnDrop<T> {
    handle: JoinHandle<T>,
}

impl<T> AbortOnDrop<T> {
    fn new(handle: JoinHandle<T>) -> Self {
        Self { handle }
    }

    fn abort_handle(&self) -> tokio::task::AbortHandle {
        self.handle.abort_handle()
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// RAII guard that keeps an in-flight cache path protected in
/// `Controller::in_flight_preview_paths` (and optionally its editor prep
/// `AbortHandle` in `Controller::active_editor_prep_aborts`) across Phase 2
/// through Phase 3 registration, releasing both even on cancellation or panic.
struct EditorPrepGuard {
    controller: Arc<Mutex<Controller>>,
    prep_id: Option<u64>,
    in_flight_path: Option<PathBuf>,
}

impl EditorPrepGuard {
    fn new(
        controller: Arc<Mutex<Controller>>,
        prep_id: Option<u64>,
        in_flight_path: Option<PathBuf>,
    ) -> Self {
        Self {
            controller,
            prep_id,
            in_flight_path,
        }
    }

    fn release_with_locked(&mut self, ctrl: &mut Controller) {
        if let Some(id) = self.prep_id.take() {
            ctrl.unregister_editor_prep_abort(id);
        }
        if let Some(path) = self.in_flight_path.take() {
            ctrl.untrack_in_flight_preview_path(&path);
        }
    }

    async fn release_async(&mut self) {
        if self.prep_id.is_none() && self.in_flight_path.is_none() {
            return;
        }
        let controller = Arc::clone(&self.controller);
        let mut ctrl = controller.lock().await;
        self.release_with_locked(&mut ctrl);
    }
}

impl Drop for EditorPrepGuard {
    fn drop(&mut self) {
        let prep_id = self.prep_id.take();
        let in_flight_path = self.in_flight_path.take();
        if prep_id.is_none() && in_flight_path.is_none() {
            return;
        }
        if let Ok(mut ctrl) = self.controller.try_lock() {
            if let Some(id) = prep_id {
                ctrl.unregister_editor_prep_abort(id);
            }
            if let Some(path) = in_flight_path {
                ctrl.untrack_in_flight_preview_path(&path);
            }
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let controller = Arc::clone(&self.controller);
            handle.spawn(async move {
                let mut ctrl = controller.lock().await;
                if let Some(id) = prep_id {
                    ctrl.unregister_editor_prep_abort(id);
                }
                if let Some(path) = in_flight_path {
                    ctrl.untrack_in_flight_preview_path(&path);
                }
            });
        }
    }
}

/// Internal typed error for editor clip preparation so `load_editor_draft_logic`
/// only marks genuinely missing/unreadable/corrupt clip files as `missing: true`
/// and propagates infrastructure errors (missing FFmpeg, SQLite, VideoServer,
/// disk/conversion failures, timeouts, editor closure) cleanly.
#[derive(Debug)]
enum EditorClipPrepError {
    MissingOrInvalidClip(String),
    EditorClosed(String),
    Infrastructure(String),
}

impl EditorClipPrepError {
    fn into_message(self) -> String {
        match self {
            Self::MissingOrInvalidClip(msg)
            | Self::EditorClosed(msg)
            | Self::Infrastructure(msg) => msg,
        }
    }
}

fn classify_probe_error(err: AppError) -> EditorClipPrepError {
    match err {
        AppError::Ffmpeg(_) | AppError::Io(_) | AppError::Storage(_) => {
            EditorClipPrepError::Infrastructure(err.to_string())
        }
        AppError::Export(ref msg) if msg.starts_with("Failed to run ffprobe:") => {
            EditorClipPrepError::Infrastructure(err.to_string())
        }
        other => EditorClipPrepError::MissingOrInvalidClip(other.to_string()),
    }
}

fn classify_direct_play_error(err: AppError) -> EditorClipPrepError {
    match err {
        AppError::Ffmpeg(_) | AppError::Io(_) | AppError::Storage(_) => {
            EditorClipPrepError::Infrastructure(err.to_string())
        }
        AppError::Clip(ref msg) if msg.starts_with("Failed to run ffprobe:") => {
            EditorClipPrepError::Infrastructure(err.to_string())
        }
        other => EditorClipPrepError::MissingOrInvalidClip(other.to_string()),
    }
}

fn classify_convert_error(err: AppError) -> EditorClipPrepError {
    match err {
        AppError::Clip(ref msg)
            if msg.starts_with("Cannot access input video")
                || msg.starts_with("Input path is not a regular file") =>
        {
            EditorClipPrepError::MissingOrInvalidClip(err.to_string())
        }
        other => EditorClipPrepError::Infrastructure(other.to_string()),
    }
}

/// Core logic for opening a video, separated from Tauri event emission.
///
/// The caller provides a `progress_tx` channel so conversion progress events
/// are forwarded to whichever consumer wires them up (e.g. Tauri events in
/// the `open_video` command, or a channel in tests).
pub async fn open_video_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    path: PathBuf,
    progress_tx: mpsc::Sender<ConversionStatus>,
) -> Result<OpenVideoResponse, String> {
    open_video_logic_with_timeout(
        controller,
        video_server,
        path,
        progress_tx,
        CONVERSION_TIMEOUT,
    )
    .await
}

async fn open_video_logic_with_timeout(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    path: PathBuf,
    progress_tx: mpsc::Sender<ConversionStatus>,
    conversion_timeout: Duration,
) -> Result<OpenVideoResponse, String> {
    // Check file exists and is a regular file before any work
    if !path.exists() {
        return Err(format!("Video file does not exist: {}", path.display()));
    }
    if !path.is_file() {
        return Err(format!("Path is not a file: {}", path.display()));
    }

    // Canonicalize so symlinks/relative paths share consistent SQLite history keys
    let source_path = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());

    // Phase 1: Quick check, generation bump, cancel any prior conversion, and
    // spawn Phase 2 with per-cache-path serialization and in-flight cleanup
    // protection already registered before releasing the Controller lock.
    let timeout_tx = progress_tx.clone();
    let (generation, mut media_task, mut cache_guard) = {
        let mut ctrl = controller.lock().await;
        ctrl.open_generation = ctrl.open_generation.wrapping_add(1);
        let generation = ctrl.open_generation;
        if let Some(prev_abort) = ctrl.active_conversion_abort.take() {
            prev_abort.abort();
        }
        let clips_dir = ctrl.clips_dir.clone();
        let expected_cache_path = Converter::get_output_path(&source_path, &clips_dir).ok();
        let path_lock = expected_cache_path
            .as_deref()
            .map(|p| ctrl.conversion_lock_for(p));
        let in_flight_path = expected_cache_path
            .as_deref()
            .map(|p| ctrl.track_in_flight_preview_path(p));

        let source_for_task = source_path.clone();
        let media_task = AbortOnDrop::new(tokio::task::spawn(async move {
            let converted = !Converter::can_play_directly(&source_for_task).await?;
            let play_path = if converted {
                let _path_guard = match path_lock {
                    Some(ref lock) => Some(lock.lock().await),
                    None => None,
                };
                Converter::convert_to_mp4(&source_for_task, &clips_dir, progress_tx).await?
            } else {
                drop(progress_tx);
                source_for_task
            };
            // Probe the file actually played, since source containers may lack a
            // duration even when the converted MP4 has one.
            let duration = Converter::get_duration(&play_path).await?;
            Ok::<_, crate::error::AppError>((play_path, converted, duration))
        }));

        ctrl.active_conversion_abort = Some(media_task.abort_handle());
        let cache_guard = EditorPrepGuard::new(Arc::clone(&controller), None, in_flight_path);
        (generation, media_task, cache_guard)
    }; // Lock released here

    let (play_path, converted, duration) =
        match tokio::time::timeout(conversion_timeout, &mut media_task.handle).await {
            Ok(Ok(Ok(result))) => result,
            Ok(Ok(Err(e))) => {
                clear_conversion_abort_if_current(&controller, generation, &mut cache_guard).await;
                return Err(e.to_string());
            }
            Ok(Err(join_err)) => {
                clear_conversion_abort_if_current(&controller, generation, &mut cache_guard).await;
                if join_err.is_cancelled() {
                    return Err("Video open superseded by newer request".to_string());
                }
                let msg = format!("Video preparation panicked: {:?}", join_err.into_panic());
                let _ = timeout_tx.send(ConversionStatus::Failed(msg.clone())).await;
                return Err(msg);
            }
            Err(_) => {
                // Dropping the task aborts probing/conversion and kills FFmpeg.
                drop(media_task);
                clear_conversion_abort_if_current(&controller, generation, &mut cache_guard).await;
                let msg = "Conversion timed out after 4 hours".to_string();
                let _ = timeout_tx.send(ConversionStatus::Failed(msg.clone())).await;
                return Err(msg);
            }
        };
    drop(timeout_tx);

    // Phase 3: Validate generation, load clips, and start VideoServer BEFORE
    // mutating Controller state so any Phase 3 failure leaves state intact.
    let mut ctrl = controller.lock().await;
    if ctrl.open_generation != generation {
        cache_guard.release_with_locked(&mut ctrl);
        return Err("Video open superseded by newer request".to_string());
    }

    let clips = match ctrl.fetch_clips_for_video(&source_path) {
        Ok(clips) => clips,
        Err(e) => {
            cache_guard.release_with_locked(&mut ctrl);
            return Err(e.to_string());
        }
    };

    let source_path_str = match source_path.to_str() {
        Some(s) => s.to_string(),
        None => {
            cache_guard.release_with_locked(&mut ctrl);
            return Err("Video path contains non-UTF8 characters".to_string());
        }
    };

    let session = match ctrl.store.upsert_video_session(&source_path_str, duration) {
        Ok(session) => session,
        Err(e) => {
            cache_guard.release_with_locked(&mut ctrl);
            return Err(e.to_string());
        }
    };

    let resume_position = if session.last_position.is_finite()
        && duration.is_finite()
        && session.last_position >= 1.0
        && session.last_position < (duration - 1.0).max(0.0)
    {
        session.last_position
    } else {
        0.0
    };

    // Persist the session before publishing a new HTTP playback source. A failed
    // SQLite write must leave the previous player's stream intact.
    let server_res = {
        let mut server = video_server.lock().await;
        server.start_with_url(play_path.clone())
    };
    let stream_url = match server_res {
        Ok(url) => url,
        Err(e) => {
            cache_guard.release_with_locked(&mut ctrl);
            return Err(e);
        }
    };

    // Commit state atomically only after every fallible step succeeded.
    // `last_play_path` is set before releasing `cache_guard` under the same
    // lock so cleanup protection transfers with zero gap.
    ctrl.current_video = Some(source_path.clone());
    ctrl.last_play_path = Some(play_path.clone());
    ctrl.clip_count = clips.len() as i32;
    ctrl.active_conversion_abort = None;
    cache_guard.release_with_locked(&mut ctrl);

    Ok(OpenVideoResponse {
        play_path: play_path.to_string_lossy().to_string(),
        source_path: source_path_str,
        stream_url,
        duration,
        converted,
        resume_position,
    })
}

async fn clear_conversion_abort_if_current(
    controller: &Arc<Mutex<Controller>>,
    generation: u64,
    cache_guard: &mut EditorPrepGuard,
) {
    let mut ctrl = controller.lock().await;
    if ctrl.open_generation == generation {
        ctrl.active_conversion_abort = None;
    }
    cache_guard.release_with_locked(&mut ctrl);
}

/// Open a video file, converting if necessary for web playback.
///
/// Uses a 3-phase approach to avoid holding the controller lock during conversion:
/// 1. Quick check (hold lock briefly to bump generation and cancel prior work)
/// 2. Codec probe, conversion, duration probe (no lock held — can take minutes to hours)
/// 3. Finalize (re-acquire lock, verify generation, start `VideoServer`, commit)
///
/// Emits progress events to the frontend during conversion and awaits event
/// draining before returning so no stray events race after playback begins.
#[tauri::command]
pub async fn open_video(
    app: tauri::AppHandle,
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    path: String,
) -> Result<OpenVideoResponse, String> {
    let path = PathBuf::from(&path);

    // Create channel for conversion progress
    let (progress_tx, mut progress_rx) = mpsc::channel::<ConversionStatus>(100);

    // Spawn task to forward progress to frontend via Tauri events
    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(status) = progress_rx.recv().await {
            match status {
                ConversionStatus::Started { duration } => {
                    if let Err(e) = app_clone.emit("conversion-started", duration) {
                        eprintln!("[commands] Failed to emit conversion-started: {}", e);
                    }
                }
                ConversionStatus::Progress(percent) => {
                    if let Err(e) = app_clone.emit("conversion-progress", percent) {
                        eprintln!("[commands] Failed to emit conversion-progress: {}", e);
                    }
                }
                ConversionStatus::Completed { output_path } => {
                    if let Err(e) = app_clone.emit(
                        "conversion-completed",
                        output_path.to_string_lossy().to_string(),
                    ) {
                        eprintln!("[commands] Failed to emit conversion-completed: {}", e);
                    }
                }
                ConversionStatus::Failed(error) => {
                    if let Err(e) = app_clone.emit("conversion-failed", error) {
                        eprintln!("[commands] Failed to emit conversion-failed: {}", e);
                    }
                }
                ConversionStatus::FallbackToTranscode => {
                    if let Err(e) = app_clone.emit("conversion-fallback", ()) {
                        eprintln!("[commands] Failed to emit conversion-fallback: {}", e);
                    }
                }
            }
        }
    });

    // Call the core logic; `progress_tx` is moved in and dropped before it returns,
    // allowing the forwarder task to drain all queued events and exit cleanly.
    let result = open_video_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        path,
        progress_tx,
    )
    .await;

    if let Err(e) = forwarder.await {
        eprintln!("[commands] Conversion event forwarder task panicked: {}", e);
    }

    result
}

/// Core logic for saving a clip, separated from Tauri wrapper for testability.
///
/// Uses a 3-phase approach to minimize lock contention:
/// 1. Acquire single-permit `clip_semaphore` (owned RAII permit) + compute paths
/// 2. Run FFmpeg clip extraction in an `AbortOnDrop` task bounded by `CLIP_TIMEOUT`
/// 3. Re-acquire lock to persist clip metadata in SQLite
///
/// Because the permit is an owned `OwnedSemaphorePermit` and the FFmpeg task is
/// wrapped in `AbortOnDrop`, early returns, panics, timeouts, and future
/// cancellations always release the permit and kill FFmpeg without deadlocking.
pub async fn save_clip_logic(
    controller: Arc<Mutex<Controller>>,
    current_pos: f64,
    duration: f64,
) -> Result<ClipResult, String> {
    if !current_pos.is_finite() || !duration.is_finite() || current_pos < 0.0 || duration <= 0.0 {
        return Err(
            "Invalid clip position or duration: must be finite with position >= 0 and duration > 0"
                .to_string(),
        );
    }

    // Phase 1: Quick setup (hold lock briefly)
    let (_permit, clipper, video_path, output_path, start_time, end_time) = {
        let ctrl = controller.lock().await;

        let permit = Arc::clone(&ctrl.clip_semaphore)
            .try_acquire_owned()
            .map_err(|_| "Clip already in progress".to_string())?;

        let video_path = ctrl
            .current_video
            .clone()
            .ok_or_else(|| "No video loaded".to_string())?;

        let (start, end) = ctrl.clipper.calculate_times(current_pos, duration);

        // Validate clip has positive duration (permit drops automatically on error)
        Clipper::validate_times(start, end)?;

        // Both existing files and history rows reserve filenames. A file may
        // have been removed externally before the next history refresh; reusing
        // its path would let the old history entry delete the new highlight.
        let mut clip_number = ctrl
            .clipper
            .next_clip_number(&video_path, ctrl.settings.output_dir.as_deref())
            .map_err(|e| e.to_string())?;
        let output = loop {
            let candidate = ctrl
                .clipper
                .output_path(
                    &video_path,
                    clip_number,
                    ctrl.settings.output_dir.as_deref(),
                )
                .map_err(|e| e.to_string())?;
            let candidate_str = candidate
                .to_str()
                .ok_or_else(|| "Output path contains non-UTF8 characters".to_string())?;
            if !ctrl
                .store
                .contains_clip_path(candidate_str)
                .map_err(|e| e.to_string())?
            {
                break candidate;
            }
            clip_number = clip_number
                .checked_add(1)
                .ok_or_else(|| "Clip numbering exhausted".to_string())?;
        };

        let clipper = ctrl.clipper.clone();

        (permit, clipper, video_path, output, start, end)
    }; // MutexGuard dropped here; `_permit` stays held through Phase 2 & 3

    // Phase 2: FFmpeg execution (no lock held — other commands can proceed)
    let mut clip_task = AbortOnDrop::new(tokio::task::spawn({
        let clipper = clipper.clone();
        let video_path = video_path.clone();
        let output_path = output_path.clone();
        async move {
            clipper
                .save_clip(&video_path, start_time, end_time, &output_path)
                .await
                .map_err(|e| e.to_string())
        }
    }));

    let result = match tokio::time::timeout(CLIP_TIMEOUT, &mut clip_task.handle).await {
        Ok(Ok(r)) => r,
        Ok(Err(join_err)) => {
            if join_err.is_panic() {
                Err(format!(
                    "Clip generation panicked: {:?}",
                    join_err.into_panic()
                ))
            } else {
                Err(format!("Clip task cancelled: {}", join_err))
            }
        }
        Err(_) => {
            drop(clip_task);
            Err("Clip generation timed out after 10 minutes".to_string())
        }
    };

    // Phase 3: Update state (re-acquire lock)
    if let Ok(ref clip_result) = result {
        if clip_result.success {
            let video_path_str = video_path.to_str().ok_or_else(|| {
                let msg = "Video path contains non-UTF8 characters".to_string();
                eprintln!("[commands] Failed to record clip in SQLite: {}", msg);
                msg
            })?;

            let mut ctrl = controller.lock().await;
            if let Err(e) =
                ctrl.store
                    .add_clip(video_path_str, &clip_result.path, start_time, end_time)
            {
                eprintln!("[commands] Failed to save clip metadata to SQLite: {}", e);
                return Err(format!(
                    "Clip saved to disk, but failed to record in database: {}",
                    e
                ));
            }
            if ctrl.current_video.as_deref() == Some(video_path.as_path()) {
                ctrl.clip_count += 1;
            }
        }
    }

    result
}

#[tauri::command]
pub async fn save_clip(
    state: State<'_, Arc<Mutex<Controller>>>,
    current_pos: f64,
    duration: f64,
) -> Result<ClipResult, String> {
    save_clip_logic(state.inner().clone(), current_pos, duration).await
}

/// Core logic for getting clips, separated from Tauri wrapper for testability
pub async fn get_clips_logic(controller: Arc<Mutex<Controller>>) -> Result<Vec<Clip>, String> {
    let (source, saved_clips) = {
        let ctrl = controller.lock().await;
        let Some(source) = ctrl.current_video.clone() else {
            return Ok(Vec::new());
        };
        let source_str = source
            .to_str()
            .ok_or_else(|| "Video path contains non-UTF8 characters".to_string())?;
        let clips = ctrl
            .store
            .get_clips_for_video(source_str)
            .map_err(|e| e.to_string())?;
        (source, clips)
    };
    let clips = inspect_saved_clips(&controller, saved_clips).await;
    let mut ctrl = controller.lock().await;
    if ctrl.current_video.as_ref() == Some(&source) {
        ctrl.clip_count = clips.len() as i32;
    }
    Ok(clips)
}

/// Return all saved clips for the currently loaded video.
#[tauri::command]
pub async fn get_clips(state: State<'_, Arc<Mutex<Controller>>>) -> Result<Vec<Clip>, String> {
    get_clips_logic(state.inner().clone()).await
}

/// Core logic for deleting a clip, separated from Tauri wrapper for testability
pub async fn delete_clip_logic(controller: Arc<Mutex<Controller>>, id: i64) -> Result<(), String> {
    let ctrl = controller.lock().await;
    ctrl.delete_clip(id).map_err(|e| e.to_string())
}

/// Delete a clip by ID — looks up the authoritative clip path in SQLite,
/// removes the file from disk, and deletes the DB entry.
#[tauri::command]
pub async fn delete_clip(state: State<'_, Arc<Mutex<Controller>>>, id: i64) -> Result<(), String> {
    delete_clip_logic(state.inner().clone(), id).await
}

/// Core logic for starting/refreshing the video server for the currently loaded video.
pub async fn start_video_server_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
) -> Result<String, String> {
    // Serialize retries with open/close under the Controller -> VideoServer
    // lock order so a captured old path cannot restore a closed/switched video.
    let ctrl = controller.lock().await;
    let play_path = ctrl
        .last_play_path
        .clone()
        .ok_or_else(|| "No video loaded".to_string())?;
    let mut server = video_server.lock().await;
    server.start_with_url(play_path)
}

/// Start (or refresh) the local HTTP server to stream the currently loaded video
/// with range request support and per-session token authentication.
#[tauri::command]
pub async fn start_video_server(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
) -> Result<String, String> {
    start_video_server_logic(state.inner().clone(), video_server.inner().clone()).await
}

fn summarize_project_row(row: crate::storage::StoredEditorProjectRow) -> EditorProjectSummary {
    let clip_count = serde_json::from_str::<EditorProject>(&row.project_json)
        .map(|p| p.clips.len())
        .unwrap_or(0);
    EditorProjectSummary {
        id: row.id,
        name: row.name,
        source_video_path: row.source_video_path,
        clip_count,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

/// Inspect saved clip files off-lock. Only prune missing clips when both their
/// source and parent directory are accessible; unavailable media retains history.
async fn inspect_saved_clips_with_sources(
    controller: &Arc<Mutex<Controller>>,
    all_clips: Vec<Clip>,
) -> (Vec<Clip>, std::collections::HashMap<String, bool>) {
    let mut source_exists = std::collections::HashMap::new();
    for path in all_clips.iter().map(|clip| &clip.video_path) {
        if let std::collections::hash_map::Entry::Vacant(entry) = source_exists.entry(path.clone())
        {
            let exists = tokio::fs::metadata(path)
                .await
                .map(|meta| meta.is_file())
                .unwrap_or(false);
            entry.insert(exists);
        }
    }

    let mut valid_clips = Vec::with_capacity(all_clips.len());
    let mut stale_ids = Vec::new();
    for clip in all_clips {
        let clip_path = std::path::Path::new(&clip.clip_path);
        match tokio::fs::metadata(clip_path).await {
            Ok(meta) if meta.is_file() => valid_clips.push(clip),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let parent_exists = match clip_path.parent() {
                    Some(parent) => tokio::fs::try_exists(parent).await.unwrap_or(false),
                    None => false,
                };
                if parent_exists && source_exists.get(&clip.video_path) == Some(&true) {
                    stale_ids.push(clip.id);
                } else {
                    // An unmounted source may leave an empty mount point directory.
                    // Preserve history until both source and clip parent are accessible.
                    valid_clips.push(clip);
                }
            }
            Err(e) => {
                eprintln!(
                    "[commands] Could not inspect clip {}: {}",
                    clip_path.display(),
                    e
                );
                valid_clips.push(clip);
            }
        }
    }

    if !stale_ids.is_empty() {
        let ctrl = controller.lock().await;
        if let Err(e) = ctrl.store.delete_clips(&stale_ids) {
            eprintln!("[commands] Failed to prune stale clip entries: {}", e);
        }
    }
    (valid_clips, source_exists)
}

/// Inspect saved clip files off-lock, discarding the source-existence map.
async fn inspect_saved_clips(
    controller: &Arc<Mutex<Controller>>,
    all_clips: Vec<Clip>,
) -> Vec<Clip> {
    inspect_saved_clips_with_sources(controller, all_clips)
        .await
        .0
}

/// Return the byte size of an existing regular file without relying on
/// dialog-scoped `tauri-plugin-fs` permissions.
pub async fn get_file_size_logic(path: PathBuf) -> Result<u64, String> {
    let meta = tokio::fs::metadata(&path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("File does not exist: {}", path.display())
        } else {
            format!("Failed to inspect file {}: {}", path.display(), e)
        }
    })?;
    if !meta.is_file() {
        return Err(format!("Path is not a file: {}", path.display()));
    }
    Ok(meta.len())
}

#[tauri::command]
pub async fn get_file_size(path: String) -> Result<u64, String> {
    get_file_size_logic(PathBuf::from(path)).await
}

/// Core logic for loading the adaptive Start Hub overview.
///
/// Follows the 3-phase lock discipline:
/// 1. Snapshot clips, video sessions, and editor projects under a brief Controller lock.
/// 2. Inspect clip files (for stale pruning) and recent video files (`exists`) off lock.
/// 3. Re-acquire Controller lock briefly only if confirmed-stale clip IDs must be pruned.
pub async fn get_startup_overview_logic(
    controller: Arc<Mutex<Controller>>,
) -> Result<StartupOverview, String> {
    const RECENT_VIDEOS_LIMIT: usize = 20;

    let (all_clips, sessions, project_rows) = {
        let ctrl = controller.lock().await;
        let clips = ctrl.store.get_all_clips().map_err(|e| e.to_string())?;
        let sessions = ctrl
            .store
            .list_video_sessions(RECENT_VIDEOS_LIMIT)
            .map_err(|e| e.to_string())?;
        let project_rows = ctrl
            .store
            .list_editor_projects(None)
            .map_err(|e| e.to_string())?;
        (clips, sessions, project_rows)
    };

    let (valid_clips, source_exists) =
        inspect_saved_clips_with_sources(&controller, all_clips).await;

    let mut clip_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut missing_sources_set = std::collections::BTreeSet::new();
    for clip in &valid_clips {
        *clip_counts.entry(clip.video_path.clone()).or_insert(0) += 1;
        if source_exists.get(&clip.video_path) != Some(&true) {
            missing_sources_set.insert(clip.video_path.clone());
        }
    }

    let mut recent_videos = Vec::with_capacity(sessions.len());
    for session in sessions {
        let exists = match source_exists.get(&session.video_path) {
            Some(&known) => known,
            None => tokio::fs::metadata(&session.video_path)
                .await
                .map(|meta| meta.is_file())
                .unwrap_or(false),
        };
        if !exists {
            missing_sources_set.insert(session.video_path.clone());
        }
        let file_name = std::path::Path::new(&session.video_path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| session.video_path.clone());
        let clip_count = clip_counts.get(&session.video_path).copied().unwrap_or(0);
        recent_videos.push(RecentVideoEntry {
            video_path: session.video_path,
            file_name,
            last_position: session.last_position,
            duration: session.duration,
            last_opened_at: session.last_opened_at,
            clip_count,
            exists,
        });
    }

    let projects = project_rows
        .into_iter()
        .map(summarize_project_row)
        .collect();

    Ok(StartupOverview {
        recent_videos,
        clips: valid_clips,
        projects,
        missing_sources: missing_sources_set.into_iter().collect(),
    })
}

#[tauri::command]
pub async fn get_startup_overview(
    state: State<'_, Arc<Mutex<Controller>>>,
) -> Result<StartupOverview, String> {
    get_startup_overview_logic(state.inner().clone()).await
}

/// Core logic for persisting playback position for the active video session.
///
/// Validates finite non-negative values and ignores writes whose `video_path`
/// does not match `Controller::current_video` so late async ticks from a prior
/// video can never overwrite a newly loaded video's saved position.
pub async fn update_video_position_logic(
    controller: Arc<Mutex<Controller>>,
    video_path: String,
    position: f64,
    duration: f64,
) -> Result<(), String> {
    if !position.is_finite() || !duration.is_finite() || position < 0.0 || duration < 0.0 {
        return Err(
            "Invalid video position or duration: must be finite and non-negative".to_string(),
        );
    }
    if video_path.trim().is_empty() {
        return Ok(());
    }
    let ctrl = controller.lock().await;
    let matches_current = ctrl
        .current_video
        .as_deref()
        .and_then(|p| p.to_str())
        .is_some_and(|current| current == video_path);
    if !matches_current {
        return Ok(());
    }
    ctrl.store
        .update_video_position(&video_path, position, duration)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn update_video_position(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_path: String,
    position: f64,
    duration: f64,
) -> Result<(), String> {
    update_video_position_logic(state.inner().clone(), video_path, position, duration).await
}

/// Core logic for closing the active clipping video and returning to the Start Hub.
///
/// Advances `open_generation` and aborts any in-flight open conversion so a
/// completed Phase 2 task cannot restore playback in Phase 3, then clears
/// `VideoServer` playback state under the strict `Controller -> VideoServer` lock order.
pub async fn close_video_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
) -> Result<(), String> {
    let mut ctrl = controller.lock().await;
    ctrl.open_generation = ctrl.open_generation.wrapping_add(1);
    if let Some(abort) = ctrl.active_conversion_abort.take() {
        abort.abort();
    }
    {
        let mut server = video_server.lock().await;
        server.clear_video()?;
    }
    ctrl.current_video = None;
    ctrl.last_play_path = None;
    ctrl.clip_count = 0;
    Ok(())
}

#[tauri::command]
pub async fn close_video(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
) -> Result<(), String> {
    close_video_logic(state.inner().clone(), video_server.inner().clone()).await
}

/// Core logic for removing a recent video entry from the Start Hub without
/// deleting saved clips or files on disk.
pub async fn remove_recent_video_logic(
    controller: Arc<Mutex<Controller>>,
    video_path: String,
) -> Result<(), String> {
    let ctrl = controller.lock().await;
    ctrl.store
        .delete_video_session(&video_path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remove_recent_video(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_path: String,
) -> Result<(), String> {
    remove_recent_video_logic(state.inner().clone(), video_path).await
}

/// Core logic for getting settings, separated from Tauri wrapper for testability
pub async fn get_settings_logic(controller: Arc<Mutex<Controller>>) -> Result<Settings, String> {
    let ctrl = controller.lock().await;
    Ok(ctrl.settings.clone())
}

/// Load application settings from disk.
///
/// Returns the current settings or defaults if no settings file exists.
#[tauri::command]
pub async fn get_settings(state: State<'_, Arc<Mutex<Controller>>>) -> Result<Settings, String> {
    get_settings_logic(state.inner().clone()).await
}

/// Core logic for saving settings, separated from Tauri wrapper for testability
pub async fn save_settings_logic(
    controller: Arc<Mutex<Controller>>,
    settings: Settings,
) -> Result<(), String> {
    let mut ctrl = controller.lock().await;
    ctrl.update_settings(settings).map_err(|e| e.to_string())
}

/// Save application settings to disk.
///
/// Validates settings before saving (buffer values 0-60 seconds, clip_key single char).
/// Normalizes empty output_dir to None.
#[tauri::command]
pub async fn save_settings(
    state: State<'_, Arc<Mutex<Controller>>>,
    settings: Settings,
) -> Result<(), String> {
    save_settings_logic(state.inner().clone(), settings).await
}

/// Return all curated export presets.
pub fn get_export_presets_logic() -> Vec<ExportPresetInfo> {
    export_presets()
}

#[tauri::command]
pub async fn get_export_presets() -> Result<Vec<ExportPresetInfo>, String> {
    Ok(get_export_presets_logic())
}

/// Core logic for fetching all saved clips across all videos in history.
pub async fn get_all_clips_logic(controller: Arc<Mutex<Controller>>) -> Result<Vec<Clip>, String> {
    let saved_clips = {
        let ctrl = controller.lock().await;
        ctrl.store.get_all_clips().map_err(|e| e.to_string())?
    };
    Ok(inspect_saved_clips(&controller, saved_clips).await)
}

#[tauri::command]
pub async fn get_all_clips(state: State<'_, Arc<Mutex<Controller>>>) -> Result<Vec<Clip>, String> {
    get_all_clips_logic(state.inner().clone()).await
}

/// Core 3-phase logic for preparing a clip (from SQLite history by `clip_id`, or
/// an external video file by `external_path`) for Video Editor preview and export.
///
/// - Resolves `clip_id` authoritatively from SQLite.
/// - Probes metadata via `ffprobe` and converts non-web external clips for preview
///   (`GE4`) while preserving the original source path for export.
/// - Registers the preview file under an opaque `asset_id` on `VideoServer` (`GE9`).
pub async fn prepare_editor_clip_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    clip_id: Option<i64>,
    external_path: Option<String>,
) -> Result<PreparedEditorClip, String> {
    prepare_editor_clip_for_generation(
        controller,
        video_server,
        clip_id,
        external_path,
        None,
        CONVERSION_TIMEOUT,
    )
    .await
    .map_err(EditorClipPrepError::into_message)
}

async fn prepare_editor_clip_for_generation(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    clip_id: Option<i64>,
    external_path: Option<String>,
    draft_generation: Option<u64>,
    conversion_timeout: Duration,
) -> Result<PreparedEditorClip, EditorClipPrepError> {
    // Phase 1: Resolve authoritative path and clips cache dir under brief lock
    let (raw_path, clips_dir, generation) = {
        let ctrl = controller.lock().await;
        if draft_generation.is_some_and(|generation| generation != ctrl.editor_generation) {
            return Err(EditorClipPrepError::EditorClosed(
                "Editor closed while preparing clips".to_string(),
            ));
        }
        let path = match (clip_id, external_path) {
            (Some(id), _) => {
                let clip = ctrl
                    .store
                    .get_clip_by_id(id)
                    .map_err(|e| EditorClipPrepError::Infrastructure(e.to_string()))?
                    .ok_or_else(|| {
                        EditorClipPrepError::MissingOrInvalidClip(format!(
                            "Clip id={} not found in history",
                            id
                        ))
                    })?;
                PathBuf::from(clip.clip_path)
            }
            (None, Some(ext)) => {
                if ext.trim().is_empty() {
                    return Err(EditorClipPrepError::MissingOrInvalidClip(
                        "External video path cannot be empty".to_string(),
                    ));
                }
                PathBuf::from(ext)
            }
            (None, None) => {
                return Err(EditorClipPrepError::MissingOrInvalidClip(
                    "Either clip_id or external_path must be provided".to_string(),
                ));
            }
        };
        (path, ctrl.clips_dir.clone(), ctrl.editor_generation)
    }; // Controller lock dropped

    // Verify file accessibility without holding any locks
    let meta = tokio::fs::metadata(&raw_path).await.map_err(|e| {
        EditorClipPrepError::MissingOrInvalidClip(format!(
            "Clip file not accessible '{}': {}",
            raw_path.display(),
            e
        ))
    })?;
    if !meta.is_file() {
        return Err(EditorClipPrepError::MissingOrInvalidClip(format!(
            "Clip path is not a regular file: {}",
            raw_path.display()
        )));
    }

    let source_path = tokio::fs::canonicalize(&raw_path).await.unwrap_or(raw_path);
    let expected_cache_path = Converter::get_output_path(&source_path, &clips_dir).ok();

    // Register in-flight cache protection, per-path conversion lock, and
    // cancellable Phase 2 task under a single brief Controller lock so
    // `release_editor_assets()` can immediately abort FFmpeg and `cleanup.rs`
    // cannot delete the preview path mid-conversion.
    let (mut prep_task, mut prep_guard) = {
        let mut ctrl = controller.lock().await;
        if ctrl.editor_generation != generation {
            return Err(EditorClipPrepError::EditorClosed(
                "Editor closed while preparing clips".to_string(),
            ));
        }
        let path_lock = expected_cache_path
            .as_deref()
            .map(|p| ctrl.conversion_lock_for(p));
        let in_flight_path = expected_cache_path
            .as_deref()
            .map(|p| ctrl.track_in_flight_preview_path(p));

        let source_for_task = source_path.clone();
        let clips_dir_for_task = clips_dir.clone();
        let prep_task = AbortOnDrop::new(tokio::task::spawn(async move {
            let probe = Exporter::probe_media(&source_for_task)
                .await
                .map_err(classify_probe_error)?;
            if probe.duration + 1e-9 < MIN_CLIP_DURATION_SECS {
                return Err(EditorClipPrepError::MissingOrInvalidClip(
                    "Clip duration must be at least 0.1s".to_string(),
                ));
            }

            let can_play_directly = Converter::can_play_directly(&source_for_task)
                .await
                .map_err(classify_direct_play_error)?;
            let (preview_path, converted) = if can_play_directly {
                (source_for_task, false)
            } else {
                let _path_guard = match path_lock {
                    Some(ref lock) => Some(lock.lock().await),
                    None => None,
                };
                let (noop_tx, mut noop_rx) = mpsc::channel::<ConversionStatus>(32);
                let mut drain = AbortOnDrop::new(tokio::spawn(async move {
                    while noop_rx.recv().await.is_some() {}
                }));
                let converted =
                    Converter::convert_to_mp4(&source_for_task, &clips_dir_for_task, noop_tx)
                        .await
                        .map_err(classify_convert_error)?;
                let _ = (&mut drain.handle).await;
                (converted, true)
            };

            Ok::<_, EditorClipPrepError>((probe, preview_path, converted))
        }));

        let prep_id = ctrl.register_editor_prep_abort(prep_task.abort_handle());
        let prep_guard =
            EditorPrepGuard::new(Arc::clone(&controller), Some(prep_id), in_flight_path);
        (prep_task, prep_guard)
    }; // Controller lock dropped

    // Phase 2: Await probe/conversion bounded by `conversion_timeout`
    let (probe, preview_path, converted) =
        match tokio::time::timeout(conversion_timeout, &mut prep_task.handle).await {
            Ok(Ok(Ok(result))) => result,
            Ok(Ok(Err(err))) => {
                prep_guard.release_async().await;
                return Err(err);
            }
            Ok(Err(join_err)) => {
                prep_guard.release_async().await;
                if join_err.is_cancelled() {
                    return Err(EditorClipPrepError::EditorClosed(
                        "Editor closed while preparing clips".to_string(),
                    ));
                }
                return Err(EditorClipPrepError::Infrastructure(format!(
                    "Clip preparation panicked: {:?}",
                    join_err.into_panic()
                )));
            }
            Err(_) => {
                drop(prep_task);
                prep_guard.release_async().await;
                return Err(EditorClipPrepError::Infrastructure(
                    "Clip preview conversion timed out after 4 hours".to_string(),
                ));
            }
        };

    // Phase 3: Lock Controller -> VideoServer in strict hierarchy, register asset
    let mut ctrl = controller.lock().await;
    if ctrl.editor_generation != generation {
        prep_guard.release_with_locked(&mut ctrl);
        return Err(EditorClipPrepError::EditorClosed(
            "Editor closed while preparing clips".to_string(),
        ));
    }
    if !preview_path.is_file() {
        prep_guard.release_with_locked(&mut ctrl);
        let msg = format!(
            "Clip preview is no longer available: {}",
            preview_path.display()
        );
        return Err(if converted {
            EditorClipPrepError::Infrastructure(msg)
        } else {
            EditorClipPrepError::MissingOrInvalidClip(msg)
        });
    }
    let register_res = {
        let mut server = video_server.lock().await;
        server.register_asset(preview_path.clone())
    };
    let (asset_id, stream_url) = match register_res {
        Ok(res) => res,
        Err(e) => {
            prep_guard.release_with_locked(&mut ctrl);
            return Err(EditorClipPrepError::Infrastructure(e));
        }
    };

    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| source_path.to_string_lossy().to_string());

    let asset = RegisteredEditorAsset {
        asset_id: asset_id.clone(),
        clip_id,
        source_path: source_path.clone(),
        preview_path,
        stream_url: stream_url.clone(),
        probe: probe.clone(),
    };
    ctrl.registered_editor_assets
        .insert(asset_id.clone(), asset);
    // Transfer protection from `in_flight_preview_paths` to
    // `registered_editor_assets` atomically under the same Controller lock.
    prep_guard.release_with_locked(&mut ctrl);

    Ok(PreparedEditorClip {
        asset_id,
        clip_id,
        source_path: source_path.to_string_lossy().to_string(),
        file_name,
        stream_url,
        duration: probe.duration,
        width: probe.width,
        height: probe.height,
        sample_aspect_ratio: probe.sample_aspect_ratio,
        fps: probe.fps,
        has_audio: probe.has_audio,
        missing: false,
    })
}

#[tauri::command]
pub async fn prepare_editor_clip(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    clip_id: Option<i64>,
    external_path: Option<String>,
) -> Result<PreparedEditorClip, String> {
    prepare_editor_clip_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        clip_id,
        external_path,
    )
    .await
}

fn normalize_draft_key(
    source_video_path: Option<&str>,
    current_video: Option<&std::path::Path>,
) -> String {
    if let Some(raw) = source_video_path.filter(|s| !s.trim().is_empty()) {
        if raw.trim() == GLOBAL_DRAFT_KEY {
            return GLOBAL_DRAFT_KEY.to_string();
        }
        let path = PathBuf::from(raw);
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        return canonical.to_string_lossy().to_string();
    }
    if let Some(cur) = current_video {
        return cur.to_string_lossy().to_string();
    }
    GLOBAL_DRAFT_KEY.to_string()
}

/// Core logic for loading a persisted editor draft from SQLite, hydrating clips
/// and flagging any deleted/missing files (`GE5`).
pub async fn load_editor_draft_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    source_video_path: Option<String>,
) -> Result<Option<LoadedEditorDraft>, String> {
    let (draft_key, raw_draft, generation) = {
        let ctrl = controller.lock().await;
        let key = normalize_draft_key(source_video_path.as_deref(), ctrl.current_video.as_deref());
        let stored = ctrl
            .store
            .get_editor_draft(&key)
            .map_err(|e| e.to_string())?;
        (key, stored, ctrl.editor_generation)
    };

    let Some((draft_json, updated_at)) = raw_draft else {
        return Ok(None);
    };

    let draft: EditorDraft = match serde_json::from_str(&draft_json) {
        Ok(draft) => draft,
        Err(e) => {
            eprintln!(
                "[commands] Corrupt or incompatible editor draft for '{}': {}; resetting draft",
                draft_key, e
            );
            let ctrl = controller.lock().await;
            if let Err(del_err) = ctrl.store.delete_editor_draft(&draft_key) {
                eprintln!(
                    "[commands] Failed to delete corrupt editor draft '{}': {}",
                    draft_key, del_err
                );
            }
            return Ok(None);
        }
    };

    let mut hydrated_items = Vec::with_capacity(draft.items.len());
    for (idx, item) in draft.items.into_iter().enumerate() {
        let prepared = prepare_editor_clip_for_generation(
            controller.clone(),
            video_server.clone(),
            item.clip_id,
            item.clip_id.is_none().then(|| item.source_path.clone()),
            Some(generation),
            CONVERSION_TIMEOUT,
        )
        .await;
        if controller.lock().await.editor_generation != generation {
            return Err("Editor closed while loading draft".to_string());
        }

        match prepared {
            Ok(clip) => {
                let raw_end = if item.trim_end.is_finite() {
                    item.trim_end
                } else {
                    clip.duration
                };
                let raw_start = if item.trim_start.is_finite() {
                    item.trim_start
                } else {
                    0.0
                };
                let trim_end = raw_end.clamp(0.1_f64.min(clip.duration), clip.duration);
                let trim_start = raw_start.clamp(0.0, (trim_end - 0.1).max(0.0));
                hydrated_items.push(LoadedEditorDraftItem {
                    clip,
                    trim_start,
                    trim_end,
                });
            }
            Err(EditorClipPrepError::MissingOrInvalidClip(_)) => {
                let file_name = std::path::Path::new(&item.source_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| item.source_path.clone());
                let safe_start = if item.trim_start.is_finite() {
                    item.trim_start.max(0.0)
                } else {
                    0.0
                };
                let safe_end = if item.trim_end.is_finite() {
                    item.trim_end.max(safe_start)
                } else {
                    safe_start
                };
                let fallback_dur = (safe_end - safe_start).max(0.0);
                hydrated_items.push(LoadedEditorDraftItem {
                    clip: PreparedEditorClip {
                        asset_id: format!("missing_{}", idx),
                        clip_id: item.clip_id,
                        source_path: item.source_path,
                        file_name,
                        stream_url: String::new(),
                        duration: fallback_dur,
                        width: 0,
                        height: 0,
                        sample_aspect_ratio: None,
                        fps: 0.0,
                        has_audio: false,
                        missing: true,
                    },
                    trim_start: safe_start,
                    trim_end: safe_end,
                });
            }
            Err(EditorClipPrepError::EditorClosed(_)) => {
                return Err("Editor closed while loading draft".to_string());
            }
            Err(EditorClipPrepError::Infrastructure(msg)) => {
                return Err(msg);
            }
        }
    }

    let transition_secs = if draft.transition_secs.is_finite() {
        draft.transition_secs.clamp(0.0, MAX_TRANSITION_SECS)
    } else {
        0.0
    };

    Ok(Some(LoadedEditorDraft {
        source_video_path: draft_key,
        items: hydrated_items,
        preset_id: draft.preset_id,
        framing_mode: draft.framing_mode,
        transition_secs,
        updated_at: Some(updated_at),
    }))
}

#[tauri::command]
pub async fn load_editor_draft(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    source_video_path: Option<String>,
) -> Result<Option<LoadedEditorDraft>, String> {
    load_editor_draft_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        source_video_path,
    )
    .await
}

/// Core logic for saving an editor draft in SQLite.
pub async fn save_editor_draft_logic(
    controller: Arc<Mutex<Controller>>,
    mut draft: EditorDraft,
) -> Result<String, String> {
    validate_transition_secs(draft.transition_secs).map_err(|e| e.to_string())?;
    for (idx, item) in draft.items.iter().enumerate() {
        if !item.trim_start.is_finite() || item.trim_start < 0.0 {
            return Err(format!(
                "Draft clip #{} has invalid trim_start ({:?}): must be finite and non-negative",
                idx + 1,
                item.trim_start
            ));
        }
        if !item.trim_end.is_finite() || item.trim_end < 0.0 {
            return Err(format!(
                "Draft clip #{} has invalid trim_end ({:?}): must be finite and non-negative",
                idx + 1,
                item.trim_end
            ));
        }
    }
    let ctrl = controller.lock().await;
    let key = normalize_draft_key(
        Some(draft.source_video_path.as_str()),
        ctrl.current_video.as_deref(),
    );
    draft.source_video_path = key.clone();
    let json = serde_json::to_string(&draft)
        .map_err(|e| format!("Failed to serialize editor draft: {}", e))?;
    ctrl.store
        .save_editor_draft(&key, &json)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn save_editor_draft(
    state: State<'_, Arc<Mutex<Controller>>>,
    draft: EditorDraft,
) -> Result<String, String> {
    save_editor_draft_logic(state.inner().clone(), draft).await
}

/// Core 3-phase logic for exporting a highlight reel via FFmpeg.
///
/// 1. Brief lock: acquire `export_semaphore`, resolve authoritative asset paths,
///    and install the cancellation signal.
/// 2. No lock: validate paths/trims and run `Exporter::export` under `EXPORT_TIMEOUT`.
/// 3. Brief lock: clear the cancellation signal; RAII permit releases on exit.
pub async fn export_video_logic(
    controller: Arc<Mutex<Controller>>,
    request: ExportRequest,
    progress_tx: mpsc::Sender<ExportStatus>,
) -> Result<ExportResult, String> {
    export_video_logic_with_timeout(controller, request, progress_tx, EXPORT_TIMEOUT).await
}

async fn export_video_logic_with_timeout(
    controller: Arc<Mutex<Controller>>,
    request: ExportRequest,
    progress_tx: mpsc::Sender<ExportStatus>,
    export_timeout: Duration,
) -> Result<ExportResult, String> {
    export_video_logic_with_timeouts(
        controller,
        request,
        progress_tx,
        export_timeout,
        EXPORT_CANCEL_GRACE,
    )
    .await
}

async fn export_video_logic_with_timeouts(
    controller: Arc<Mutex<Controller>>,
    request: ExportRequest,
    progress_tx: mpsc::Sender<ExportStatus>,
    export_timeout: Duration,
    cancel_grace: Duration,
) -> Result<ExportResult, String> {
    if request.clips.is_empty() {
        return Err("Cannot export an empty timeline — add at least one clip".to_string());
    }
    if request.output_path.trim().is_empty() {
        return Err("Export output path cannot be empty".to_string());
    }
    let output_path = PathBuf::from(&request.output_path);
    let (cancel_tx, cancel_rx) = watch::channel(false);

    // Phase 1: Acquire export semaphore and resolve authoritative clip paths
    let (_permit, resolved_clips, active_source_video) = {
        let mut ctrl = controller.lock().await;
        if ctrl.is_shutting_down {
            return Err("Cannot export while the application is closing".to_string());
        }
        if ctrl.is_recording_voiceover() {
            return Err("Cannot export while recording a voiceover".to_string());
        }
        let permit = Arc::clone(&ctrl.export_semaphore)
            .try_acquire_owned()
            .map_err(|_| "Export already in progress".to_string())?;

        let mut resolved = Vec::with_capacity(request.clips.len());
        for (idx, spec) in request.clips.iter().enumerate() {
            if spec.asset_id.starts_with("missing_") {
                return Err(format!(
                    "Timeline clip #{} is missing from disk — remove missing clips before exporting",
                    idx + 1
                ));
            }
            let asset = ctrl
                .registered_editor_assets
                .get(&spec.asset_id)
                .ok_or_else(|| {
                    format!(
                        "Timeline clip #{} is not a registered editor asset (reload editor and try again)",
                        idx + 1
                    )
                })?;
            resolved.push(ResolvedTimelineClip {
                source_path: asset.source_path.clone(),
                trim_start: spec.trim_start,
                trim_end: spec.trim_end,
                probe: asset.probe.clone(),
            });
        }

        let active_source = ctrl.current_video.clone();

        ctrl.active_export_cancel = Some(cancel_tx.clone());
        (permit, resolved, active_source)
    }; // Controller lock dropped; `_permit` stays held through Phase 2 & 3

    // Phase 2: Spawn export without holding Controller mutex
    let status_tx = progress_tx.clone();
    let mut export_task = AbortOnDrop::new(tokio::task::spawn({
        let output_path = output_path.clone();
        let preset_id = request.preset_id;
        let framing_mode = request.framing_mode;
        let transition_secs = request.transition_secs;
        async move {
            let mut control = ExportControl {
                progress: progress_tx,
                cancel: cancel_rx,
            };
            Exporter::export(
                &resolved_clips,
                preset_id,
                framing_mode,
                transition_secs,
                &output_path,
                active_source_video.as_deref(),
                &mut control,
            )
            .await
        }
    }));

    let result = match tokio::time::timeout(export_timeout, &mut export_task.handle).await {
        Ok(Ok(Err(AppError::ExportCancelled))) => {
            let _ = status_tx.send(ExportStatus::Cancelled).await;
            Err(AppError::ExportCancelled.to_string())
        }
        Ok(Ok(result)) => result.map_err(|e| e.to_string()),
        Ok(Err(join_err)) => {
            if join_err.is_cancelled() {
                let _ = status_tx.send(ExportStatus::Cancelled).await;
                Err("Export cancelled".to_string())
            } else {
                let msg = format!("Export task panicked: {:?}", join_err.into_panic());
                let _ = status_tx.send(ExportStatus::Failed(msg.clone())).await;
                Err(msg)
            }
        }
        Err(_) => {
            let _ = cancel_tx.send(true);
            match tokio::time::timeout(cancel_grace, &mut export_task.handle).await {
                Ok(Ok(Ok(res))) => Ok(res),
                grace_outcome => {
                    if grace_outcome.is_err() {
                        // Graceful cancel did not exit in time; drop `AbortOnDrop`
                        // to abort the task and release `_permit`.
                        drop(export_task);
                    }
                    let msg = "Export timed out after 4 hours".to_string();
                    let _ = status_tx.send(ExportStatus::Failed(msg.clone())).await;
                    Err(msg)
                }
            }
        }
    };
    drop(status_tx);

    // Phase 3: Clear cancellation state before releasing the permit.
    {
        let mut ctrl = controller.lock().await;
        ctrl.active_export_cancel = None;
    }

    result
}

#[tauri::command]
pub async fn export_video(
    app: tauri::AppHandle,
    state: State<'_, Arc<Mutex<Controller>>>,
    request: ExportRequest,
) -> Result<ExportResult, String> {
    let (progress_tx, mut progress_rx) = mpsc::channel::<ExportStatus>(100);

    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(status) = progress_rx.recv().await {
            match status {
                ExportStatus::Started { total_duration } => {
                    let _ = app_clone.emit("export-started", total_duration);
                }
                ExportStatus::Progress(percent) => {
                    let _ = app_clone.emit("export-progress", percent);
                }
                ExportStatus::Completed(result) => {
                    let _ = app_clone.emit("export-completed", result);
                }
                ExportStatus::Failed(error) => {
                    let _ = app_clone.emit("export-failed", error);
                }
                ExportStatus::Cancelled => {
                    let _ = app_clone.emit("export-cancelled", ());
                }
            }
        }
    });

    let result = export_video_logic(state.inner().clone(), request, progress_tx).await;

    if let Err(e) = forwarder.await {
        eprintln!("[commands] Export event forwarder task panicked: {}", e);
    }

    result
}

/// Cancel an in-flight export if one is running.
pub async fn cancel_export_logic(controller: Arc<Mutex<Controller>>) -> Result<bool, String> {
    let mut ctrl = controller.lock().await;
    Ok(ctrl
        .active_export_cancel
        .take()
        .is_some_and(|signal| signal.send(true).is_ok()))
}

#[tauri::command]
pub async fn cancel_export(state: State<'_, Arc<Mutex<Controller>>>) -> Result<bool, String> {
    cancel_export_logic(state.inner().clone()).await
}

/// Release registered Video Editor preview assets when closing the editor so
/// unused converted preview files are no longer pinned against cache cleanup.
/// Also cancels and deterministically drains any in-flight voiceover session
/// (`Starting`, `Recording`, or `Stopping`) off-lock before returning.
pub async fn release_editor_assets_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
) -> Result<(), String> {
    enum VoiceoverDrain {
        None,
        CancelHandle {
            session_id: u64,
            handle: VoiceoverRecorderHandle,
        },
        AwaitPermit(Arc<tokio::sync::Semaphore>),
    }

    let (drain, clear_res) = {
        let mut ctrl = controller.lock().await;
        if ctrl.is_exporting() {
            return Err("Cannot release editor assets while export is in progress".to_string());
        }
        ctrl.release_editor_assets();
        let drain = match ctrl.active_voiceover.as_mut() {
            None => VoiceoverDrain::None,
            Some(session) => {
                session.cancel_flag.store(true, Ordering::Release);
                match std::mem::replace(&mut session.state, VoiceoverSessionState::Stopping) {
                    VoiceoverSessionState::Recording { handle } => VoiceoverDrain::CancelHandle {
                        session_id: session.session_id,
                        handle,
                    },
                    VoiceoverSessionState::Starting => {
                        session.state = VoiceoverSessionState::Starting;
                        VoiceoverDrain::AwaitPermit(Arc::clone(&ctrl.voiceover_semaphore))
                    }
                    VoiceoverSessionState::Stopping => {
                        VoiceoverDrain::AwaitPermit(Arc::clone(&ctrl.voiceover_semaphore))
                    }
                }
            }
        };
        let clear_res = {
            let mut server = video_server.lock().await;
            server.clear_assets()
        };
        (drain, clear_res)
    };

    match drain {
        VoiceoverDrain::None => {}
        VoiceoverDrain::CancelHandle { session_id, handle } => {
            let _ = spawn_cancel_voiceover_handle(controller, session_id, handle).await;
        }
        VoiceoverDrain::AwaitPermit(semaphore) => {
            let _ = semaphore.acquire_owned().await;
        }
    }

    clear_res
}

#[tauri::command]
pub async fn release_editor_assets(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
) -> Result<(), String> {
    release_editor_assets_logic(state.inner().clone(), video_server.inner().clone()).await
}

// ---------------------------------------------------------------------------
// Pro NLE Core Commands (Audio, Image, Media Cache, Projects, Export)
// ---------------------------------------------------------------------------

/// Core 3-phase logic for preparing an external audio file for NLE preview and export (`GE4`, `GE6`).
pub async fn prepare_editor_audio_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    external_path: String,
) -> Result<PreparedAudioAsset, String> {
    prepare_editor_audio_for_generation(
        controller,
        video_server,
        external_path,
        None,
        CONVERSION_TIMEOUT,
    )
    .await
    .map_err(EditorClipPrepError::into_message)
}

async fn prepare_editor_audio_for_generation(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    external_path: String,
    draft_generation: Option<u64>,
    conversion_timeout: Duration,
) -> Result<PreparedAudioAsset, EditorClipPrepError> {
    if external_path.trim().is_empty() {
        return Err(EditorClipPrepError::MissingOrInvalidClip(
            "Audio file path cannot be empty".to_string(),
        ));
    }

    let (raw_path, clips_dir, generation) = {
        let ctrl = controller.lock().await;
        if draft_generation.is_some_and(|g| g != ctrl.editor_generation) {
            return Err(EditorClipPrepError::EditorClosed(
                "Editor closed while preparing audio".to_string(),
            ));
        }
        (
            PathBuf::from(&external_path),
            ctrl.clips_dir.clone(),
            ctrl.editor_generation,
        )
    };

    let meta = tokio::fs::metadata(&raw_path).await.map_err(|e| {
        EditorClipPrepError::MissingOrInvalidClip(format!(
            "Audio file not accessible '{}': {}",
            raw_path.display(),
            e
        ))
    })?;
    if !meta.is_file() {
        return Err(EditorClipPrepError::MissingOrInvalidClip(format!(
            "Audio path is not a regular file: {}",
            raw_path.display()
        )));
    }

    let source_path = tokio::fs::canonicalize(&raw_path).await.unwrap_or(raw_path);
    let expected_cache_path = media_cache::audio_preview_cache_path(&clips_dir, &source_path).ok();

    let (mut prep_task, mut prep_guard) = {
        let mut ctrl = controller.lock().await;
        if ctrl.editor_generation != generation {
            return Err(EditorClipPrepError::EditorClosed(
                "Editor closed while preparing audio".to_string(),
            ));
        }
        let path_lock = expected_cache_path
            .as_deref()
            .map(|p| ctrl.conversion_lock_for(p));
        let in_flight_path = expected_cache_path
            .as_deref()
            .map(|p| ctrl.track_in_flight_preview_path(p));

        let source_for_task = source_path.clone();
        let cache_for_task = expected_cache_path.clone();
        let prep_task = AbortOnDrop::new(tokio::task::spawn(async move {
            let probe = Exporter::probe_audio(&source_for_task)
                .await
                .map_err(classify_probe_error)?;
            if probe.duration + 1e-9 < MIN_CLIP_DURATION_SECS {
                return Err(EditorClipPrepError::MissingOrInvalidClip(
                    "Audio duration must be at least 0.1s".to_string(),
                ));
            }
            let preview_path = if media_cache::can_play_audio_directly(
                &source_for_task,
                probe.audio_codec.as_deref(),
            ) {
                source_for_task
            } else {
                let cache_path = cache_for_task.ok_or_else(|| {
                    EditorClipPrepError::Infrastructure(
                        "Failed to compute audio preview cache path".to_string(),
                    )
                })?;
                let _path_guard = match path_lock {
                    Some(ref lock) => Some(lock.lock().await),
                    None => None,
                };
                media_cache::ensure_audio_preview(
                    &source_for_task,
                    probe.audio_codec.as_deref(),
                    &cache_path,
                )
                .await
                .map_err(classify_convert_error)?
            };
            Ok::<_, EditorClipPrepError>((probe, preview_path))
        }));

        let prep_id = ctrl.register_editor_prep_abort(prep_task.abort_handle());
        let prep_guard =
            EditorPrepGuard::new(Arc::clone(&controller), Some(prep_id), in_flight_path);
        (prep_task, prep_guard)
    };

    let (probe, preview_path) =
        match tokio::time::timeout(conversion_timeout, &mut prep_task.handle).await {
            Ok(Ok(Ok(result))) => result,
            Ok(Ok(Err(err))) => {
                prep_guard.release_async().await;
                return Err(err);
            }
            Ok(Err(join_err)) => {
                prep_guard.release_async().await;
                if join_err.is_cancelled() {
                    return Err(EditorClipPrepError::EditorClosed(
                        "Editor closed while preparing audio".to_string(),
                    ));
                }
                return Err(EditorClipPrepError::Infrastructure(format!(
                    "Audio preparation panicked: {:?}",
                    join_err.into_panic()
                )));
            }
            Err(_) => {
                drop(prep_task);
                prep_guard.release_async().await;
                return Err(EditorClipPrepError::Infrastructure(
                    "Audio preview conversion timed out".to_string(),
                ));
            }
        };

    // Phase 3: Lock Controller -> VideoServer in strict hierarchy.
    let mut ctrl = controller.lock().await;
    if ctrl.editor_generation != generation {
        prep_guard.release_with_locked(&mut ctrl);
        return Err(EditorClipPrepError::EditorClosed(
            "Editor closed while preparing audio".to_string(),
        ));
    }
    let register_res = {
        let mut server = video_server.lock().await;
        server.register_asset(preview_path.clone())
    };
    let (asset_id, stream_url) = match register_res {
        Ok(res) => res,
        Err(e) => {
            prep_guard.release_with_locked(&mut ctrl);
            return Err(EditorClipPrepError::Infrastructure(e));
        }
    };

    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| source_path.to_string_lossy().to_string());

    ctrl.registered_audio_assets.insert(
        asset_id.clone(),
        RegisteredAudioAsset {
            asset_id: asset_id.clone(),
            source_path: source_path.clone(),
            preview_path,
            stream_url: stream_url.clone(),
            probe: probe.clone(),
        },
    );
    prep_guard.release_with_locked(&mut ctrl);

    Ok(PreparedAudioAsset {
        asset_id,
        source_path: source_path.to_string_lossy().to_string(),
        file_name,
        stream_url,
        duration: probe.duration,
        sample_rate: probe.sample_rate,
        channels: probe.channels,
        missing: false,
    })
}

#[tauri::command]
pub async fn prepare_editor_audio(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    external_path: String,
) -> Result<PreparedAudioAsset, String> {
    prepare_editor_audio_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        external_path,
    )
    .await
}

/// Core 3-phase logic for preparing an external image/logo overlay file (`GE5`).
pub async fn prepare_editor_image_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    external_path: String,
) -> Result<PreparedImageAsset, String> {
    prepare_editor_image_for_generation(controller, video_server, external_path, None)
        .await
        .map_err(EditorClipPrepError::into_message)
}

async fn prepare_editor_image_for_generation(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    external_path: String,
    draft_generation: Option<u64>,
) -> Result<PreparedImageAsset, EditorClipPrepError> {
    if external_path.trim().is_empty() {
        return Err(EditorClipPrepError::MissingOrInvalidClip(
            "Image file path cannot be empty".to_string(),
        ));
    }

    let (raw_path, generation) = {
        let ctrl = controller.lock().await;
        if draft_generation.is_some_and(|g| g != ctrl.editor_generation) {
            return Err(EditorClipPrepError::EditorClosed(
                "Editor closed while preparing image".to_string(),
            ));
        }
        (PathBuf::from(&external_path), ctrl.editor_generation)
    };

    let meta = tokio::fs::metadata(&raw_path).await.map_err(|e| {
        EditorClipPrepError::MissingOrInvalidClip(format!(
            "Image file not accessible '{}': {}",
            raw_path.display(),
            e
        ))
    })?;
    if !meta.is_file() {
        return Err(EditorClipPrepError::MissingOrInvalidClip(format!(
            "Image path is not a regular file: {}",
            raw_path.display()
        )));
    }

    let source_path = tokio::fs::canonicalize(&raw_path).await.unwrap_or(raw_path);
    let probe = Exporter::probe_image(&source_path)
        .await
        .map_err(classify_probe_error)?;

    // Phase 3: Lock Controller -> VideoServer in strict hierarchy.
    let mut ctrl = controller.lock().await;
    if ctrl.editor_generation != generation {
        return Err(EditorClipPrepError::EditorClosed(
            "Editor closed while preparing image".to_string(),
        ));
    }
    let (asset_id, stream_url) = {
        let mut server = video_server.lock().await;
        server
            .register_asset(source_path.clone())
            .map_err(EditorClipPrepError::Infrastructure)?
    };

    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| source_path.to_string_lossy().to_string());

    ctrl.registered_image_assets.insert(
        asset_id.clone(),
        RegisteredImageAsset {
            asset_id: asset_id.clone(),
            source_path: source_path.clone(),
            stream_url: stream_url.clone(),
            probe: probe.clone(),
        },
    );

    Ok(PreparedImageAsset {
        asset_id,
        source_path: source_path.to_string_lossy().to_string(),
        file_name,
        stream_url,
        width: probe.width,
        height: probe.height,
        missing: false,
    })
}

#[tauri::command]
pub async fn prepare_editor_image(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    external_path: String,
) -> Result<PreparedImageAsset, String> {
    prepare_editor_image_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        external_path,
    )
    .await
}

/// Core 3-phase logic for generating/caching a clip filmstrip thumbnail strip (`GE6`).
pub async fn get_clip_thumbnails_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    asset_id: String,
    count: Option<u32>,
) -> Result<ClipThumbnailStrip, String> {
    let req_count = count
        .unwrap_or(media_cache::DEFAULT_THUMBNAIL_COUNT)
        .clamp(1, media_cache::MAX_THUMBNAIL_COUNT);

    // Phase 1: Resolve registered video asset and register per-key lock + cleanup protection.
    let (generation, cache_path, mut thumb_task, mut prep_guard) = {
        let mut ctrl = controller.lock().await;
        let asset = ctrl
            .registered_editor_assets
            .get(&asset_id)
            .cloned()
            .ok_or_else(|| format!("Video asset '{}' is not registered", asset_id))?;
        let generation = ctrl.editor_generation;
        let cache_path =
            media_cache::thumbnail_cache_path(&ctrl.clips_dir, &asset.source_path, req_count)
                .map_err(|e| e.to_string())?;
        let path_lock = ctrl.conversion_lock_for(&cache_path);
        let in_flight = ctrl.track_in_flight_preview_path(&cache_path);
        let semaphore = Arc::clone(&ctrl.media_analysis_semaphore);

        let cache_for_task = cache_path.clone();
        let thumb_task = AbortOnDrop::new(tokio::task::spawn(async move {
            let _permit = semaphore
                .acquire_owned()
                .await
                .map_err(|_| "Media analysis semaphore closed".to_string())?;
            let _key_guard = path_lock.lock().await;
            let (display_width, display_height) =
                crate::editor::model::resolve_target_dimensions_with_sar(
                    ExportPresetId::DesktopOriginal,
                    asset.probe.width,
                    asset.probe.height,
                    asset.probe.sample_aspect_ratio,
                )
                .map_err(|e| e.to_string())?;
            media_cache::generate_thumbnail_strip(
                &asset.source_path,
                asset.probe.duration,
                display_width,
                display_height,
                req_count,
                &cache_for_task,
            )
            .await
            .map_err(|e| e.to_string())
        }));

        let prep_id = ctrl.register_editor_prep_abort(thumb_task.abort_handle());
        let prep_guard =
            EditorPrepGuard::new(Arc::clone(&controller), Some(prep_id), Some(in_flight));
        (generation, cache_path, thumb_task, prep_guard)
    };

    // Phase 2: Await FFmpeg thumbnail generation without holding Controller mutex.
    let (actual_count, tile_width, tile_height) = match (&mut thumb_task.handle).await {
        Ok(Ok(dims)) => dims,
        Ok(Err(err)) => {
            prep_guard.release_async().await;
            return Err(err);
        }
        Err(join_err) => {
            prep_guard.release_async().await;
            if join_err.is_cancelled() {
                return Err("Editor closed while generating thumbnails".to_string());
            }
            return Err(format!(
                "Thumbnail task panicked: {:?}",
                join_err.into_panic()
            ));
        }
    };

    // Phase 3: Register thumbnail strip on VideoServer and transfer cleanup protection.
    let mut ctrl = controller.lock().await;
    if ctrl.editor_generation != generation {
        prep_guard.release_with_locked(&mut ctrl);
        return Err("Editor closed while generating thumbnails".to_string());
    }
    let register_res = {
        let mut server = video_server.lock().await;
        server.register_asset(cache_path.clone())
    };
    let (thumb_asset_id, stream_url) = match register_res {
        Ok(res) => res,
        Err(e) => {
            prep_guard.release_with_locked(&mut ctrl);
            return Err(e);
        }
    };

    ctrl.registered_thumbnail_assets.insert(
        thumb_asset_id.clone(),
        RegisteredThumbnailAsset {
            asset_id: thumb_asset_id,
            cache_path,
            stream_url: stream_url.clone(),
        },
    );
    prep_guard.release_with_locked(&mut ctrl);

    Ok(ClipThumbnailStrip {
        asset_id,
        stream_url,
        count: actual_count,
        tile_width,
        tile_height,
    })
}

#[tauri::command]
pub async fn get_clip_thumbnails(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    asset_id: String,
    count: Option<u32>,
) -> Result<ClipThumbnailStrip, String> {
    get_clip_thumbnails_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        asset_id,
        count,
    )
    .await
}

/// Core 3-phase logic for generating/caching normalized audio waveform peaks (`GE6`).
pub async fn get_audio_waveform_logic(
    controller: Arc<Mutex<Controller>>,
    asset_id: String,
    bins: Option<u32>,
) -> Result<AudioWaveformData, String> {
    let req_bins = bins.unwrap_or(media_cache::DEFAULT_WAVEFORM_BINS).clamp(
        media_cache::MIN_WAVEFORM_BINS,
        media_cache::MAX_WAVEFORM_BINS,
    );

    let (generation, duration, mut wave_task, mut prep_guard) = {
        let mut ctrl = controller.lock().await;
        let (source_path, duration, has_audio) =
            if let Some(video) = ctrl.registered_editor_assets.get(&asset_id) {
                (
                    video.source_path.clone(),
                    video.probe.duration,
                    video.probe.has_audio,
                )
            } else if let Some(audio) = ctrl.registered_audio_assets.get(&asset_id) {
                (audio.source_path.clone(), audio.probe.duration, true)
            } else {
                return Err(format!("Media asset '{}' is not registered", asset_id));
            };

        let generation = ctrl.editor_generation;
        let cache_path = media_cache::waveform_cache_path(&ctrl.clips_dir, &source_path, req_bins)
            .map_err(|e| e.to_string())?;
        let path_lock = ctrl.conversion_lock_for(&cache_path);
        let in_flight = ctrl.track_in_flight_preview_path(&cache_path);
        let semaphore = Arc::clone(&ctrl.media_analysis_semaphore);

        let cache_for_task = cache_path.clone();
        let wave_task = AbortOnDrop::new(tokio::task::spawn(async move {
            let _permit = semaphore
                .acquire_owned()
                .await
                .map_err(|_| "Media analysis semaphore closed".to_string())?;
            let _key_guard = path_lock.lock().await;
            media_cache::generate_waveform_peaks(
                &source_path,
                duration,
                has_audio,
                req_bins,
                &cache_for_task,
            )
            .await
            .map_err(|e| e.to_string())
        }));

        let prep_id = ctrl.register_editor_prep_abort(wave_task.abort_handle());
        let prep_guard =
            EditorPrepGuard::new(Arc::clone(&controller), Some(prep_id), Some(in_flight));
        (generation, duration, wave_task, prep_guard)
    };

    let peaks = match (&mut wave_task.handle).await {
        Ok(Ok(peaks)) => peaks,
        Ok(Err(err)) => {
            prep_guard.release_async().await;
            return Err(err);
        }
        Err(join_err) => {
            prep_guard.release_async().await;
            if join_err.is_cancelled() {
                return Err("Editor closed while extracting waveform".to_string());
            }
            return Err(format!(
                "Waveform task panicked: {:?}",
                join_err.into_panic()
            ));
        }
    };

    let mut ctrl = controller.lock().await;
    prep_guard.release_with_locked(&mut ctrl);
    if ctrl.editor_generation != generation {
        return Err("Editor closed while extracting waveform".to_string());
    }

    Ok(AudioWaveformData {
        asset_id,
        peaks,
        duration,
    })
}

#[tauri::command]
pub async fn get_audio_waveform(
    state: State<'_, Arc<Mutex<Controller>>>,
    asset_id: String,
    bins: Option<u32>,
) -> Result<AudioWaveformData, String> {
    get_audio_waveform_logic(state.inner().clone(), asset_id, bins).await
}

fn normalize_project_source_path(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed == GLOBAL_DRAFT_KEY {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    Some(canonical.to_string_lossy().to_string())
}

/// List saved v2 editor projects, optionally filtered by `source_video_path` (`GE7`).
pub async fn list_editor_projects_logic(
    controller: Arc<Mutex<Controller>>,
    source_video_path: Option<String>,
) -> Result<Vec<EditorProjectSummary>, String> {
    let norm_src = normalize_project_source_path(source_video_path.as_deref());
    let ctrl = controller.lock().await;
    let rows = ctrl
        .store
        .list_editor_projects(norm_src.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(summarize_project_row).collect())
}

#[tauri::command]
pub async fn list_editor_projects(
    state: State<'_, Arc<Mutex<Controller>>>,
    source_video_path: Option<String>,
) -> Result<Vec<EditorProjectSummary>, String> {
    list_editor_projects_logic(state.inner().clone(), source_video_path).await
}

/// Load a v2 editor project (by `project_id` or latest for `source_video_path`),
/// auto-migrating any legacy v1 `editor_drafts` row if no v2 project exists yet,
/// and hydrating video, audio, and image assets independently (`GE7`).
pub async fn load_editor_project_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    project_id: Option<String>,
    source_video_path: Option<String>,
) -> Result<Option<LoadedEditorProject>, String> {
    let (project, generation) = {
        let ctrl = controller.lock().await;
        let generation = ctrl.editor_generation;
        let norm_source =
            normalize_project_source_path(source_video_path.as_deref()).or_else(|| {
                ctrl.current_video
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
            });

        let parsed_project = if let Some(ref pid) = project_id {
            match ctrl
                .store
                .get_editor_project(pid)
                .map_err(|e| e.to_string())?
            {
                Some(row) => match serde_json::from_str::<EditorProject>(&row.project_json) {
                    Ok(mut parsed) => {
                        parsed.id = row.id;
                        parsed.name = row.name;
                        parsed.source_video_path = row.source_video_path;
                        parsed.created_at = Some(row.created_at);
                        parsed.updated_at = Some(row.updated_at);
                        Some(parsed)
                    }
                    Err(e) => {
                        eprintln!(
                            "[commands] Corrupt or incompatible editor project '{}': {}; removing corrupt entry",
                            row.id, e
                        );
                        if let Err(del_err) = ctrl.store.delete_editor_project(&row.id) {
                            eprintln!(
                                "[commands] Failed to delete corrupt editor project '{}': {}",
                                row.id, del_err
                            );
                        }
                        None
                    }
                },
                None => None,
            }
        } else {
            let mut found: Option<EditorProject> = None;
            while let Some(row) = match norm_source.as_deref() {
                Some(src) => ctrl
                    .store
                    .get_latest_editor_project_for_source(Some(src))
                    .map_err(|e| e.to_string())?,
                None => ctrl
                    .store
                    .get_latest_editor_project()
                    .map_err(|e| e.to_string())?,
            } {
                match serde_json::from_str::<EditorProject>(&row.project_json) {
                    Ok(mut parsed) => {
                        parsed.id = row.id;
                        parsed.name = row.name;
                        parsed.source_video_path = row.source_video_path;
                        parsed.created_at = Some(row.created_at);
                        parsed.updated_at = Some(row.updated_at);
                        found = Some(parsed);
                        break;
                    }
                    Err(e) => {
                        eprintln!(
                            "[commands] Corrupt or incompatible editor project '{}': {}; removing corrupt entry",
                            row.id, e
                        );
                        ctrl.store
                            .delete_editor_project(&row.id)
                            .map_err(|del_err| {
                                format!(
                                    "Corrupt editor project '{}' could not be removed: {}",
                                    row.id, del_err
                                )
                            })?;
                    }
                }
            }
            found
        };

        if let Some(parsed) = parsed_project {
            (Some(parsed), generation)
        } else if project_id.is_none() {
            // Auto-migrate legacy v1 `editor_drafts` row on load (`GE7`).
            let draft_key =
                normalize_draft_key(source_video_path.as_deref(), ctrl.current_video.as_deref());
            if let Some((draft_json, updated_at)) = ctrl
                .store
                .get_editor_draft(&draft_key)
                .map_err(|e| e.to_string())?
            {
                match serde_json::from_str::<EditorDraft>(&draft_json) {
                    Ok(mut v1_draft) => {
                        v1_draft.updated_at = Some(updated_at);
                        let project_name = norm_source
                            .as_deref()
                            .and_then(|s| std::path::Path::new(s).file_stem())
                            .and_then(|s| s.to_str())
                            .map(|s| format!("{s} Highlights"))
                            .unwrap_or_else(|| "Highlight Project".to_string());
                        let migrated_id = format!(
                            "migrated_{}",
                            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
                        );
                        let mut migrated = EditorProject::from_v1_draft(
                            migrated_id.clone(),
                            project_name.clone(),
                            &v1_draft,
                        );
                        migrated.source_video_path = norm_source.clone();
                        let json = serde_json::to_string(&migrated)
                            .map_err(|e| format!("Failed to serialize migrated project: {}", e))?;
                        let (created_at, saved_at) = ctrl
                            .store
                            .save_editor_project(
                                &migrated.id,
                                &migrated.name,
                                migrated.source_video_path.as_deref(),
                                &json,
                            )
                            .map_err(|e| e.to_string())?;
                        migrated.created_at = Some(created_at);
                        migrated.updated_at = Some(saved_at);
                        (Some(migrated), generation)
                    }
                    Err(e) => {
                        eprintln!(
                            "[commands] Skipping corrupt v1 draft during migration for '{}': {}",
                            draft_key, e
                        );
                        (None, generation)
                    }
                }
            } else {
                (None, generation)
            }
        } else {
            (None, generation)
        }
    };

    let Some(project) = project else {
        return Ok(None);
    };

    // Hydrate video clips independently (`GE7`).
    let mut loaded_clips = Vec::with_capacity(project.clips.len());
    for (idx, item) in project.clips.into_iter().enumerate() {
        let prepared = prepare_editor_clip_for_generation(
            controller.clone(),
            video_server.clone(),
            item.clip_id,
            item.clip_id.is_none().then(|| item.source_path.clone()),
            Some(generation),
            CONVERSION_TIMEOUT,
        )
        .await;
        if controller.lock().await.editor_generation != generation {
            return Err("Editor closed while loading project".to_string());
        }

        match prepared {
            Ok(clip) => {
                let raw_end = if item.trim_end.is_finite() {
                    item.trim_end
                } else {
                    clip.duration
                };
                let raw_start = if item.trim_start.is_finite() {
                    item.trim_start
                } else {
                    0.0
                };
                let trim_end = raw_end.clamp(0.1_f64.min(clip.duration), clip.duration);
                let trim_start = raw_start.clamp(0.0, (trim_end - 0.1).max(0.0));
                loaded_clips.push(LoadedEditorProjectClip {
                    id: item.id,
                    clip,
                    trim_start,
                    trim_end,
                    speed: item.speed,
                    volume: item.volume,
                    muted: item.muted,
                    audio_fade_in: item.audio_fade_in,
                    audio_fade_out: item.audio_fade_out,
                    rotation: item.rotation,
                    flip_h: item.flip_h,
                    flip_v: item.flip_v,
                    crop: item.crop,
                    color: item.color,
                });
            }
            Err(EditorClipPrepError::MissingOrInvalidClip(_)) => {
                let file_name = std::path::Path::new(&item.source_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| item.source_path.clone());
                let safe_start = if item.trim_start.is_finite() {
                    item.trim_start.max(0.0)
                } else {
                    0.0
                };
                let safe_end = if item.trim_end.is_finite() {
                    item.trim_end.max(safe_start)
                } else {
                    safe_start
                };
                loaded_clips.push(LoadedEditorProjectClip {
                    id: item.id,
                    clip: PreparedEditorClip {
                        asset_id: format!("missing_clip_{idx}"),
                        clip_id: item.clip_id,
                        source_path: item.source_path,
                        file_name,
                        stream_url: String::new(),
                        duration: (safe_end - safe_start).max(0.0),
                        width: 0,
                        height: 0,
                        sample_aspect_ratio: None,
                        fps: 0.0,
                        has_audio: false,
                        missing: true,
                    },
                    trim_start: safe_start,
                    trim_end: safe_end,
                    speed: item.speed,
                    volume: item.volume,
                    muted: item.muted,
                    audio_fade_in: item.audio_fade_in,
                    audio_fade_out: item.audio_fade_out,
                    rotation: item.rotation,
                    flip_h: item.flip_h,
                    flip_v: item.flip_v,
                    crop: item.crop,
                    color: item.color,
                });
            }
            Err(EditorClipPrepError::EditorClosed(_)) => {
                return Err("Editor closed while loading project".to_string());
            }
            Err(EditorClipPrepError::Infrastructure(msg)) => {
                return Err(msg);
            }
        }
    }

    // Hydrate external audio clips independently (`GE7`).
    let mut loaded_audio = Vec::with_capacity(project.audio_clips.len());
    for (idx, item) in project.audio_clips.into_iter().enumerate() {
        let prepared = prepare_editor_audio_for_generation(
            controller.clone(),
            video_server.clone(),
            item.source_path.clone(),
            Some(generation),
            CONVERSION_TIMEOUT,
        )
        .await;
        if controller.lock().await.editor_generation != generation {
            return Err("Editor closed while loading project".to_string());
        }

        match prepared {
            Ok(audio) => {
                let raw_end = if item.trim_end.is_finite() {
                    item.trim_end
                } else {
                    audio.duration
                };
                let raw_start = if item.trim_start.is_finite() {
                    item.trim_start
                } else {
                    0.0
                };
                let trim_end = raw_end.clamp(0.1_f64.min(audio.duration), audio.duration);
                let trim_start = raw_start.clamp(0.0, (trim_end - 0.1).max(0.0));
                loaded_audio.push(LoadedEditorProjectAudio {
                    id: item.id,
                    audio,
                    track_index: item.track_index,
                    timeline_offset: item.timeline_offset.max(0.0),
                    trim_start,
                    trim_end,
                    volume: item.volume,
                    muted: item.muted,
                    fade_in: item.fade_in,
                    fade_out: item.fade_out,
                    duck_under_video: item.duck_under_video,
                });
            }
            Err(EditorClipPrepError::MissingOrInvalidClip(_)) => {
                let file_name = std::path::Path::new(&item.source_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| item.source_path.clone());
                let safe_start = if item.trim_start.is_finite() {
                    item.trim_start.max(0.0)
                } else {
                    0.0
                };
                let safe_end = if item.trim_end.is_finite() {
                    item.trim_end.max(safe_start)
                } else {
                    safe_start
                };
                loaded_audio.push(LoadedEditorProjectAudio {
                    id: item.id,
                    audio: PreparedAudioAsset {
                        asset_id: format!("missing_audio_{idx}"),
                        source_path: item.source_path,
                        file_name,
                        stream_url: String::new(),
                        duration: (safe_end - safe_start).max(0.0),
                        sample_rate: None,
                        channels: None,
                        missing: true,
                    },
                    track_index: item.track_index,
                    timeline_offset: item.timeline_offset.max(0.0),
                    trim_start: safe_start,
                    trim_end: safe_end,
                    volume: item.volume,
                    muted: item.muted,
                    fade_in: item.fade_in,
                    fade_out: item.fade_out,
                    duck_under_video: item.duck_under_video,
                });
            }
            Err(EditorClipPrepError::EditorClosed(_)) => {
                return Err("Editor closed while loading project".to_string());
            }
            Err(EditorClipPrepError::Infrastructure(msg)) => {
                return Err(msg);
            }
        }
    }

    // Hydrate image overlays independently (`GE7`).
    let mut loaded_overlays = Vec::with_capacity(project.overlays.len());
    for (idx, item) in project.overlays.into_iter().enumerate() {
        let image_asset = if item.kind == OverlayKind::Image {
            if let Some(ref img_path) = item.image_path {
                let prepared = prepare_editor_image_for_generation(
                    controller.clone(),
                    video_server.clone(),
                    img_path.clone(),
                    Some(generation),
                )
                .await;
                if controller.lock().await.editor_generation != generation {
                    return Err("Editor closed while loading project".to_string());
                }
                match prepared {
                    Ok(asset) => Some(asset),
                    Err(EditorClipPrepError::MissingOrInvalidClip(_)) => {
                        let file_name = std::path::Path::new(img_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| img_path.clone());
                        Some(PreparedImageAsset {
                            asset_id: format!("missing_image_{idx}"),
                            source_path: img_path.clone(),
                            file_name,
                            stream_url: String::new(),
                            width: 0,
                            height: 0,
                            missing: true,
                        })
                    }
                    Err(EditorClipPrepError::EditorClosed(_)) => {
                        return Err("Editor closed while loading project".to_string());
                    }
                    Err(EditorClipPrepError::Infrastructure(msg)) => {
                        return Err(msg);
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        loaded_overlays.push(LoadedEditorProjectOverlay { item, image_asset });
    }

    Ok(Some(LoadedEditorProject {
        id: project.id,
        name: project.name,
        source_video_path: project.source_video_path,
        schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
        clips: loaded_clips,
        transitions: project.transitions,
        audio_clips: loaded_audio,
        overlays: loaded_overlays,
        preset_id: project.preset_id,
        framing_mode: project.framing_mode,
        custom_export: project.custom_export,
        created_at: project.created_at,
        updated_at: project.updated_at,
    }))
}

#[tauri::command]
pub async fn load_editor_project(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
    project_id: Option<String>,
    source_video_path: Option<String>,
) -> Result<Option<LoadedEditorProject>, String> {
    load_editor_project_logic(
        state.inner().clone(),
        video_server.inner().clone(),
        project_id,
        source_video_path,
    )
    .await
}

/// Persist a v2 editor project in SQLite (`GE7`).
pub async fn save_editor_project_logic(
    controller: Arc<Mutex<Controller>>,
    mut project: EditorProject,
) -> Result<EditorProjectSummary, String> {
    if project.id.trim().is_empty() {
        return Err("Project ID cannot be empty".to_string());
    }
    if project.name.trim().is_empty() {
        return Err("Project name cannot be empty".to_string());
    }
    project.schema_version = EDITOR_PROJECT_SCHEMA_VERSION;
    project.source_video_path = normalize_project_source_path(project.source_video_path.as_deref());

    let clip_count = project.clips.len();
    let json = serde_json::to_string(&project)
        .map_err(|e| format!("Failed to serialize editor project: {}", e))?;

    let ctrl = controller.lock().await;
    let (created_at, updated_at) = ctrl
        .store
        .save_editor_project(
            &project.id,
            project.name.trim(),
            project.source_video_path.as_deref(),
            &json,
        )
        .map_err(|e| e.to_string())?;

    Ok(EditorProjectSummary {
        id: project.id,
        name: project.name.trim().to_string(),
        source_video_path: project.source_video_path,
        clip_count,
        created_at,
        updated_at,
    })
}

#[tauri::command]
pub async fn save_editor_project(
    state: State<'_, Arc<Mutex<Controller>>>,
    project: EditorProject,
) -> Result<EditorProjectSummary, String> {
    save_editor_project_logic(state.inner().clone(), project).await
}

/// Delete a v2 editor project from SQLite (`GE7`).
pub async fn delete_editor_project_logic(
    controller: Arc<Mutex<Controller>>,
    project_id: String,
) -> Result<(), String> {
    if project_id.trim().is_empty() {
        return Err("Project ID cannot be empty".to_string());
    }
    let ctrl = controller.lock().await;
    ctrl.store
        .delete_editor_project(&project_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_editor_project(
    state: State<'_, Arc<Mutex<Controller>>>,
    project_id: String,
) -> Result<(), String> {
    delete_editor_project_logic(state.inner().clone(), project_id).await
}

/// Core 3-phase logic for exporting a Pro NLE Core timeline via FFmpeg (`GE1`–`GE5`, `GE9`).
pub async fn export_nle_video_logic(
    controller: Arc<Mutex<Controller>>,
    request: NleExportRequest,
    progress_tx: mpsc::Sender<ExportStatus>,
) -> Result<ExportResult, String> {
    export_nle_video_logic_with_timeouts(
        controller,
        request,
        progress_tx,
        EXPORT_TIMEOUT,
        EXPORT_CANCEL_GRACE,
    )
    .await
}

async fn export_nle_video_logic_with_timeouts(
    controller: Arc<Mutex<Controller>>,
    request: NleExportRequest,
    progress_tx: mpsc::Sender<ExportStatus>,
    export_timeout: Duration,
    cancel_grace: Duration,
) -> Result<ExportResult, String> {
    if request.clips.is_empty() {
        return Err("Cannot export an empty timeline — add at least one clip".to_string());
    }
    if request.output_path.trim().is_empty() {
        return Err("Export output path cannot be empty".to_string());
    }
    if request.overlays.len() > MAX_OVERLAYS {
        return Err(format!(
            "Too many overlays ({}); maximum supported is {}",
            request.overlays.len(),
            MAX_OVERLAYS
        ));
    }

    let output_path = PathBuf::from(&request.output_path);
    let (cancel_tx, cancel_rx) = watch::channel(false);

    enum Phase1Overlay {
        PendingPng {
            idx: usize,
            start_time: f64,
            end_time: f64,
            opacity: f64,
            png_base64: String,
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

    // Phase 1: Acquire export semaphore and resolve all video, audio, and image asset paths.
    // Keep the lock brief: base64 PNG decoding runs off-lock in Phase 2 (`3-phase lock discipline`).
    let (_permit, resolved_clips, resolved_audio, phase1_overlays, active_source_video) = {
        let mut ctrl = controller.lock().await;
        if ctrl.is_shutting_down {
            return Err("Cannot export while the application is closing".to_string());
        }
        if ctrl.is_recording_voiceover() {
            return Err("Cannot export while recording a voiceover".to_string());
        }
        let permit = Arc::clone(&ctrl.export_semaphore)
            .try_acquire_owned()
            .map_err(|_| "Export already in progress".to_string())?;

        let mut resolved_clips = Vec::with_capacity(request.clips.len());
        for (idx, spec) in request.clips.iter().enumerate() {
            if spec.asset_id.starts_with("missing_") {
                return Err(format!(
                    "Timeline clip #{} is missing from disk — remove missing clips before exporting",
                    idx + 1
                ));
            }
            let asset = ctrl
                .registered_editor_assets
                .get(&spec.asset_id)
                .ok_or_else(|| {
                    format!(
                        "Timeline clip #{} is not a registered editor asset (reload editor and try again)",
                        idx + 1
                    )
                })?;
            resolved_clips.push(ResolvedNleClip {
                source_path: asset.source_path.clone(),
                trim_start: spec.trim_start,
                trim_end: spec.trim_end,
                probe: asset.probe.clone(),
                speed: spec.speed,
                volume: spec.volume,
                muted: spec.muted,
                audio_fade_in: spec.audio_fade_in,
                audio_fade_out: spec.audio_fade_out,
                rotation: spec.rotation,
                flip_h: spec.flip_h,
                flip_v: spec.flip_v,
                crop: spec.crop,
                color: spec.color,
            });
        }

        let mut resolved_audio = Vec::with_capacity(request.audio_clips.len());
        for (idx, spec) in request.audio_clips.iter().enumerate() {
            if spec.asset_id.starts_with("missing_") {
                return Err(format!(
                    "Audio clip #{} is missing from disk — remove missing audio clips before exporting",
                    idx + 1
                ));
            }
            let asset = ctrl
                .registered_audio_assets
                .get(&spec.asset_id)
                .ok_or_else(|| {
                    format!(
                        "Audio clip #{} is not a registered editor audio asset (reload editor and try again)",
                        idx + 1
                    )
                })?;
            resolved_audio.push(ResolvedAudioClip {
                source_path: asset.source_path.clone(),
                track_index: spec.track_index,
                timeline_offset: spec.timeline_offset,
                trim_start: spec.trim_start,
                trim_end: spec.trim_end,
                volume: spec.volume,
                muted: spec.muted,
                fade_in: spec.fade_in,
                fade_out: spec.fade_out,
                duck_under_video: spec.duck_under_video,
                probe: asset.probe.clone(),
            });
        }

        let mut phase1_overlays = Vec::with_capacity(request.overlays.len());
        for (idx, spec) in request.overlays.into_iter().enumerate() {
            match spec {
                ExportOverlaySpec::RasterizedPng {
                    start_time,
                    end_time,
                    opacity,
                    png_base64,
                } => {
                    phase1_overlays.push(Phase1Overlay::PendingPng {
                        idx,
                        start_time,
                        end_time,
                        opacity,
                        png_base64,
                    });
                }
                ExportOverlaySpec::ImageAsset {
                    asset_id,
                    start_time,
                    end_time,
                    x,
                    y,
                    width,
                    height,
                    opacity,
                } => {
                    if asset_id.starts_with("missing_") {
                        return Err(format!(
                            "Overlay #{} image is missing from disk — remove missing overlays before exporting",
                            idx + 1
                        ));
                    }
                    let asset = ctrl
                        .registered_image_assets
                        .get(&asset_id)
                        .ok_or_else(|| {
                            format!(
                                "Overlay #{} is not a registered editor image asset (reload editor and try again)",
                                idx + 1
                            )
                        })?;
                    phase1_overlays.push(Phase1Overlay::ImageAsset {
                        source_path: asset.source_path.clone(),
                        start_time,
                        end_time,
                        x,
                        y,
                        width,
                        height,
                        opacity,
                    });
                }
            }
        }

        let active_source = ctrl.current_video.clone();
        ctrl.active_export_cancel = Some(cancel_tx.clone());
        (
            permit,
            resolved_clips,
            resolved_audio,
            phase1_overlays,
            active_source,
        )
    }; // Controller lock dropped; `_permit` held through Phase 2 & 3

    // Phase 2: Decode rasterized PNG overlays off-lock and run NLE export.
    let status_tx = progress_tx.clone();
    let mut export_task = AbortOnDrop::new(tokio::task::spawn({
        let output_path = output_path.clone();
        let transitions = request.transitions;
        let preset_id = request.preset_id;
        let framing_mode = request.framing_mode;
        let custom_export = request.custom_export;
        async move {
            let mut control = ExportControl {
                progress: progress_tx,
                cancel: cancel_rx,
            };

            let mut resolved_overlays = Vec::with_capacity(phase1_overlays.len());
            for ov in phase1_overlays {
                control.check_cancelled()?;
                match ov {
                    Phase1Overlay::PendingPng {
                        idx,
                        start_time,
                        end_time,
                        opacity,
                        png_base64,
                    } => {
                        let png_bytes = tokio::task::spawn_blocking(move || {
                            decode_overlay_png_base64(&png_base64)
                        })
                        .await
                        .map_err(|e| {
                            AppError::Export(format!(
                                "Overlay #{} decode task failed: {}",
                                idx + 1,
                                e
                            ))
                        })?
                        .map_err(|e| match e {
                            AppError::Validation(msg) => {
                                AppError::Validation(format!("Overlay #{}: {}", idx + 1, msg))
                            }
                            other => other,
                        })?;
                        resolved_overlays.push(ResolvedExportOverlay::RasterizedPng {
                            start_time,
                            end_time,
                            opacity,
                            png_bytes,
                        });
                    }
                    Phase1Overlay::ImageAsset {
                        source_path,
                        start_time,
                        end_time,
                        x,
                        y,
                        width,
                        height,
                        opacity,
                    } => {
                        resolved_overlays.push(ResolvedExportOverlay::ImageAsset {
                            source_path,
                            start_time,
                            end_time,
                            x,
                            y,
                            width,
                            height,
                            opacity,
                        });
                    }
                }
            }
            control.check_cancelled()?;

            Exporter::export_nle(
                &resolved_clips,
                &transitions,
                &resolved_audio,
                &resolved_overlays,
                preset_id,
                framing_mode,
                custom_export.as_ref(),
                &output_path,
                active_source_video.as_deref(),
                &mut control,
            )
            .await
        }
    }));

    let result = match tokio::time::timeout(export_timeout, &mut export_task.handle).await {
        Ok(Ok(Err(AppError::ExportCancelled))) => {
            let _ = status_tx.send(ExportStatus::Cancelled).await;
            Err(AppError::ExportCancelled.to_string())
        }
        Ok(Ok(result)) => result.map_err(|e| e.to_string()),
        Ok(Err(join_err)) => {
            if join_err.is_cancelled() {
                let _ = status_tx.send(ExportStatus::Cancelled).await;
                Err("Export cancelled".to_string())
            } else {
                let msg = format!("Export task panicked: {:?}", join_err.into_panic());
                let _ = status_tx.send(ExportStatus::Failed(msg.clone())).await;
                Err(msg)
            }
        }
        Err(_) => {
            let _ = cancel_tx.send(true);
            match tokio::time::timeout(cancel_grace, &mut export_task.handle).await {
                Ok(Ok(Ok(res))) => Ok(res),
                grace_outcome => {
                    if grace_outcome.is_err() {
                        drop(export_task);
                    }
                    let msg = "Export timed out after 4 hours".to_string();
                    let _ = status_tx.send(ExportStatus::Failed(msg.clone())).await;
                    Err(msg)
                }
            }
        }
    };
    drop(status_tx);

    // Phase 3: Clear cancellation state before releasing permit.
    {
        let mut ctrl = controller.lock().await;
        ctrl.active_export_cancel = None;
    }

    result
}

#[tauri::command]
pub async fn export_nle_video(
    app: tauri::AppHandle,
    state: State<'_, Arc<Mutex<Controller>>>,
    request: NleExportRequest,
) -> Result<ExportResult, String> {
    let (progress_tx, mut progress_rx) = mpsc::channel::<ExportStatus>(100);

    let app_clone = app.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(status) = progress_rx.recv().await {
            match status {
                ExportStatus::Started { total_duration } => {
                    let _ = app_clone.emit("export-started", total_duration);
                }
                ExportStatus::Progress(percent) => {
                    let _ = app_clone.emit("export-progress", percent);
                }
                ExportStatus::Completed(result) => {
                    let _ = app_clone.emit("export-completed", result);
                }
                ExportStatus::Failed(error) => {
                    let _ = app_clone.emit("export-failed", error);
                }
                ExportStatus::Cancelled => {
                    let _ = app_clone.emit("export-cancelled", ());
                }
            }
        }
    });

    let result = export_nle_video_logic(state.inner().clone(), request, progress_tx).await;

    if let Err(e) = forwarder.await {
        eprintln!("[commands] NLE export event forwarder task panicked: {}", e);
    }

    result
}

// ---------------------------------------------------------------------------
// In-App Voiceover Recording Commands
// ---------------------------------------------------------------------------

static VOICEOVER_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_voiceover_filename() -> String {
    let seq = VOICEOVER_FILE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let stamp = Local::now().format("%Y%m%d_%H%M%S_%f");
    format!("voiceover_{}_{:03}.wav", stamp, seq)
}

async fn clear_voiceover_session_if_matching(controller: &Arc<Mutex<Controller>>, session_id: u64) {
    let mut ctrl = controller.lock().await;
    if ctrl
        .active_voiceover
        .as_ref()
        .is_some_and(|s| s.session_id == session_id)
    {
        ctrl.active_voiceover = None;
    }
}

async fn clear_voiceover_session_and_check_closed(
    controller: &Arc<Mutex<Controller>>,
    session_id: u64,
    editor_generation: u64,
) -> bool {
    let mut ctrl = controller.lock().await;
    let editor_closed = ctrl.editor_generation != editor_generation;
    if ctrl
        .active_voiceover
        .as_ref()
        .is_some_and(|s| s.session_id == session_id)
    {
        ctrl.active_voiceover = None;
    }
    editor_closed
}

fn spawn_cancel_voiceover_handle(
    controller: Arc<Mutex<Controller>>,
    session_id: u64,
    handle: VoiceoverRecorderHandle,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || handle.cancel()).await;
        clear_voiceover_session_if_matching(&controller, session_id).await;
    })
}

/// Enumerate OS audio input devices off the async runtime via `spawn_blocking`.
pub async fn list_audio_input_devices_logic() -> Result<Vec<AudioInputDevice>, String> {
    tokio::task::spawn_blocking(voiceover::list_audio_input_devices)
        .await
        .map_err(|e| format!("Audio device enumeration task failed: {}", e))?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn list_audio_input_devices() -> Result<Vec<AudioInputDevice>, String> {
    list_audio_input_devices_logic().await
}

/// Core 3-phase voiceover startup using an injectable [`AudioCaptureBackend`].
///
/// Reserves `ActiveVoiceoverSession` in `Starting` state (holding the semaphore permit)
/// BEFORE dropping the `Controller` lock for off-lock device startup, so concurrent
/// `cancel_voiceover_recording_logic`, `release_editor_assets_logic`, or window shutdown
/// deterministically abort and drain startup without leaking streams or temp files.
pub async fn start_voiceover_recording_with_backend_logic(
    controller: Arc<Mutex<Controller>>,
    backend: Arc<dyn AudioCaptureBackend>,
    device_id: Option<String>,
    event_tx: mpsc::Sender<VoiceoverEvent>,
) -> Result<VoiceoverStartInfo, String> {
    // Phase 1: Reserve session + semaphore permit under brief Controller lock.
    let (session_id, editor_generation, cancel_flag, voiceovers_dir) = {
        let mut ctrl = controller.lock().await;
        if ctrl.is_shutting_down {
            return Err("Cannot record voiceover while the application is closing".to_string());
        }
        if ctrl.is_exporting() {
            return Err("Cannot record voiceover while an export is in progress".to_string());
        }
        let permit = Arc::clone(&ctrl.voiceover_semaphore)
            .try_acquire_owned()
            .map_err(|_| AppError::VoiceoverInProgress.to_string())?;
        if ctrl.active_voiceover.is_some() {
            return Err(AppError::VoiceoverInProgress.to_string());
        }
        ctrl.next_voiceover_session_id = ctrl.next_voiceover_session_id.wrapping_add(1);
        let session_id = ctrl.next_voiceover_session_id;
        let editor_generation = ctrl.editor_generation;
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let voiceovers_dir = ctrl.voiceovers_dir.clone();
        ctrl.active_voiceover = Some(ActiveVoiceoverSession {
            session_id,
            editor_generation,
            cancel_flag: Arc::clone(&cancel_flag),
            state: VoiceoverSessionState::Starting,
            _permit: permit,
        });
        (session_id, editor_generation, cancel_flag, voiceovers_dir)
    };

    // Phase 2: Lazily create `<config_dir>/voiceovers/` and open the capture backend off-lock.
    if cancel_flag.load(Ordering::Acquire) {
        let editor_closed =
            clear_voiceover_session_and_check_closed(&controller, session_id, editor_generation)
                .await;
        return Err(if editor_closed {
            "Editor closed while starting voiceover recording".to_string()
        } else {
            "Voiceover recording cancelled during startup".to_string()
        });
    }

    if let Err(e) = tokio::fs::create_dir_all(&voiceovers_dir).await {
        clear_voiceover_session_if_matching(&controller, session_id).await;
        return Err(format!(
            "Failed to create voiceovers directory '{}': {}",
            voiceovers_dir.display(),
            e
        ));
    }

    if cancel_flag.load(Ordering::Acquire) {
        let editor_closed =
            clear_voiceover_session_and_check_closed(&controller, session_id, editor_generation)
                .await;
        return Err(if editor_closed {
            "Editor closed while starting voiceover recording".to_string()
        } else {
            "Voiceover recording cancelled during startup".to_string()
        });
    }

    let file_name = next_voiceover_filename();
    let target_path = voiceovers_dir.join(&file_name);

    let start_res = tokio::task::spawn_blocking(move || {
        voiceover::start_recording_with_backend(
            backend.as_ref(),
            device_id.as_deref(),
            target_path,
            event_tx,
        )
    })
    .await;

    let handle = match start_res {
        Ok(Ok(handle)) => handle,
        Ok(Err(err)) => {
            clear_voiceover_session_if_matching(&controller, session_id).await;
            return Err(err.to_string());
        }
        Err(join_err) => {
            clear_voiceover_session_if_matching(&controller, session_id).await;
            return Err(format!("Voiceover startup task failed: {}", join_err));
        }
    };

    let device_name = handle.device_name().to_string();

    // Phase 3: Atomically validate generation, session identity, and cancel_flag before installing.
    let stale_handle = {
        let mut ctrl = controller.lock().await;
        let is_valid = !ctrl.is_shutting_down
            && ctrl.editor_generation == editor_generation
            && !cancel_flag.load(Ordering::Acquire)
            && ctrl.active_voiceover.as_ref().is_some_and(|s| {
                s.session_id == session_id && matches!(s.state, VoiceoverSessionState::Starting)
            });

        if is_valid {
            if let Some(session) = ctrl.active_voiceover.as_mut() {
                session.state = VoiceoverSessionState::Recording { handle };
            }
            None
        } else {
            Some(handle)
        }
    };

    if let Some(handle) = stale_handle {
        // Cancel off-lock and clear session ONLY after capture stops & temp file is deleted.
        let _ = tokio::task::spawn_blocking(move || handle.cancel()).await;
        let editor_closed =
            clear_voiceover_session_and_check_closed(&controller, session_id, editor_generation)
                .await;
        return Err(if editor_closed {
            "Editor closed while starting voiceover recording".to_string()
        } else {
            "Voiceover recording cancelled during startup".to_string()
        });
    }

    Ok(VoiceoverStartInfo {
        device_name,
        file_name,
    })
}

/// Production 3-phase voiceover startup using `CpalCaptureBackend`.
pub async fn start_voiceover_recording_logic(
    controller: Arc<Mutex<Controller>>,
    device_id: Option<String>,
    event_tx: mpsc::Sender<VoiceoverEvent>,
) -> Result<VoiceoverStartInfo, String> {
    start_voiceover_recording_with_backend_logic(
        controller,
        Arc::new(CpalCaptureBackend::new()),
        device_id,
        event_tx,
    )
    .await
}

#[tauri::command]
pub async fn start_voiceover_recording(
    app: tauri::AppHandle,
    state: State<'_, Arc<Mutex<Controller>>>,
    device_id: Option<String>,
    recording_id: String,
) -> Result<VoiceoverStartInfo, String> {
    let (event_tx, mut event_rx) = mpsc::channel::<VoiceoverEvent>(64);
    let app_clone = app.clone();
    tokio::spawn(async move {
        while let Some(event) = event_rx.recv().await {
            match event {
                VoiceoverEvent::Level(level) => {
                    let _ = app_clone.emit(
                        "voiceover-level",
                        VoiceoverLevelNotification {
                            recording_id: recording_id.clone(),
                            level,
                        },
                    );
                }
                VoiceoverEvent::Error(msg) => {
                    let _ = app_clone.emit(
                        "voiceover-error",
                        VoiceoverErrorNotification {
                            recording_id: recording_id.clone(),
                            message: msg,
                        },
                    );
                }
            }
        }
    });

    start_voiceover_recording_logic(state.inner().clone(), device_id, event_tx).await
}

/// Core 3-phase voiceover stop & finalize with an optional off-lock hook after WAV finalization
/// (used by barrier-synchronized integration tests for cancellation during Phase 2 preparation).
///
/// Keeps `ActiveVoiceoverSession` in `Stopping` state (retaining the semaphore permit) through
/// off-lock WAV finalization and probing, then atomically checks `editor_generation` and
/// `!cancel_flag` under the `Controller` lock before registering on `VideoServer` and
/// `Controller::registered_audio_assets`. If cancelled or stale, skips registration completely
/// and deletes the finalized `.wav` off-lock before releasing the permit.
pub async fn stop_voiceover_recording_with_hook_logic<F, Fut>(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
    before_register_hook: F,
) -> Result<PreparedAudioAsset, String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    // Phase 1: Transition `Recording` -> `Stopping` while keeping `active_voiceover` + permit held.
    let (session_id, editor_generation, cancel_flag, handle) = {
        let mut ctrl = controller.lock().await;
        let session = ctrl
            .active_voiceover
            .as_mut()
            .ok_or_else(|| "No voiceover recording is in progress".to_string())?;
        match std::mem::replace(&mut session.state, VoiceoverSessionState::Stopping) {
            VoiceoverSessionState::Recording { handle } => (
                session.session_id,
                session.editor_generation,
                Arc::clone(&session.cancel_flag),
                handle,
            ),
            VoiceoverSessionState::Starting => {
                session.state = VoiceoverSessionState::Starting;
                return Err("Voiceover recording is still starting".to_string());
            }
            VoiceoverSessionState::Stopping => {
                return Err("Voiceover recording is already stopping".to_string());
            }
        }
    };

    // Phase 2: Finalize the PCM WAV and probe it off-lock.
    let finalized = match tokio::task::spawn_blocking(move || handle.stop_and_finalize()).await {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            clear_voiceover_session_if_matching(&controller, session_id).await;
            return Err(err.to_string());
        }
        Err(join_err) => {
            clear_voiceover_session_if_matching(&controller, session_id).await;
            return Err(format!("Voiceover finalization task failed: {}", join_err));
        }
    };

    let raw_path = finalized.output_path;

    // Fast-abort if already cancelled before probing.
    if cancel_flag.load(Ordering::Acquire) {
        let _ = tokio::fs::remove_file(&raw_path).await;
        clear_voiceover_session_if_matching(&controller, session_id).await;
        return Err("Voiceover recording cancelled".to_string());
    }

    let source_path = tokio::fs::canonicalize(&raw_path)
        .await
        .unwrap_or_else(|_| raw_path.clone());

    let probe = match Exporter::probe_audio(&source_path).await {
        Ok(p) => p,
        Err(err) => {
            let _ = tokio::fs::remove_file(&source_path).await;
            clear_voiceover_session_if_matching(&controller, session_id).await;
            return Err(err.to_string());
        }
    };

    if probe.duration + 1e-9 < MIN_CLIP_DURATION_SECS {
        let _ = tokio::fs::remove_file(&source_path).await;
        clear_voiceover_session_if_matching(&controller, session_id).await;
        return Err("Voiceover recording is too short (minimum 0.1s)".to_string());
    }

    // Allow integration tests to synchronize cancellation/release right after probing
    // and immediately before Phase 3 atomic registration.
    before_register_hook().await;

    // Phase 3: Atomically validate session + cancel_flag + editor_generation under Controller lock
    // and register in `VideoServer` -> `Controller::registered_audio_assets` in strict lock order.
    let phase3_outcome: Result<PreparedAudioAsset, String> = {
        let mut ctrl = controller.lock().await;
        let editor_closed = ctrl.editor_generation != editor_generation;
        let cancelled = cancel_flag.load(Ordering::Acquire) || ctrl.is_shutting_down;
        let session_matches = ctrl
            .active_voiceover
            .as_ref()
            .is_some_and(|s| s.session_id == session_id);

        if editor_closed || cancelled || !session_matches {
            Err(if editor_closed {
                "Editor closed while finalizing voiceover".to_string()
            } else {
                "Voiceover recording cancelled".to_string()
            })
        } else {
            let register_res = {
                let mut server = video_server.lock().await;
                server.register_asset(source_path.clone())
            };
            match register_res {
                Ok((asset_id, stream_url)) => {
                    let file_name = source_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| source_path.to_string_lossy().to_string());
                    ctrl.registered_audio_assets.insert(
                        asset_id.clone(),
                        RegisteredAudioAsset {
                            asset_id: asset_id.clone(),
                            source_path: source_path.clone(),
                            preview_path: source_path.clone(),
                            stream_url: stream_url.clone(),
                            probe: probe.clone(),
                        },
                    );
                    ctrl.active_voiceover = None;
                    Ok(PreparedAudioAsset {
                        asset_id,
                        source_path: source_path.to_string_lossy().to_string(),
                        file_name,
                        stream_url,
                        duration: probe.duration,
                        sample_rate: probe.sample_rate,
                        channels: probe.channels,
                        missing: false,
                    })
                }
                Err(err) => Err(err),
            }
        }
    };

    match phase3_outcome {
        Ok(prepared) => Ok(prepared),
        Err(err) => {
            // Skip registration completely; delete the unattached WAV off-lock BEFORE clearing
            // `active_voiceover` / releasing the semaphore permit so drainers see disk clean.
            let _ = tokio::fs::remove_file(&source_path).await;
            clear_voiceover_session_if_matching(&controller, session_id).await;
            Err(err)
        }
    }
}

/// Production 3-phase voiceover stop & finalize.
pub async fn stop_voiceover_recording_logic(
    controller: Arc<Mutex<Controller>>,
    video_server: Arc<Mutex<VideoServer>>,
) -> Result<PreparedAudioAsset, String> {
    stop_voiceover_recording_with_hook_logic(controller, video_server, || async {}).await
}

#[tauri::command]
pub async fn stop_voiceover_recording(
    state: State<'_, Arc<Mutex<Controller>>>,
    video_server: State<'_, Arc<Mutex<VideoServer>>>,
) -> Result<PreparedAudioAsset, String> {
    stop_voiceover_recording_logic(state.inner().clone(), video_server.inner().clone()).await
}

/// Cancel any active voiceover recording (`Starting`, `Recording`, or `Stopping`)
/// and deterministically drain cleanup before returning.
pub async fn cancel_voiceover_recording_logic(
    controller: Arc<Mutex<Controller>>,
) -> Result<bool, String> {
    enum CancelAction {
        Idle,
        CancelHandle {
            session_id: u64,
            handle: VoiceoverRecorderHandle,
        },
        AwaitPermit(Arc<tokio::sync::Semaphore>),
    }

    let action = {
        let mut ctrl = controller.lock().await;
        match ctrl.active_voiceover.as_mut() {
            None => CancelAction::Idle,
            Some(session) => {
                session.cancel_flag.store(true, Ordering::Release);
                match std::mem::replace(&mut session.state, VoiceoverSessionState::Stopping) {
                    VoiceoverSessionState::Recording { handle } => CancelAction::CancelHandle {
                        session_id: session.session_id,
                        handle,
                    },
                    VoiceoverSessionState::Starting => {
                        session.state = VoiceoverSessionState::Starting;
                        CancelAction::AwaitPermit(Arc::clone(&ctrl.voiceover_semaphore))
                    }
                    VoiceoverSessionState::Stopping => {
                        CancelAction::AwaitPermit(Arc::clone(&ctrl.voiceover_semaphore))
                    }
                }
            }
        }
    };

    match action {
        CancelAction::Idle => Ok(false),
        CancelAction::CancelHandle { session_id, handle } => {
            let _ = spawn_cancel_voiceover_handle(controller, session_id, handle).await;
            Ok(true)
        }
        CancelAction::AwaitPermit(semaphore) => {
            let _ = semaphore.acquire_owned().await;
            Ok(true)
        }
    }
}

#[tauri::command]
pub async fn cancel_voiceover_recording(
    state: State<'_, Arc<Mutex<Controller>>>,
) -> Result<bool, String> {
    cancel_voiceover_recording_logic(state.inner().clone()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;
    use tokio::process::Command;

    #[test]
    fn test_voiceover_notifications_keep_recording_identity() {
        let level = serde_json::to_value(VoiceoverLevelNotification {
            recording_id: "take-1".into(),
            level: VoiceoverLevelEvent {
                elapsed_secs: 0.5,
                level: 0.25,
                peak: 0.5,
            },
        })
        .unwrap();
        assert_eq!(level["recording_id"], "take-1");
        assert_eq!(level["elapsed_secs"], 0.5);
        assert_eq!(level["level"], 0.25);
        let error = serde_json::to_value(VoiceoverErrorNotification {
            recording_id: "take-2".into(),
            message: "disconnected".into(),
        })
        .unwrap();
        assert_eq!(error["recording_id"], "take-2");
        assert_eq!(error["message"], "disconnected");
    }

    fn create_test_controller() -> (Arc<Mutex<Controller>>, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("config.json");
        let db_path = temp_dir.path().join("test.db");
        let clips_dir = temp_dir.path().join("clips");

        let controller = Controller::with_paths(config_path, db_path, clips_dir).unwrap();
        (Arc::new(Mutex::new(controller)), temp_dir)
    }

    fn create_test_video_server() -> Arc<Mutex<VideoServer>> {
        Arc::new(Mutex::new(VideoServer::new()))
    }

    fn progress_channel() -> (
        mpsc::Sender<ConversionStatus>,
        mpsc::Receiver<ConversionStatus>,
    ) {
        mpsc::channel(100)
    }

    async fn create_test_video(path: &std::path::Path, duration_secs: u32, color: &str) {
        let d_str = duration_secs.to_string();
        let lavfi = format!("color=c={}:s=320x240:d={}", color, duration_secs);
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                &lavfi,
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-t",
                &d_str,
                path.to_str().unwrap(),
            ])
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "Failed to create test video {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn test_get_settings_logic() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = get_settings_logic(controller).await.unwrap();

        assert_eq!(settings.buffer_before, 5.0);
        assert_eq!(settings.buffer_after, 5.0);
        assert_eq!(settings.clip_key, "c");
    }

    #[tokio::test]
    async fn test_save_settings_logic() {
        let (controller, _temp_dir) = create_test_controller();

        let new_settings = Settings {
            buffer_before: 10.0,
            buffer_after: 10.0,
            clip_key: "v".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller.clone(), new_settings).await;
        assert!(result.is_ok());

        let settings = get_settings_logic(controller).await.unwrap();
        assert_eq!(settings.buffer_before, 10.0);
        assert_eq!(settings.buffer_after, 10.0);
        assert_eq!(settings.clip_key, "v");
    }

    #[tokio::test]
    async fn test_save_settings_logic_normalizes_empty_output_dir() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            output_dir: Some(PathBuf::from("   ")),
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller.clone(), settings).await;
        assert!(result.is_ok());

        let saved_settings = get_settings_logic(controller).await.unwrap();
        assert_eq!(saved_settings.output_dir, None);
    }

    #[tokio::test]
    async fn test_get_clips_logic_empty() {
        let (controller, _temp_dir) = create_test_controller();

        let clips = get_clips_logic(controller).await.unwrap();
        assert_eq!(clips.len(), 0);
    }

    #[tokio::test]
    async fn test_get_clips_logic_with_clips() {
        let (controller, _controller_temp_dir) = create_test_controller();
        let temp_dir = TempDir::new().unwrap();

        let video_path = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_path, "fake video content").unwrap();

        let clip1_path = temp_dir.path().join("clip1.mp4");
        let clip2_path = temp_dir.path().join("clip2.mp4");
        std::fs::write(&clip1_path, "clip 1 content").unwrap();
        std::fs::write(&clip2_path, "clip 2 content").unwrap();

        {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(video_path.clone());
            ctrl.store
                .add_clip(
                    video_path.to_str().unwrap(),
                    clip1_path.to_str().unwrap(),
                    10.0,
                    20.0,
                )
                .unwrap();
            ctrl.store
                .add_clip(
                    video_path.to_str().unwrap(),
                    clip2_path.to_str().unwrap(),
                    30.0,
                    40.0,
                )
                .unwrap();
        }

        let clips = get_clips_logic(controller).await.unwrap();
        assert_eq!(clips.len(), 2);
    }

    #[tokio::test]
    async fn test_delete_clip_logic_uses_authoritative_db_path() {
        let (controller, _controller_temp_dir) = create_test_controller();
        let temp_dir = TempDir::new().unwrap();

        let video_path = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_path, "fake video content").unwrap();

        let clip_path = temp_dir.path().join("clip1.mp4");
        std::fs::write(&clip_path, "fake clip content").unwrap();

        let unrelated_file = temp_dir.path().join("do_not_delete.txt");
        std::fs::write(&unrelated_file, "important").unwrap();

        let clip_id = {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(video_path.clone());
            let clip = ctrl
                .store
                .add_clip(
                    video_path.to_str().unwrap(),
                    clip_path.to_str().unwrap(),
                    10.0,
                    20.0,
                )
                .unwrap();
            clip.id
        };

        let result = delete_clip_logic(controller.clone(), clip_id).await;
        assert!(result.is_ok());
        assert!(!clip_path.exists());
        assert!(unrelated_file.exists());

        let clips = get_clips_logic(controller).await.unwrap();
        assert_eq!(clips.len(), 0);
    }

    #[tokio::test]
    async fn test_delete_clip_logic_propagates_fs_error_and_keeps_db_row() {
        let (controller, temp_dir) = create_test_controller();

        let dir_as_clip = temp_dir.path().join("not_a_file_dir");
        std::fs::create_dir(&dir_as_clip).unwrap();

        let clip_id = {
            let ctrl = controller.lock().await;
            ctrl.store
                .add_clip("/test/video.mp4", dir_as_clip.to_str().unwrap(), 0.0, 5.0)
                .unwrap()
                .id
        };

        let result = delete_clip_logic(controller.clone(), clip_id).await;
        assert!(result.is_err());

        // DB row must remain preserved
        let ctrl = controller.lock().await;
        assert!(ctrl.store.get_clip_by_id(clip_id).unwrap().is_some());
    }

    #[tokio::test]
    async fn test_save_clip_logic_no_video_releases_permit() {
        let (controller, _temp_dir) = create_test_controller();

        let result = save_clip_logic(controller.clone(), 10.0, 100.0).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "No video loaded");

        let ctrl = controller.lock().await;
        assert!(!ctrl.is_clipping());
        assert_eq!(ctrl.clip_semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_save_clip_logic_rejects_non_finite_and_invalid_bounds() {
        let (controller, _temp_dir) = create_test_controller();

        let bad_cases = [
            (f64::NAN, 10.0),
            (5.0, f64::NAN),
            (f64::INFINITY, 10.0),
            (5.0, f64::INFINITY),
            (-1.0, 10.0),
            (5.0, 0.0),
            (5.0, -5.0),
        ];

        for (pos, dur) in bad_cases {
            let result = save_clip_logic(controller.clone(), pos, dur).await;
            assert!(
                result.is_err(),
                "Expected error for pos={:?}, dur={:?}",
                pos,
                dur
            );
        }

        let ctrl = controller.lock().await;
        assert_eq!(ctrl.clip_semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_save_clip_logic_already_clipping() {
        let (controller, _temp_dir) = create_test_controller();
        let temp_dir = TempDir::new().unwrap();

        let video_path = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_path, "fake video content").unwrap();

        let held_permit = {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(video_path);
            Arc::clone(&ctrl.clip_semaphore)
                .try_acquire_owned()
                .unwrap()
        };

        let result = save_clip_logic(controller.clone(), 10.0, 100.0).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "Clip already in progress");

        drop(held_permit);
        let ctrl = controller.lock().await;
        assert!(!ctrl.is_clipping());
    }

    #[tokio::test]
    async fn test_save_clip_logic_cancellation_releases_permit() {
        let (controller, temp_dir) = create_test_controller();

        let video_path = temp_dir.path().join("test_video.mp4");
        create_test_video(&video_path, 6, "blue").await;

        {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(video_path);
        }

        // Start save_clip_logic in a spawned task and abort it quickly to
        // simulate future cancellation mid-Phase 2.
        let handle = tokio::spawn(save_clip_logic(controller.clone(), 3.0, 6.0));
        tokio::time::sleep(Duration::from_millis(10)).await;
        handle.abort();
        let _ = handle.await;

        // Permit MUST be released even after task cancellation!
        let ctrl = controller.lock().await;
        assert!(!ctrl.is_clipping());
        assert_eq!(ctrl.clip_semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn test_open_video_logic_file_not_found() {
        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let (tx, _rx) = progress_channel();

        let result = open_video_logic(
            controller,
            video_server,
            PathBuf::from("/nonexistent/video.mp4"),
            tx,
        )
        .await;

        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }

    #[tokio::test]
    async fn test_open_video_logic_rejects_directory() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let (tx, _rx) = progress_channel();

        let result = open_video_logic(
            controller.clone(),
            video_server,
            temp_dir.path().to_path_buf(),
            tx,
        )
        .await;

        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not a file"));

        let ctrl = controller.lock().await;
        assert!(ctrl.current_video.is_none());
        assert!(ctrl.last_play_path.is_none());
    }

    #[tokio::test]
    async fn test_open_video_logic_failure_preserves_previous_state() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        // First open a valid video
        let good_video = temp_dir.path().join("good.mp4");
        create_test_video(&good_video, 2, "green").await;
        let canonical_good = std::fs::canonicalize(&good_video).unwrap();

        let (tx1, _rx1) = progress_channel();
        let ok_res = open_video_logic(
            controller.clone(),
            video_server.clone(),
            good_video.clone(),
            tx1,
        )
        .await
        .unwrap();
        assert_eq!(ok_res.source_path, canonical_good.to_string_lossy());

        // Now try to open a corrupt MP4 that fails ffprobe duration check
        let corrupt_video = temp_dir.path().join("corrupt.mp4");
        std::fs::write(&corrupt_video, b"this is definitely not a valid mp4").unwrap();

        let (tx2, _rx2) = progress_channel();
        let err_res =
            open_video_logic(controller.clone(), video_server.clone(), corrupt_video, tx2).await;
        assert!(err_res.is_err());

        // Controller must STILL point to the previously loaded good video
        let ctrl = controller.lock().await;
        assert_eq!(ctrl.current_video, Some(canonical_good.clone()));
        assert_eq!(ctrl.last_play_path, Some(canonical_good));
    }

    #[tokio::test]
    async fn test_open_video_logic_concurrent_generation_guard() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        // Slow-to-convert non-web MKV (needs conversion) vs fast web-compatible MP4
        let slow_mkv = temp_dir.path().join("slow.mkv");
        let fast_mp4 = temp_dir.path().join("fast.mp4");
        create_test_video(&slow_mkv, 2, "red").await;
        create_test_video(&fast_mp4, 2, "blue").await;
        let canonical_fast = std::fs::canonicalize(&fast_mp4).unwrap();

        let (tx_slow, _rx_slow) = progress_channel();
        let slow_handle = tokio::spawn(open_video_logic(
            controller.clone(),
            video_server.clone(),
            slow_mkv,
            tx_slow,
        ));

        // Wait briefly so slow_handle registers generation 1 and enters conversion
        tokio::time::sleep(Duration::from_millis(15)).await;

        let (tx_fast, _rx_fast) = progress_channel();
        let fast_res =
            open_video_logic(controller.clone(), video_server.clone(), fast_mp4, tx_fast).await;
        assert!(
            fast_res.is_ok(),
            "Newer open_video should succeed: {:?}",
            fast_res.err()
        );

        let slow_res = slow_handle.await.unwrap();
        // Either slow finished before fast started (then fast won after), or slow was superseded.
        // In BOTH cases, the final Controller state MUST be fast_mp4!
        let _ = slow_res;
        let ctrl = controller.lock().await;
        assert_eq!(ctrl.current_video, Some(canonical_fast.clone()));
        assert_eq!(ctrl.last_play_path, Some(canonical_fast));
    }

    #[tokio::test]
    async fn test_startup_overview_close_cancels_in_flight_open() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let video_path = temp_dir.path().join("opening.mkv");
        create_test_video(&video_path, 2, "red").await;
        let canonical = std::fs::canonicalize(&video_path).unwrap();
        let conversion_lock = {
            let mut ctrl = controller.lock().await;
            let output = Converter::get_output_path(&canonical, &ctrl.clips_dir).unwrap();
            ctrl.conversion_lock_for(&output)
        };
        // Keep conversion in Phase 2 regardless of FFmpeg speed.
        let _blocked_conversion = conversion_lock.lock().await;
        let (tx, _rx) = progress_channel();
        let opening = open_video_logic(controller.clone(), video_server.clone(), video_path, tx);
        tokio::pin!(opening);
        tokio::select! {
            biased;
            _ = &mut opening => panic!("open must yield during preparation"),
            _ = std::future::ready(()) => {}
        }
        assert!(controller.lock().await.active_conversion_abort.is_some());
        let generation = controller.lock().await.open_generation;
        close_video_logic(controller.clone(), video_server.clone())
            .await
            .unwrap();
        let error = opening.await.unwrap_err();
        assert!(error.contains("superseded"), "{error}");
        let ctrl = controller.lock().await;
        assert_eq!(ctrl.open_generation, generation.wrapping_add(1));
        assert!(ctrl.current_video.is_none());
        assert!(ctrl.last_play_path.is_none());
        assert!(ctrl.active_conversion_abort.is_none());
        assert!(ctrl.in_flight_preview_paths.is_empty());
        assert!(ctrl.store.list_video_sessions(20).unwrap().is_empty());
        drop(ctrl);
        assert_eq!(
            start_video_server_logic(controller, video_server)
                .await
                .unwrap_err(),
            "No video loaded"
        );
    }

    #[tokio::test]
    async fn test_open_video_logic_conversion_timeout_emits_failed_status() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let video_mkv = temp_dir.path().join("timeout_test.mkv");
        create_test_video(&video_mkv, 2, "yellow").await;

        let (tx, mut rx) = progress_channel();
        // Zero-duration timeout guarantees immediate timeout in Phase 2
        let res = open_video_logic_with_timeout(
            controller.clone(),
            video_server,
            video_mkv,
            tx,
            Duration::from_nanos(1),
        )
        .await;

        assert!(res.is_err());
        assert!(res.unwrap_err().contains("timed out"));

        let mut saw_failed = false;
        while let Some(status) = rx.recv().await {
            if matches!(status, ConversionStatus::Failed(msg) if msg.contains("timed out")) {
                saw_failed = true;
            }
        }
        assert!(
            saw_failed,
            "Conversion timeout must emit ConversionStatus::Failed so UI overlay clears"
        );
    }

    #[tokio::test]
    async fn test_open_video_logic_web_format() {
        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let test_dir = TempDir::new().unwrap();
        let video_path = test_dir.path().join("test_video.mp4");
        create_test_video(&video_path, 2, "black").await;
        let canonical = std::fs::canonicalize(&video_path).unwrap();

        let (tx, _rx) = progress_channel();
        let result =
            open_video_logic(controller.clone(), video_server.clone(), video_path, tx).await;

        assert!(result.is_ok(), "Should succeed: {:?}", result.err());
        let response = result.unwrap();

        assert_eq!(response.source_path, canonical.to_string_lossy());
        assert!(!response.converted, "MP4 should not need conversion");
        assert!(response.stream_url.starts_with("http://127.0.0.1:"));
        assert!(response.stream_url.contains("/video?v="));
        assert!(
            response.duration >= 1.5 && response.duration <= 2.5,
            "Duration should be ~2 seconds"
        );

        let ctrl = controller.lock().await;
        assert_eq!(ctrl.current_video, Some(canonical.clone()));
        assert_eq!(ctrl.last_play_path, Some(canonical));
    }

    #[tokio::test]
    async fn test_open_video_logic_non_web_format() {
        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let test_dir = TempDir::new().unwrap();
        let video_path = test_dir.path().join("test_video.mkv");
        create_test_video(&video_path, 2, "red").await;
        let canonical = std::fs::canonicalize(&video_path).unwrap();

        let (tx, mut rx) = progress_channel();
        let result =
            open_video_logic(controller.clone(), video_server.clone(), video_path, tx).await;

        assert!(result.is_ok(), "Should succeed: {:?}", result.err());
        let response = result.unwrap();

        assert_eq!(response.source_path, canonical.to_string_lossy());
        assert!(response.converted, "MKV should need conversion");
        assert!(response.play_path.ends_with(".converted.mp4"));
        assert!(response.stream_url.starts_with("http://127.0.0.1:"));
        assert!(response.stream_url.contains("/video?v="));
        assert!(
            response.duration >= 1.5 && response.duration <= 2.5,
            "Duration should be ~2 seconds"
        );

        let mut saw_completed = false;
        while let Some(status) = rx.recv().await {
            if matches!(status, ConversionStatus::Completed { .. }) {
                saw_completed = true;
            }
        }
        assert!(saw_completed, "Expected ConversionStatus::Completed event");

        let ctrl = controller.lock().await;
        assert_eq!(ctrl.current_video, Some(canonical));
    }

    #[tokio::test]
    async fn test_open_video_converts_mp4_with_unsupported_codec() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();
        let video_path = temp_dir.path().join("mpeg4-part2.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=160x120:d=2",
                "-c:v",
                "mpeg4",
            ])
            .arg(&video_path)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let canonical = std::fs::canonicalize(&video_path).unwrap();

        let (tx, _rx) = progress_channel();
        let response = open_video_logic(controller.clone(), video_server, video_path, tx)
            .await
            .unwrap();
        assert!(response.converted);
        assert!(response.play_path.ends_with(".converted.mp4"));
        assert_eq!(response.source_path, canonical.to_string_lossy());
        assert!(
            Converter::can_play_directly(std::path::Path::new(&response.play_path))
                .await
                .unwrap()
        );
        assert!(response.duration > 1.5 && response.duration < 2.5);

        let ctrl = controller.lock().await;
        assert_eq!(ctrl.current_video, Some(canonical));
        assert_eq!(ctrl.last_play_path, Some(PathBuf::from(response.play_path)));
        assert!(ctrl.active_conversion_abort.is_none());
    }

    #[tokio::test]
    async fn test_start_video_server_logic_no_video_loaded() {
        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let result = start_video_server_logic(controller, video_server).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "No video loaded");
    }

    #[tokio::test]
    async fn test_start_video_server_logic_uses_controller_play_path() {
        let (controller, temp_dir) = create_test_controller();
        let video_path = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_path, "fake video content").unwrap();

        {
            let mut ctrl = controller.lock().await;
            ctrl.last_play_path = Some(video_path);
        }

        let video_server = create_test_video_server();
        let result = start_video_server_logic(controller, video_server.clone()).await;

        assert!(result.is_ok(), "Should succeed: {:?}", result.err());
        let url = result.unwrap();

        let token = video_server.lock().await.token().to_string();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(url.contains(&format!("/{}/video?v=", token)));
    }

    #[tokio::test]
    async fn test_get_clips_logic_no_video_loaded() {
        let (controller, _temp_dir) = create_test_controller();

        let result = get_clips_logic(controller).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_save_settings_logic_with_output_dir() {
        let (controller, temp_dir) = create_test_controller();

        let output_dir = temp_dir.path().join("custom_output");
        std::fs::create_dir_all(&output_dir).unwrap();

        let settings = Settings {
            buffer_before: 3.0,
            buffer_after: 8.0,
            clip_key: "v".to_string(),
            output_dir: Some(output_dir.clone()),
            theme: crate::settings::Theme::Light,
        };

        let result = save_settings_logic(controller.clone(), settings).await;
        assert!(result.is_ok());

        let loaded = get_settings_logic(controller).await.unwrap();
        assert_eq!(loaded.buffer_before, 3.0);
        assert_eq!(loaded.buffer_after, 8.0);
        assert_eq!(loaded.clip_key, "v");
        assert_eq!(loaded.output_dir, Some(output_dir));
        assert_eq!(loaded.theme, crate::settings::Theme::Light);
    }

    #[tokio::test]
    async fn test_save_settings_logic_invalid_buffer_before() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: -1.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Buffer before"));
    }

    #[tokio::test]
    async fn test_save_settings_logic_invalid_buffer_after() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: -1.0,
            clip_key: "c".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Buffer after"));
    }

    #[tokio::test]
    async fn test_save_settings_logic_invalid_clip_key() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "ab".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Clip key"));
    }

    #[tokio::test]
    async fn test_save_settings_logic_buffer_too_large() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 120.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Buffer before"));
    }

    #[tokio::test]
    async fn test_save_settings_logic_empty_clip_key() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Clip key"));
    }

    #[tokio::test]
    async fn test_save_settings_logic_nonexistent_output_dir() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            output_dir: Some(PathBuf::from("/nonexistent/path/that/does/not/exist")),
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller, settings).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Output directory"));
    }

    #[tokio::test]
    async fn test_get_clips_logic_with_current_video() {
        let (controller, temp_dir) = create_test_controller();

        let video_path = temp_dir.path().join("test_video.mp4");
        create_test_video(&video_path, 2, "blue").await;

        {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(video_path);
        }

        let result = get_clips_logic(controller).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_save_settings_logic_max_valid_buffers() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 60.0,
            buffer_after: 60.0,
            clip_key: "c".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller.clone(), settings).await;
        assert!(result.is_ok());

        let loaded = get_settings_logic(controller).await.unwrap();
        assert_eq!(loaded.buffer_before, 60.0);
        assert_eq!(loaded.buffer_after, 60.0);
    }

    #[tokio::test]
    async fn test_save_settings_logic_zero_buffers() {
        let (controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 0.0,
            buffer_after: 0.0,
            clip_key: "c".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Dark,
        };

        let result = save_settings_logic(controller.clone(), settings).await;
        assert!(result.is_ok());

        let loaded = get_settings_logic(controller).await.unwrap();
        assert_eq!(loaded.buffer_before, 0.0);
        assert_eq!(loaded.buffer_after, 0.0);
    }

    #[tokio::test]
    async fn test_delete_clip_logic_nonexistent_clip() {
        let (controller, _temp_dir) = create_test_controller();

        let result = delete_clip_logic(controller, 999).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_open_video_logic_with_webm_format() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let video_path = temp_dir.path().join("test_video.webm");
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=green:s=320x240:d=2",
                "-c:v",
                "libvpx-vp9",
                "-t",
                "2",
                video_path.to_str().unwrap(),
            ])
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "Failed to create WebM test video");
        let canonical = std::fs::canonicalize(&video_path).unwrap();

        let (tx, _rx) = progress_channel();
        let result = open_video_logic(controller.clone(), video_server, video_path, tx).await;

        assert!(result.is_ok(), "Should succeed: {:?}", result.err());
        let response = result.unwrap();

        assert_eq!(response.source_path, canonical.to_string_lossy());
        assert!(!response.converted);
        assert!(response.stream_url.starts_with("http://127.0.0.1:"));
        assert!(response.duration >= 1.5 && response.duration <= 2.5);
    }

    #[tokio::test]
    async fn test_save_clip_logic_with_valid_video() {
        let (controller, temp_dir) = create_test_controller();

        let video_path = temp_dir.path().join("test_video.mp4");
        create_test_video(&video_path, 10, "red").await;
        let canonical = std::fs::canonicalize(&video_path).unwrap();

        {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(canonical.clone());
        }

        let result = save_clip_logic(controller.clone(), 5.0, 10.0).await;
        assert!(result.is_ok(), "save_clip_logic failed: {:?}", result.err());

        let clip = result.unwrap();
        assert!(clip.success);
        assert!(!clip.path.is_empty());
        assert!(std::path::Path::new(&clip.path).is_file());

        // Verify permit was released and clip was persisted in SQLite
        let mut ctrl = controller.lock().await;
        assert!(!ctrl.is_clipping());
        assert_eq!(ctrl.clip_semaphore.available_permits(), 1);
        assert_eq!(ctrl.clip_count, 1);

        let stored = ctrl.get_clips().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].clip_path, clip.path);
    }

    #[tokio::test]
    async fn test_save_clip_does_not_reuse_externally_deleted_history_path() {
        let (controller, temp_dir) = create_test_controller();
        let video_path = temp_dir.path().join("game.mp4");
        create_test_video(&video_path, 10, "red").await;
        {
            let mut ctrl = controller.lock().await;
            ctrl.current_video = Some(std::fs::canonicalize(video_path).unwrap());
        }

        let first = save_clip_logic(controller.clone(), 2.0, 10.0)
            .await
            .unwrap();
        let old_id = get_clips_logic(controller.clone()).await.unwrap()[0].id;
        std::fs::remove_file(&first.path).unwrap();

        // Save before a history refresh can prune the externally deleted file.
        let second = save_clip_logic(controller.clone(), 7.0, 10.0)
            .await
            .unwrap();
        assert_ne!(first.path, second.path);
        assert!(std::path::Path::new(&second.path).is_file());

        // Even a stale delete action from the old UI row must leave the new
        // highlight intact.
        delete_clip_logic(controller.clone(), old_id).await.unwrap();
        assert!(std::path::Path::new(&second.path).is_file());
        let clips = get_clips_logic(controller).await.unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].clip_path, second.path);
    }

    #[tokio::test]
    async fn test_prepare_editor_clip_timeout_clears_aborts_and_in_flight_paths() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let mkv_path = temp_dir.path().join("timeout_clip.mkv");
        create_test_video(&mkv_path, 2, "purple").await;

        let err = prepare_editor_clip_for_generation(
            controller.clone(),
            video_server,
            None,
            Some(mkv_path.to_string_lossy().to_string()),
            None,
            Duration::from_nanos(1),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(err, EditorClipPrepError::Infrastructure(ref msg) if msg.contains("timed out")),
            "expected Infrastructure timeout error, got {:?}",
            err
        );

        let ctrl = controller.lock().await;
        assert!(ctrl.active_editor_prep_aborts.is_empty());
        assert!(ctrl.in_flight_preview_paths.is_empty());
        assert!(ctrl.protected_cache_paths().is_empty());
    }

    #[tokio::test]
    async fn test_prepare_editor_clip_serializes_concurrent_same_cache_conversions() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let mkv_path = temp_dir.path().join("shared_clip.mkv");
        create_test_video(&mkv_path, 2, "cyan").await;
        let path_str = mkv_path.to_string_lossy().to_string();

        let (r1, r2) = tokio::join!(
            prepare_editor_clip_logic(
                controller.clone(),
                video_server.clone(),
                None,
                Some(path_str.clone()),
            ),
            prepare_editor_clip_logic(
                controller.clone(),
                video_server.clone(),
                None,
                Some(path_str),
            ),
        );

        let p1 = r1.expect("first concurrent prepare should succeed");
        let p2 = r2.expect("second concurrent prepare should succeed");
        assert_eq!(p1.asset_id, p2.asset_id);
        assert_eq!(p1.stream_url, p2.stream_url);

        let ctrl = controller.lock().await;
        assert!(ctrl.active_editor_prep_aborts.is_empty());
        assert!(ctrl.in_flight_preview_paths.is_empty());
        let reg = ctrl.registered_editor_assets.get(&p1.asset_id).unwrap();
        assert!(reg.preview_path.is_file());
    }

    #[tokio::test]
    async fn test_load_editor_draft_propagates_infrastructure_error_instead_of_missing() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let mkv_path = temp_dir.path().join("infra_fail.mkv");
        create_test_video(&mkv_path, 2, "orange").await;

        let source_key = temp_dir.path().join("game.mp4");
        std::fs::write(&source_key, b"game").unwrap();

        save_editor_draft_logic(
            controller.clone(),
            EditorDraft {
                source_video_path: source_key.to_string_lossy().to_string(),
                items: vec![crate::editor::EditorDraftItem {
                    clip_id: None,
                    source_path: mkv_path.to_string_lossy().to_string(),
                    trim_start: 0.0,
                    trim_end: 2.0,
                }],
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                transition_secs: 0.0,
                updated_at: None,
            },
        )
        .await
        .unwrap();

        // Point clips_dir at a non-existent nested path so preview conversion
        // fails with an infrastructure I/O error rather than missing clip.
        {
            let mut ctrl = controller.lock().await;
            ctrl.clips_dir = temp_dir.path().join("missing_parent").join("clips");
        }

        let err = load_editor_draft_logic(
            controller,
            video_server,
            Some(source_key.to_string_lossy().to_string()),
        )
        .await
        .unwrap_err();
        assert!(
            !err.is_empty(),
            "infrastructure error must propagate instead of fabricating missing: true"
        );
    }

    #[tokio::test]
    async fn test_save_editor_draft_rejects_invalid_trims() {
        let (controller, _temp_dir) = create_test_controller();

        for (trim_start, trim_end) in [
            (f64::NAN, 1.0),
            (0.0, f64::NAN),
            (f64::INFINITY, 1.0),
            (0.0, f64::INFINITY),
            (f64::NEG_INFINITY, 1.0),
            (-0.1, 1.0),
            (0.0, -0.5),
        ] {
            let err = save_editor_draft_logic(
                controller.clone(),
                EditorDraft {
                    source_video_path: GLOBAL_DRAFT_KEY.to_string(),
                    items: vec![crate::editor::EditorDraftItem {
                        clip_id: None,
                        source_path: "/tmp/clip.mp4".to_string(),
                        trim_start,
                        trim_end,
                    }],
                    preset_id: ExportPresetId::DesktopOriginal,
                    framing_mode: FramingMode::Letterbox,
                    transition_secs: 0.0,
                    updated_at: None,
                },
            )
            .await
            .unwrap_err();
            assert!(
                err.contains("invalid trim_"),
                "expected invalid trim error for ({:?}, {:?}), got {}",
                trim_start,
                trim_end,
                err
            );
        }
    }

    #[tokio::test]
    async fn test_load_editor_draft_resets_and_deletes_corrupt_json() {
        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        {
            let ctrl = controller.lock().await;
            ctrl.store
                .save_editor_draft(GLOBAL_DRAFT_KEY, "{not valid json or old enum")
                .unwrap();
        }

        let loaded = load_editor_draft_logic(
            controller.clone(),
            video_server,
            Some(GLOBAL_DRAFT_KEY.to_string()),
        )
        .await
        .expect("corrupt draft should recover cleanly with Ok(None)");
        assert!(loaded.is_none());

        let ctrl = controller.lock().await;
        assert!(
            ctrl.store
                .get_editor_draft(GLOBAL_DRAFT_KEY)
                .unwrap()
                .is_none(),
            "corrupt draft row must be deleted from SQLite"
        );
    }

    #[tokio::test]
    async fn test_normalize_draft_key_trims_global_and_clamps_transition_secs() {
        assert_eq!(
            normalize_draft_key(Some("  __global__  "), None),
            GLOBAL_DRAFT_KEY
        );

        let (controller, _temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        // Insert a draft with an out-of-range transition_secs directly in SQLite.
        let out_of_range = serde_json::json!({
            "source_video_path": "__global__",
            "items": [],
            "preset_id": "desktop_original",
            "framing_mode": "letterbox",
            "transition_secs": 99.5,
            "updated_at": null
        });
        {
            let ctrl = controller.lock().await;
            ctrl.store
                .save_editor_draft(GLOBAL_DRAFT_KEY, &out_of_range.to_string())
                .unwrap();
        }

        let loaded = load_editor_draft_logic(
            controller.clone(),
            video_server.clone(),
            Some(" __global__ ".to_string()),
        )
        .await
        .unwrap()
        .expect("draft should load");
        assert_eq!(loaded.source_video_path, GLOBAL_DRAFT_KEY);
        assert_eq!(loaded.transition_secs, MAX_TRANSITION_SECS);

        // Negative transition_secs clamps to 0.0.
        let negative = serde_json::json!({
            "source_video_path": "__global__",
            "items": [],
            "preset_id": "desktop_original",
            "framing_mode": "letterbox",
            "transition_secs": -5.0,
            "updated_at": null
        });
        {
            let ctrl = controller.lock().await;
            ctrl.store
                .save_editor_draft(GLOBAL_DRAFT_KEY, &negative.to_string())
                .unwrap();
        }
        let loaded_neg = load_editor_draft_logic(controller, video_server, None)
            .await
            .unwrap()
            .expect("draft should load");
        assert_eq!(loaded_neg.transition_secs, 0.0);
    }

    #[tokio::test]
    async fn test_export_video_timeout_bounds_cancel_wait_and_releases_permit() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let clip_path = temp_dir.path().join("clip.mp4");
        create_test_video(&clip_path, 2, "green").await;

        let prepared = prepare_editor_clip_logic(
            controller.clone(),
            video_server,
            None,
            Some(clip_path.to_string_lossy().to_string()),
        )
        .await
        .unwrap();

        let out_path = temp_dir.path().join("timed_out.mp4");
        let (tx, mut rx) = mpsc::channel::<ExportStatus>(64);
        let res = export_video_logic_with_timeouts(
            controller.clone(),
            ExportRequest {
                clips: vec![crate::editor::TimelineClipSpec {
                    asset_id: prepared.asset_id,
                    trim_start: 0.0,
                    trim_end: prepared.duration,
                }],
                preset_id: ExportPresetId::YouTube1080p,
                framing_mode: FramingMode::BlurFill,
                transition_secs: 0.0,
                output_path: out_path.to_string_lossy().to_string(),
            },
            tx,
            Duration::from_nanos(1),
            Duration::from_millis(50),
        )
        .await;

        assert!(res.is_err());
        assert!(res.unwrap_err().contains("timed out"));

        let mut saw_failed = false;
        let mut saw_completed = false;
        while let Some(status) = rx.recv().await {
            match status {
                ExportStatus::Failed(msg) if msg.contains("timed out") => saw_failed = true,
                ExportStatus::Completed(_) => saw_completed = true,
                _ => {}
            }
        }
        assert!(saw_failed, "timeout should emit ExportStatus::Failed");
        assert!(
            !saw_completed,
            "timed out export must not emit contradictory Completed event"
        );

        let ctrl = controller.lock().await;
        assert!(!ctrl.is_exporting());
        assert_eq!(ctrl.export_semaphore.available_permits(), 1);
        assert!(ctrl.active_export_cancel.is_none());
    }

    #[tokio::test]
    async fn test_load_editor_project_recovers_from_corrupt_json() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let source_path = temp_dir.path().join("game.mp4");
        std::fs::write(&source_path, "dummy").unwrap();
        let canonical_source = std::fs::canonicalize(&source_path)
            .unwrap()
            .to_string_lossy()
            .to_string();

        // Save an older valid project, then a newer corrupt project for the same source video.
        let valid_project = EditorProject {
            id: "proj_valid".to_string(),
            name: "Valid Reel".to_string(),
            source_video_path: Some(canonical_source.clone()),
            schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
            clips: Vec::new(),
            transitions: Vec::new(),
            audio_clips: Vec::new(),
            overlays: Vec::new(),
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            created_at: None,
            updated_at: None,
        };
        save_editor_project_logic(controller.clone(), valid_project)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(5)).await;
        {
            let ctrl = controller.lock().await;
            ctrl.store
                .save_editor_project(
                    "proj_corrupt_latest",
                    "Corrupt Reel",
                    Some(&canonical_source),
                    "{not valid json",
                )
                .unwrap();
        }

        // Auto-loading latest project for the source video removes the corrupt row and recovers `proj_valid`.
        let loaded = load_editor_project_logic(
            controller.clone(),
            video_server.clone(),
            None,
            Some(canonical_source.clone()),
        )
        .await
        .unwrap()
        .expect("should fall back to older valid project");
        assert_eq!(loaded.id, "proj_valid");
        {
            let ctrl = controller.lock().await;
            assert!(ctrl
                .store
                .get_editor_project("proj_corrupt_latest")
                .unwrap()
                .is_none());
        }

        // Loading an explicit corrupt project ID removes it and returns Ok(None) cleanly.
        {
            let ctrl = controller.lock().await;
            ctrl.store
                .save_editor_project("proj_corrupt_explicit", "Broken", None, "{bad")
                .unwrap();
        }
        let explicit = load_editor_project_logic(
            controller.clone(),
            video_server,
            Some("proj_corrupt_explicit".to_string()),
            None,
        )
        .await
        .unwrap();
        assert!(explicit.is_none());
        let ctrl = controller.lock().await;
        assert!(ctrl
            .store
            .get_editor_project("proj_corrupt_explicit")
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_export_nle_video_decodes_png_off_lock_and_cleans_up_on_invalid_png() {
        let (controller, temp_dir) = create_test_controller();
        let video_server = create_test_video_server();

        let clip_path = temp_dir.path().join("clip.mp4");
        create_test_video(&clip_path, 1, "blue").await;

        let prepared = prepare_editor_clip_logic(
            controller.clone(),
            video_server,
            None,
            Some(clip_path.to_string_lossy().to_string()),
        )
        .await
        .unwrap();

        let out_path = temp_dir.path().join("bad_overlay.mp4");
        let (tx, _rx) = mpsc::channel::<ExportStatus>(16);
        let res = export_nle_video_logic(
            controller.clone(),
            NleExportRequest {
                clips: vec![crate::editor::NleClipSpec {
                    asset_id: prepared.asset_id,
                    trim_start: 0.0,
                    trim_end: prepared.duration,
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
                }],
                transitions: Vec::new(),
                audio_clips: Vec::new(),
                overlays: vec![ExportOverlaySpec::RasterizedPng {
                    start_time: 0.0,
                    end_time: 0.5,
                    opacity: 1.0,
                    png_base64: "data:image/png;base64,not-valid-base64!!!".to_string(),
                }],
                preset_id: ExportPresetId::YouTube1080p,
                framing_mode: FramingMode::Letterbox,
                custom_export: None,
                output_path: out_path.to_string_lossy().to_string(),
            },
            tx,
        )
        .await;

        let err = res.expect_err("invalid overlay base64 must fail");
        assert!(
            err.contains("Overlay #1:"),
            "unexpected error message: {}",
            err
        );

        let ctrl = controller.lock().await;
        assert!(!ctrl.is_exporting());
        assert_eq!(ctrl.export_semaphore.available_permits(), 1);
        assert!(ctrl.active_export_cancel.is_none());
    }
}
