use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{watch, Mutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::AbortHandle;

use crate::clipper::Clipper;
use crate::editor::{AudioProbeInfo, ImageProbeInfo, MediaProbeInfo};
use crate::error::{AppError, AppResult};
use crate::settings::Settings;
use crate::storage::{Clip, ClipStore};
use crate::voiceover::VoiceoverRecorderHandle;

/// Backend-verified clip or external media asset registered for the Video Editor.
#[derive(Debug, Clone)]
pub struct RegisteredEditorAsset {
    pub asset_id: String,
    pub clip_id: Option<i64>,
    pub source_path: PathBuf,
    pub preview_path: PathBuf,
    pub stream_url: String,
    pub probe: MediaProbeInfo,
}

/// Backend-verified external audio asset registered for the Video Editor (`GE4`, `GE6`).
#[derive(Debug, Clone)]
pub struct RegisteredAudioAsset {
    pub asset_id: String,
    pub source_path: PathBuf,
    pub preview_path: PathBuf,
    pub stream_url: String,
    pub probe: AudioProbeInfo,
}

/// Backend-verified external image/logo overlay asset registered for the Video Editor (`GE5`).
#[derive(Debug, Clone)]
pub struct RegisteredImageAsset {
    pub asset_id: String,
    pub source_path: PathBuf,
    pub stream_url: String,
    pub probe: ImageProbeInfo,
}

/// Backend-verified cached thumbnail strip registered for `VideoServer` streaming (`GE6`).
#[derive(Debug, Clone)]
pub struct RegisteredThumbnailAsset {
    pub asset_id: String,
    pub cache_path: PathBuf,
    pub stream_url: String,
}

/// Lifecycle phase of an active in-app voiceover recording session.
pub enum VoiceoverSessionState {
    Starting,
    Recording { handle: VoiceoverRecorderHandle },
    Stopping,
}

/// Pre-reserved voiceover session tracked across startup, live capture, and finalization.
pub struct ActiveVoiceoverSession {
    pub session_id: u64,
    pub editor_generation: u64,
    pub cancel_flag: Arc<AtomicBool>,
    pub state: VoiceoverSessionState,
    /// Held until capture/finalization cleanup finishes and `active_voiceover` is cleared.
    pub _permit: OwnedSemaphorePermit,
}

static WRITE_PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Central orchestrator that owns all backend components.
///
/// The controller is the single entry point for every high-level operation
/// (opening a video, saving a clip, etc.). The GUI/frontend never touches
/// Clipper, Settings, or ClipStore directly — it always goes through the controller.
pub struct Controller {
    pub clipper: Clipper,
    pub settings: Settings,
    pub store: ClipStore,
    pub current_video: Option<PathBuf>,
    pub clip_count: i32,
    pub clips_dir: PathBuf,
    /// Managed directory for user-recorded voiceover WAV files (`<config_dir>/voiceovers/`),
    /// exempt from 7-day converted-clip cache cleanup. Created lazily on first recording.
    pub voiceovers_dir: PathBuf,
    pub config_path: PathBuf,
    /// Path of the file currently being played back (the converted MP4 when a
    /// conversion happened, otherwise the source). The background cleanup task
    /// reads this so it never deletes a converted file the user is watching.
    pub last_play_path: Option<PathBuf>,
    /// Single-permit semaphore serializing clip extraction. Replaces the
    /// former `is_clipping: bool` flag so permits are released automatically
    /// via RAII across panics, early returns, and future cancellations.
    pub clip_semaphore: Arc<Semaphore>,
    /// Monotonic generation counter incremented on every `open_video` call so
    /// stale conversions cannot overwrite a newer opened video in Phase 3.
    pub open_generation: u64,
    /// Abort handle for current media probing/conversion so a newer
    /// `open_video` call cancels stale work immediately.
    pub active_conversion_abort: Option<AbortHandle>,
    /// Single-permit semaphore serializing video editor exports.
    pub export_semaphore: Arc<Semaphore>,
    /// Cancellation signal for the running export.
    pub active_export_cancel: Option<watch::Sender<bool>>,
    pub(crate) editor_generation: u64,
    /// Monotonic ID generator for active editor clip preparation tasks.
    pub(crate) next_editor_prep_id: u64,
    /// Abort handles for in-flight editor clip preparation tasks so
    /// `release_editor_assets()` cancels them immediately.
    pub(crate) active_editor_prep_aborts: HashMap<u64, AbortHandle>,
    /// Reference-counted cache output paths currently being probed or converted
    /// in Phase 2 (before Phase 3 registration). Included in
    /// `protected_cache_paths()` so background cleanup never deletes them.
    pub(crate) in_flight_preview_paths: HashMap<PathBuf, usize>,
    /// Per-cache-output-path async locks serializing concurrent conversions
    /// targeting the same `.converted.mp4` file across `open_video` and editor
    /// clip preparation. Stored as `Weak` so idle entries are pruned.
    pub(crate) conversion_locks: HashMap<PathBuf, Weak<Mutex<()>>>,
    /// Backend-authoritative registry mapping opaque `asset_id`s to clip paths
    /// and probed metadata for editor preview and export.
    pub registered_editor_assets: HashMap<String, RegisteredEditorAsset>,
    /// Bounded semaphore limiting concurrent FFmpeg media-analysis workers
    /// (thumbnail strips & waveform peak extraction) (`GE6`).
    pub media_analysis_semaphore: Arc<Semaphore>,
    /// Backend-authoritative registry for external audio track assets (`GE4`).
    pub registered_audio_assets: HashMap<String, RegisteredAudioAsset>,
    /// Backend-authoritative registry for external image/logo overlay assets (`GE5`).
    pub registered_image_assets: HashMap<String, RegisteredImageAsset>,
    /// Backend-authoritative registry for active thumbnail strip cache assets (`GE6`).
    pub registered_thumbnail_assets: HashMap<String, RegisteredThumbnailAsset>,
    /// Single-permit semaphore serializing voiceover recording sessions and enabling
    /// deterministic drain on cancel, editor close, and window shutdown.
    pub voiceover_semaphore: Arc<Semaphore>,
    pub(crate) next_voiceover_session_id: u64,
    pub(crate) active_voiceover: Option<ActiveVoiceoverSession>,
    /// Set during window close to reject new voiceover recordings and exports
    /// while in-flight work drains and the frontend flushes project saves.
    pub is_shutting_down: bool,
}

impl Controller {
    /// Load the normal profile, or an explicitly isolated profile for native QA.
    /// `BUZZERCUT_PROFILE_DIR` must be an absolute path and takes precedence over
    /// legacy-profile discovery. An invalid override never falls back to real data.
    pub fn new() -> AppResult<Self> {
        Self::from_profile_override(std::env::var_os("BUZZERCUT_PROFILE_DIR").map(PathBuf::from))
    }

    fn from_profile_override(profile_dir: Option<PathBuf>) -> AppResult<Self> {
        let base_dir = match profile_dir {
            Some(path) if path.is_absolute() => path,
            Some(_) => {
                return Err(AppError::Validation(
                    "BUZZERCUT_PROFILE_DIR must be an absolute, non-empty directory path".into(),
                ));
            }
            None => crate::util::app_config_dir()?,
        };
        Self::from_config_dir(&base_dir)
    }

    pub(crate) fn from_config_dir(base_dir: &Path) -> AppResult<Self> {
        Self::with_paths(
            base_dir.join("config.json"),
            base_dir.join("clips.db"),
            base_dir.join("clips"),
        )
    }

    /// Create a controller with explicit paths for config, SQLite DB, and
    /// converted clips cache. Used by both `Controller::new()` and tests for
    /// complete isolation from the user's real config directory.
    pub fn with_paths(
        config_path: PathBuf,
        db_path: PathBuf,
        clips_dir: PathBuf,
    ) -> AppResult<Self> {
        let settings = Settings::load_with_path(&config_path)?;
        let store = ClipStore::with_path(&db_path)?;
        let clipper = Clipper::new(settings.buffer_before, settings.buffer_after);

        if !clips_dir.exists() {
            std::fs::create_dir_all(&clips_dir).map_err(AppError::Io)?;
        }

        let voiceovers_dir = clips_dir.parent().unwrap_or(&clips_dir).join("voiceovers");

        Ok(Self {
            clipper,
            settings,
            store,
            current_video: None,
            clip_count: 0,
            clips_dir,
            voiceovers_dir,
            config_path,
            last_play_path: None,
            clip_semaphore: Arc::new(Semaphore::new(1)),
            open_generation: 0,
            active_conversion_abort: None,
            export_semaphore: Arc::new(Semaphore::new(1)),
            active_export_cancel: None,
            editor_generation: 0,
            next_editor_prep_id: 0,
            active_editor_prep_aborts: HashMap::new(),
            in_flight_preview_paths: HashMap::new(),
            conversion_locks: HashMap::new(),
            registered_editor_assets: HashMap::new(),
            media_analysis_semaphore: Arc::new(Semaphore::new(3)),
            registered_audio_assets: HashMap::new(),
            registered_image_assets: HashMap::new(),
            registered_thumbnail_assets: HashMap::new(),
            voiceover_semaphore: Arc::new(Semaphore::new(1)),
            next_voiceover_session_id: 0,
            active_voiceover: None,
            is_shutting_down: false,
        })
    }

    /// Returns true if a clip extraction currently holds the clip permit.
    pub fn is_clipping(&self) -> bool {
        self.clip_semaphore.available_permits() == 0
    }

    /// Returns true if a highlight reel export currently holds the export permit.
    pub fn is_exporting(&self) -> bool {
        self.export_semaphore.available_permits() == 0
    }

    /// Returns true if a voiceover recording session is starting, recording, or finalizing.
    pub fn is_recording_voiceover(&self) -> bool {
        self.active_voiceover.is_some() || self.voiceover_semaphore.available_permits() == 0
    }

    /// Returns true if an active voiceover session has been signalled to cancel.
    pub fn is_voiceover_cancelling(&self) -> bool {
        self.active_voiceover
            .as_ref()
            .is_some_and(|session| session.cancel_flag.load(Ordering::Acquire))
    }

    /// Monotonic generation counter incremented each time editor assets are released.
    pub fn editor_generation(&self) -> u64 {
        self.editor_generation
    }

    /// Return all cached playback/preview paths currently in use by the active
    /// Clipping player, an open Video Editor session, or in-flight Phase 2
    /// conversions so background cleanup never deletes them mid-use.
    pub fn protected_cache_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::with_capacity(
            1 + self.registered_editor_assets.len()
                + self.registered_audio_assets.len()
                + self.registered_thumbnail_assets.len()
                + self.in_flight_preview_paths.len(),
        );
        if let Some(ref play_path) = self.last_play_path {
            paths.push(play_path.clone());
        }
        for asset in self.registered_editor_assets.values() {
            paths.push(asset.preview_path.clone());
        }
        for audio in self.registered_audio_assets.values() {
            paths.push(audio.preview_path.clone());
        }
        for thumb in self.registered_thumbnail_assets.values() {
            paths.push(thumb.cache_path.clone());
        }
        for path in self.in_flight_preview_paths.keys() {
            paths.push(path.clone());
        }
        paths
    }

    /// Register an abort handle for an active editor clip preparation task and
    /// return its unique tracking ID.
    pub(crate) fn register_editor_prep_abort(&mut self, abort: AbortHandle) -> u64 {
        self.next_editor_prep_id = self.next_editor_prep_id.wrapping_add(1);
        let id = self.next_editor_prep_id;
        self.active_editor_prep_aborts.insert(id, abort);
        id
    }

    /// Remove a completed/cancelled editor clip preparation abort handle.
    pub(crate) fn unregister_editor_prep_abort(&mut self, id: u64) {
        self.active_editor_prep_aborts.remove(&id);
    }

    /// Increment the in-flight protection refcount for a cache output path
    /// spanning Phase 2 conversion through Phase 3 registration.
    pub(crate) fn track_in_flight_preview_path(&mut self, path: &Path) -> PathBuf {
        let key = normalize_cache_path(path);
        *self.in_flight_preview_paths.entry(key.clone()).or_insert(0) += 1;
        key
    }

    /// Decrement the in-flight protection refcount for a cache output path.
    pub(crate) fn untrack_in_flight_preview_path(&mut self, path: &Path) {
        let key = normalize_cache_path(path);
        if let Some(count) = self.in_flight_preview_paths.get_mut(&key) {
            if *count <= 1 {
                self.in_flight_preview_paths.remove(&key);
            } else {
                *count -= 1;
            }
        }
    }

    /// Obtain (or create) the per-path async mutex serializing conversions
    /// targeting the same `.converted.mp4` cache path.
    pub(crate) fn conversion_lock_for(&mut self, output_path: &Path) -> Arc<Mutex<()>> {
        let key = normalize_cache_path(output_path);
        self.conversion_locks
            .retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = self.conversion_locks.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(Mutex::new(()));
        self.conversion_locks.insert(key, Arc::downgrade(&lock));
        lock
    }

    /// Clear registered editor preview assets and abort all in-flight editor
    /// clip preparations when closing the Video Editor so orphaned FFmpeg
    /// transcodes stop immediately and unused previews can expire.
    pub fn release_editor_assets(&mut self) {
        self.editor_generation = self.editor_generation.wrapping_add(1);
        for (_, abort) in self.active_editor_prep_aborts.drain() {
            abort.abort();
        }
        if let Some(ref session) = self.active_voiceover {
            session.cancel_flag.store(true, Ordering::Release);
        }
        self.registered_editor_assets.clear();
        self.registered_audio_assets.clear();
        self.registered_image_assets.clear();
        self.registered_thumbnail_assets.clear();
    }

    /// Update application settings with validation.
    ///
    /// Normalizes `output_dir`, validates finite buffer values (0-60 seconds),
    /// `clip_key` (single non-control, non-whitespace Unicode scalar, not `o`/`O`),
    /// and `output_dir` (must exist and be writable if specified).
    /// Persists to disk before mutating in-memory `clipper` and `settings`.
    pub fn update_settings(&mut self, mut new_settings: Settings) -> AppResult<()> {
        new_settings.normalize_output_dir();

        // Validate finite buffer values in [0.0, 60.0]
        if !(0.0..=60.0).contains(&new_settings.buffer_before) {
            return Err(AppError::Validation(
                "Buffer before must be 0-60 seconds".into(),
            ));
        }
        if !(0.0..=60.0).contains(&new_settings.buffer_after) {
            return Err(AppError::Validation(
                "Buffer after must be 0-60 seconds".into(),
            ));
        }

        // Validate clip_key: 1 Unicode scalar, not control, not whitespace, not 'o'/'O'
        let mut chars = new_settings.clip_key.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) => {
                if ch.is_control() || ch.is_whitespace() {
                    return Err(AppError::Validation(
                        "Clip key must be a single non-whitespace printable character".into(),
                    ));
                }
                if ch.eq_ignore_ascii_case(&'o') {
                    return Err(AppError::Validation(
                        "Clip key cannot be 'o' (conflicts with Open Video shortcut)".into(),
                    ));
                }
            }
            _ => {
                return Err(AppError::Validation(
                    "Clip key must be a single character".into(),
                ));
            }
        }

        // Validate output_dir if specified
        if let Some(ref output_dir) = new_settings.output_dir {
            if !output_dir.exists() {
                return Err(AppError::Validation(format!(
                    "Output directory does not exist: {}",
                    output_dir.display()
                )));
            }
            if !output_dir.is_dir() {
                return Err(AppError::Validation(format!(
                    "Output path is not a directory: {}",
                    output_dir.display()
                )));
            }
            verify_dir_writable(output_dir)?;
        }

        // Persist to disk BEFORE mutating in-memory state so a write failure
        // never leaves `clipper` and `settings` out of sync.
        new_settings.save_to_path(&self.config_path)?;
        self.clipper = Clipper::new(new_settings.buffer_before, new_settings.buffer_after);
        self.settings = new_settings;

        Ok(())
    }

    /// Fetch clips for a given video path, pruning only entries whose files are
    /// confirmed missing (`NotFound` while the parent directory still exists) in
    /// a single SQLite transaction. Does not mutate `Controller` fields.
    pub(crate) fn fetch_clips_for_video(&self, video_path: &Path) -> AppResult<Vec<Clip>> {
        let video_path_str = video_path
            .to_str()
            .ok_or_else(|| AppError::Clip("Video path contains non-UTF8 characters".to_string()))?;
        let clips = self.store.get_clips_for_video(video_path_str)?;

        let mut valid_clips = Vec::with_capacity(clips.len());
        let mut stale_ids = Vec::new();

        for clip in clips {
            let clip_path = Path::new(&clip.clip_path);
            match std::fs::metadata(clip_path) {
                Ok(meta) if meta.is_file() => {
                    valid_clips.push(clip);
                }
                Ok(_) => {
                    // Path exists but is not a regular file; omit without pruning DB row.
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let parent_exists = clip_path.parent().map(|p| p.exists()).unwrap_or(false);
                    if parent_exists {
                        stale_ids.push(clip.id);
                    } else {
                        // Parent directory is missing (e.g. unmounted external drive);
                        // preserve the DB entry so history is not wiped.
                        valid_clips.push(clip);
                    }
                }
                Err(e) => {
                    // Transient I/O or permission error — preserve DB history.
                    eprintln!(
                        "[controller] Could not inspect clip {}: {}",
                        clip_path.display(),
                        e
                    );
                    valid_clips.push(clip);
                }
            }
        }

        if !stale_ids.is_empty() {
            if let Err(e) = self.store.delete_clips(&stale_ids) {
                eprintln!("[controller] Failed to prune stale clip entries: {}", e);
            }
        }

        Ok(valid_clips)
    }

    /// Fetch clips across all videos in history, applying the same stale-file
    /// pruning semantics as `fetch_clips_for_video`.
    pub fn fetch_all_clips(&self) -> AppResult<Vec<Clip>> {
        let clips = self.store.get_all_clips()?;
        let mut valid_clips = Vec::with_capacity(clips.len());
        let mut stale_ids = Vec::new();

        for clip in clips {
            let clip_path = Path::new(&clip.clip_path);
            match std::fs::metadata(clip_path) {
                Ok(meta) if meta.is_file() => valid_clips.push(clip),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let parent_exists = clip_path.parent().map(|p| p.exists()).unwrap_or(false);
                    if parent_exists {
                        stale_ids.push(clip.id);
                    } else {
                        valid_clips.push(clip);
                    }
                }
                Err(e) => {
                    eprintln!(
                        "[controller] Could not inspect clip {}: {}",
                        clip_path.display(),
                        e
                    );
                    valid_clips.push(clip);
                }
            }
        }

        if !stale_ids.is_empty() {
            if let Err(e) = self.store.delete_clips(&stale_ids) {
                eprintln!("[controller] Failed to prune stale clip entries: {}", e);
            }
        }

        Ok(valid_clips)
    }

    /// Return all saved clips for the currently loaded video.
    ///
    /// Returns an empty vec if no video is loaded. Automatically prunes clips
    /// confirmed deleted from an existing directory and updates `clip_count`.
    pub fn get_clips(&mut self) -> AppResult<Vec<Clip>> {
        if let Some(video_path) = self.current_video.clone() {
            let valid_clips = self.fetch_clips_for_video(&video_path)?;

            // Numbering uses existing files and reserved paths in history, not
            // clip_count. This count is only used for diagnostics.
            self.clip_count = valid_clips.len() as i32;

            Ok(valid_clips)
        } else {
            Ok(Vec::new())
        }
    }

    /// Delete a clip by ID — looks up the authoritative clip path in SQLite,
    /// removes that file from disk (ignoring only `NotFound`), then deletes
    /// the DB row.
    pub fn delete_clip(&self, id: i64) -> AppResult<()> {
        let Some(clip) = self.store.get_clip_by_id(id)? else {
            return Ok(());
        };

        match std::fs::remove_file(&clip.clip_path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                eprintln!(
                    "[controller] Failed to remove clip file {}: {}",
                    clip.clip_path, e
                );
                return Err(AppError::Io(e));
            }
        }

        self.store.delete_clip(id)
    }
}

/// Normalize a cache file path for consistent map keys even before the target
/// file or intermediate cache subdirectories exist on disk by canonicalizing the
/// deepest existing ancestor directory and re-attaching the remaining suffix.
pub(crate) fn normalize_cache_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut suffix_parts = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix_parts.push(name.to_os_string());
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(mut canon_ancestor) = std::fs::canonicalize(parent) {
            for part in suffix_parts.into_iter().rev() {
                canon_ancestor.push(part);
            }
            return canon_ancestor;
        }
        cur = parent;
    }
    path.to_path_buf()
}

/// Probe directory writability using a unique `create_new(true)` temporary file
/// so we never truncate or unlink any user file (such as an existing `.write_test`)
/// or follow an existing symlink.
fn verify_dir_writable(output_dir: &Path) -> AppResult<()> {
    let pid = std::process::id();
    let seq = WRITE_PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut last_err = None;
    for attempt in 0..8u32 {
        let probe_path = output_dir.join(format!(
            ".buzzercut_write_probe_{}_{}_{}_{}",
            pid, seq, nanos, attempt
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_path)
        {
            Ok(file) => {
                drop(file);
                if let Err(e) = std::fs::remove_file(&probe_path) {
                    eprintln!(
                        "[controller] Failed to clean up write probe {}: {}",
                        probe_path.display(),
                        e
                    );
                }
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                last_err = Some(e);
                continue;
            }
            Err(e) => {
                return Err(AppError::Validation(format!(
                    "Output directory is not writable: {}",
                    e
                )));
            }
        }
    }

    Err(AppError::Validation(format!(
        "Output directory is not writable: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "could not create probe file".to_string())
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_profile_override_rejects_invalid_paths_without_fallback() {
        for path in [PathBuf::new(), PathBuf::from("relative-profile")] {
            let result = Controller::from_profile_override(Some(path));
            assert!(matches!(result, Err(AppError::Validation(ref message))
                if message.contains("BUZZERCUT_PROFILE_DIR")));
        }
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("file");
        std::fs::write(&file, b"sentinel").unwrap();
        assert!(Controller::from_profile_override(Some(file.clone())).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"sentinel");
    }

    #[test]
    fn test_profile_override_native_entrypoint_keeps_all_state_in_one_root() {
        // Exercise the actual environment-reading constructor in a child process
        // so parallel tests never mutate the process-wide environment.
        if std::env::var_os("BUZZERCUT_PROFILE_TEST_CHILD").is_some() {
            let profile = PathBuf::from(std::env::var_os("BUZZERCUT_PROFILE_DIR").unwrap());
            let mut controller = Controller::new().unwrap();
            assert_eq!(controller.config_path, profile.join("config.json"));
            assert_eq!(controller.clips_dir, profile.join("clips"));
            assert!(profile.join("clips.db").is_file());
            let settings = Settings {
                clip_key: "v".into(),
                ..Settings::default()
            };
            controller.update_settings(settings.clone()).unwrap();
            controller
                .store
                .save_editor_project("qa", "Isolated QA", None, "{}")
                .unwrap();
            let cache = crate::editor::media_cache::editor_cache_dir(&controller.clips_dir);
            std::fs::create_dir_all(&cache).unwrap();
            std::fs::write(cache.join("probe.peaks.json"), b"[0]").unwrap();
            drop(controller);
            let reopened = Controller::new().unwrap();
            assert_eq!(reopened.settings, settings);
            assert!(reopened.store.get_editor_project("qa").unwrap().is_some());
            println!("ISOLATED_PROFILE_OK {}", profile.display());
            return;
        }
        let temp = TempDir::new().unwrap();
        let profile = temp.path().join("isolated profile");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "controller::tests::test_profile_override_native_entrypoint_keeps_all_state_in_one_root", "--nocapture"])
            .env("BUZZERCUT_PROFILE_DIR", &profile)
            .env("BUZZERCUT_PROFILE_TEST_CHILD", "1")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("ISOLATED_PROFILE_OK"));
        assert!(profile
            .join("clips/editor_cache/probe.peaks.json")
            .is_file());
    }

    fn create_test_controller() -> (Controller, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("config.json");
        let db_path = temp_dir.path().join("test_clips.db");
        let clips_dir = temp_dir.path().join("clips");

        let controller = Controller::with_paths(config_path, db_path, clips_dir).unwrap();
        (controller, temp_dir)
    }

    #[test]
    fn test_update_settings_valid_buffers() {
        let (mut controller, _temp_dir) = create_test_controller();

        let new_settings = Settings {
            buffer_before: 10.0,
            buffer_after: 15.0,
            clip_key: "x".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(new_settings);
        assert!(result.is_ok());
        assert_eq!(controller.settings.buffer_before, 10.0);
        assert_eq!(controller.settings.buffer_after, 15.0);
        assert_eq!(controller.settings.clip_key, "x");
    }

    #[test]
    fn test_update_settings_invalid_buffer_before() {
        let (mut controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: -1.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("Buffer before"));

        let settings = Settings {
            buffer_before: 61.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("Buffer before"));
    }

    #[test]
    fn test_update_settings_rejects_nan_and_infinity() {
        let (mut controller, _temp_dir) = create_test_controller();

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let s1 = Settings {
                buffer_before: bad,
                ..Settings::default()
            };
            assert!(
                matches!(controller.update_settings(s1), Err(AppError::Validation(_))),
                "buffer_before={:?} should be rejected",
                bad
            );

            let s2 = Settings {
                buffer_after: bad,
                ..Settings::default()
            };
            assert!(
                matches!(controller.update_settings(s2), Err(AppError::Validation(_))),
                "buffer_after={:?} should be rejected",
                bad
            );
        }
    }

    #[test]
    fn test_update_settings_invalid_buffer_after() {
        let (mut controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: -5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("Buffer after"));
    }

    #[test]
    fn test_update_settings_invalid_clip_key_empty() {
        let (mut controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("single character"));
    }

    #[test]
    fn test_update_settings_invalid_clip_key_multiple_chars() {
        let (mut controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "ab".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: None,
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("single character"));
    }

    #[test]
    fn test_update_settings_rejects_control_whitespace_and_open_key() {
        let (mut controller, _temp_dir) = create_test_controller();

        for bad_key in ["\n", "\t", "\0", "\x1b", " ", "o", "O"] {
            let settings = Settings {
                clip_key: bad_key.to_string(),
                ..Settings::default()
            };
            assert!(
                matches!(
                    controller.update_settings(settings),
                    Err(AppError::Validation(_))
                ),
                "clip_key={:?} should be rejected",
                bad_key
            );
        }

        // Single non-ASCII scalar should be accepted
        let unicode_ok = Settings {
            clip_key: "é".to_string(),
            ..Settings::default()
        };
        assert!(controller.update_settings(unicode_ok).is_ok());
    }

    #[test]
    fn test_update_settings_normalizes_empty_and_whitespace_output_dir() {
        let (mut controller, _temp_dir) = create_test_controller();

        for raw in ["", "   ", "\t "] {
            let settings = Settings {
                output_dir: Some(PathBuf::from(raw)),
                ..Settings::default()
            };
            assert!(controller.update_settings(settings).is_ok());
            assert_eq!(controller.settings.output_dir, None);
        }
    }

    #[test]
    fn test_update_settings_preserves_existing_dot_write_test_file() {
        let (mut controller, temp_dir) = create_test_controller();
        let output_dir = temp_dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();

        let sentinel = output_dir.join(".write_test");
        std::fs::write(&sentinel, "do not touch").unwrap();

        let settings = Settings {
            output_dir: Some(output_dir),
            ..Settings::default()
        };
        controller.update_settings(settings).unwrap();

        assert!(sentinel.exists(), ".write_test must not be deleted");
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "do not touch");
    }

    #[test]
    fn test_update_settings_save_failure_does_not_mutate_state() {
        let (mut controller, temp_dir) = create_test_controller();
        // Point config_path at an existing directory so rename/save fails
        let bad_config = temp_dir.path().join("config_is_a_dir");
        std::fs::create_dir_all(&bad_config).unwrap();
        controller.config_path = bad_config;

        let new_settings = Settings {
            buffer_before: 25.0,
            buffer_after: 30.0,
            clip_key: "z".to_string(),
            output_dir: None,
            theme: crate::settings::Theme::Light,
        };

        let result = controller.update_settings(new_settings);
        assert!(result.is_err());

        // Neither settings nor clipper should have been mutated
        assert_eq!(controller.settings.buffer_before, 5.0);
        assert_eq!(controller.settings.buffer_after, 5.0);
        assert_eq!(controller.settings.clip_key, "c");
        assert_eq!(controller.clipper.buffer_before, 5.0);
        assert_eq!(controller.clipper.buffer_after, 5.0);
    }

    #[test]
    fn test_update_settings_output_dir_nonexistent() {
        let (mut controller, _temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: Some(PathBuf::from("/nonexistent/directory")),
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("does not exist"));
    }

    #[test]
    fn test_update_settings_output_dir_valid() {
        let (mut controller, temp_dir) = create_test_controller();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: Some(temp_dir.path().to_path_buf()),
        };

        let result = controller.update_settings(settings);
        assert!(result.is_ok());
    }

    #[test]
    fn test_update_settings_output_dir_not_a_directory() {
        let (mut controller, temp_dir) = create_test_controller();

        let file_path = temp_dir.path().join("not_a_dir.txt");
        std::fs::write(&file_path, "content").unwrap();

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: Some(file_path),
        };

        let result = controller.update_settings(settings);
        assert!(matches!(result, Err(AppError::Validation(_))));
        assert!(result.unwrap_err().to_string().contains("not a directory"));
    }

    #[test]
    fn test_update_settings_output_dir_not_writable() {
        let (mut controller, temp_dir) = create_test_controller();

        let readonly_dir = temp_dir.path().join("readonly");
        std::fs::create_dir(&readonly_dir).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o555);
            std::fs::set_permissions(&readonly_dir, perms).unwrap();
        }

        let settings = Settings {
            buffer_before: 5.0,
            buffer_after: 5.0,
            clip_key: "c".to_string(),
            theme: crate::settings::Theme::Dark,
            output_dir: Some(readonly_dir.clone()),
        };

        let result = controller.update_settings(settings);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&readonly_dir, perms).unwrap();
        }

        #[cfg(unix)]
        {
            assert!(matches!(result, Err(AppError::Validation(_))));
            assert!(result.unwrap_err().to_string().contains("not writable"));
        }

        #[cfg(not(unix))]
        {
            let _ = result;
        }
    }

    #[test]
    fn test_get_clips_no_video_loaded() {
        let (mut controller, _temp_dir) = create_test_controller();

        let clips = controller.get_clips().unwrap();
        assert_eq!(clips.len(), 0);
    }

    #[test]
    fn test_delete_clip_removes_file_and_db_entry() {
        let (controller, temp_dir) = create_test_controller();

        let clip_file = temp_dir.path().join("test_clip.mp4");
        std::fs::write(&clip_file, "fake video data").unwrap();
        assert!(clip_file.exists());

        let video_path = "/test/video.mp4";
        let clip = controller
            .store
            .add_clip(video_path, clip_file.to_str().unwrap(), 10.0, 20.0)
            .unwrap();

        controller.delete_clip(clip.id).unwrap();

        assert!(!clip_file.exists());
        let remaining = controller.store.get_clips_for_video(video_path).unwrap();
        assert_eq!(remaining.len(), 0);
    }

    #[test]
    fn test_delete_clip_handles_missing_file() {
        let (controller, _temp_dir) = create_test_controller();

        let video_path = "/test/video.mp4";
        let clip = controller
            .store
            .add_clip(video_path, "/nonexistent/clip.mp4", 10.0, 20.0)
            .unwrap();

        let result = controller.delete_clip(clip.id);
        assert!(result.is_ok());

        let remaining = controller.store.get_clips_for_video(video_path).unwrap();
        assert_eq!(remaining.len(), 0);
    }

    #[test]
    fn test_delete_clip_preserves_db_row_on_fs_error() {
        let (controller, temp_dir) = create_test_controller();

        // Point clip_path at a directory so `std::fs::remove_file` fails with a real FS error
        let dir_path = temp_dir.path().join("cannot_unlink_dir");
        std::fs::create_dir(&dir_path).unwrap();

        let video_path = "/test/video.mp4";
        let clip = controller
            .store
            .add_clip(video_path, dir_path.to_str().unwrap(), 10.0, 20.0)
            .unwrap();

        let result = controller.delete_clip(clip.id);
        assert!(result.is_err(), "FS error must be propagated");

        // DB row must remain intact when file removal fails
        let fetched = controller.store.get_clip_by_id(clip.id).unwrap();
        assert!(fetched.is_some());
    }

    #[test]
    fn test_get_clips_with_video_loaded() {
        let (mut controller, temp_dir) = create_test_controller();

        let video_file = temp_dir.path().join("test_video.mp4");
        let clip1_file = temp_dir.path().join("clip1.mp4");
        let clip2_file = temp_dir.path().join("clip2.mp4");

        std::fs::write(&video_file, "fake video").unwrap();
        std::fs::write(&clip1_file, "clip1 data").unwrap();
        std::fs::write(&clip2_file, "clip2 data").unwrap();

        controller.current_video = Some(video_file.clone());

        controller
            .store
            .add_clip(
                video_file.to_str().unwrap(),
                clip1_file.to_str().unwrap(),
                10.0,
                20.0,
            )
            .unwrap();

        controller
            .store
            .add_clip(
                video_file.to_str().unwrap(),
                clip2_file.to_str().unwrap(),
                30.0,
                40.0,
            )
            .unwrap();

        let clips = controller.get_clips().unwrap();
        assert_eq!(clips.len(), 2);
        assert_eq!(controller.clip_count, 2);
    }

    #[test]
    fn test_get_clips_filters_missing_files() {
        let (mut controller, temp_dir) = create_test_controller();

        let video_file = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_file, "fake video").unwrap();

        let clip1_file = temp_dir.path().join("clip1.mp4");
        std::fs::write(&clip1_file, "clip1 data").unwrap();

        // Parent directory exists, file does not -> should be pruned
        let clip2_file = temp_dir.path().join("clip2_missing.mp4");

        controller.current_video = Some(video_file.clone());

        controller
            .store
            .add_clip(
                video_file.to_str().unwrap(),
                clip1_file.to_str().unwrap(),
                10.0,
                20.0,
            )
            .unwrap();

        controller
            .store
            .add_clip(
                video_file.to_str().unwrap(),
                clip2_file.to_str().unwrap(),
                30.0,
                40.0,
            )
            .unwrap();

        let clips = controller.get_clips().unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].clip_path, clip1_file.to_str().unwrap());
        assert_eq!(controller.clip_count, 1);

        let remaining = controller
            .store
            .get_clips_for_video(video_file.to_str().unwrap())
            .unwrap();
        assert_eq!(remaining.len(), 1);
    }

    #[test]
    fn test_get_clips_does_not_prune_when_parent_dir_missing() {
        let (mut controller, temp_dir) = create_test_controller();

        let video_file = temp_dir.path().join("test_video.mp4");
        std::fs::write(&video_file, "fake video").unwrap();

        // Parent directory does not exist (simulating an unmounted external drive)
        let unmounted_clip = temp_dir
            .path()
            .join("unmounted_drive")
            .join("clip_on_nas.mp4");

        controller.current_video = Some(video_file.clone());
        controller
            .store
            .add_clip(
                video_file.to_str().unwrap(),
                unmounted_clip.to_str().unwrap(),
                10.0,
                20.0,
            )
            .unwrap();

        let clips = controller.get_clips().unwrap();
        assert_eq!(clips.len(), 1);

        // Entry must NOT have been pruned from SQLite
        let stored = controller
            .store
            .get_clips_for_video(video_file.to_str().unwrap())
            .unwrap();
        assert_eq!(stored.len(), 1);
    }

    #[test]
    fn test_controller_with_paths_creates_clips_directory_and_recovers_corrupt_config() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("config.json");
        let db_path = temp_dir.path().join("clips.db");
        let clips_dir = temp_dir.path().join("clips");

        // Write corrupt JSON before constructing Controller
        std::fs::write(&config_path, "{ broken json").unwrap();

        let controller = Controller::with_paths(config_path, db_path, clips_dir.clone()).unwrap();

        assert_eq!(controller.clip_count, 0);
        assert!(controller.last_play_path.is_none());
        assert!(!controller.is_clipping());
        assert!(controller.current_video.is_none());
        assert_eq!(controller.settings, Settings::default());
        assert!(clips_dir.exists());
        assert!(clips_dir.is_dir());
    }

    #[test]
    fn test_controller_default_state() {
        let (controller, _temp_dir) = create_test_controller();

        assert_eq!(controller.clip_count, 0);
        assert!(!controller.is_clipping());
        assert!(controller.current_video.is_none());
        assert_eq!(controller.settings.buffer_before, 5.0);
        assert_eq!(controller.settings.buffer_after, 5.0);
    }

    #[test]
    fn test_in_flight_preview_paths_refcounted_and_protected() {
        let (mut controller, temp_dir) = create_test_controller();
        let preview = temp_dir.path().join("clips").join("clip_abc.converted.mp4");

        let tracked_1 = controller.track_in_flight_preview_path(&preview);
        let tracked_2 = controller.track_in_flight_preview_path(&preview);
        assert_eq!(tracked_1, tracked_2);
        assert!(controller.protected_cache_paths().contains(&tracked_1));

        // First untrack leaves the second concurrent caller protected.
        controller.untrack_in_flight_preview_path(&preview);
        assert!(controller.protected_cache_paths().contains(&tracked_1));

        // Final untrack removes protection cleanly.
        controller.untrack_in_flight_preview_path(&preview);
        assert!(controller.protected_cache_paths().is_empty());
    }

    #[tokio::test]
    async fn test_release_editor_assets_aborts_active_editor_prep_handles() {
        let (mut controller, _temp_dir) = create_test_controller();
        let task = tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        let id = controller.register_editor_prep_abort(task.abort_handle());
        assert!(controller.active_editor_prep_aborts.contains_key(&id));

        controller.release_editor_assets();
        assert!(controller.active_editor_prep_aborts.is_empty());

        let join_err = task.await.unwrap_err();
        assert!(join_err.is_cancelled());
    }

    #[test]
    fn test_conversion_lock_for_reuses_live_and_prunes_dropped() {
        let (mut controller, temp_dir) = create_test_controller();
        let p1 = temp_dir.path().join("clips").join("a.converted.mp4");
        let p2 = temp_dir.path().join("clips").join("b.converted.mp4");

        let lock_a1 = controller.conversion_lock_for(&p1);
        let lock_a2 = controller.conversion_lock_for(&p1);
        assert!(Arc::ptr_eq(&lock_a1, &lock_a2));

        drop(lock_a1);
        drop(lock_a2);

        // Requesting another path prunes the dead Weak entry for p1.
        let _lock_b = controller.conversion_lock_for(&p2);
        assert_eq!(controller.conversion_locks.len(), 1);
    }
}
