use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::Manager;

/// Cache for resolved binary paths
static FFMPEG_PATH: OnceLock<PathBuf> = OnceLock::new();
static FFPROBE_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Returns true if `path` exists, resolves to a regular file (not a directory),
/// and on Unix has at least one executable bit set.
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Core resolution logic factored out so tests can supply custom sidecar,
/// `$PATH`, and fallback directories without mutating global environment state.
fn resolve_binary_with(
    name: &str,
    sidecar: Option<PathBuf>,
    path_env: Option<&OsStr>,
    fallback_dirs: &[&Path],
) -> PathBuf {
    resolve_binary_with_platform(name, sidecar, path_env, fallback_dirs, cfg!(windows))
}

fn resolve_binary_with_platform(
    name: &str,
    sidecar: Option<PathBuf>,
    path_env: Option<&OsStr>,
    fallback_dirs: &[&Path],
    prefer_exe: bool,
) -> PathBuf {
    // Reject empty names or explicit paths immediately — callers who pass a
    // path (relative or absolute) expect it back verbatim.
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return PathBuf::from(name);
    }

    // 1. Sidecar binary (bundled with the app)
    if let Some(sidecar_path) = sidecar {
        if is_executable_file(&sidecar_path) {
            println!(
                "[binary] {} resolved to sidecar: {}",
                name,
                sidecar_path.display()
            );
            return sidecar_path;
        }
    }

    // 2. System PATH (so user-configured PATH takes precedence over Homebrew)
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if prefer_exe && !name.to_ascii_lowercase().ends_with(".exe") {
                let exe_candidate = dir.join(format!("{}.exe", name));
                if is_executable_file(&exe_candidate) {
                    println!(
                        "[binary] {} resolved to system PATH: {}",
                        name,
                        exe_candidate.display()
                    );
                    return exe_candidate;
                }
            }
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                println!(
                    "[binary] {} resolved to system PATH: {}",
                    name,
                    candidate.display()
                );
                return candidate;
            }
        }
    }

    // 3. Well-known fallback directories (e.g. macOS Homebrew when launched
    // from Finder/Dock without the user's shell PATH)
    for dir in fallback_dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            println!(
                "[binary] {} resolved to fallback: {}",
                name,
                candidate.display()
            );
            return candidate;
        }
    }

    // 4. Final fallback: bare name
    println!("[binary] {} falling back to bare name", name);
    PathBuf::from(name)
}

/// Resolve a binary name to a full path.
///
/// Resolution order:
/// 1. Sidecar binary (bundled with the app)
/// 2. System `$PATH`
/// 3. macOS Homebrew fallback (`/opt/homebrew/bin`, `/usr/local/bin`)
/// 4. Bare binary name
///
/// If `name` is empty or contains a path separator (`/` or `\`), it is
/// returned as-is without searching.
pub fn resolve_binary(name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    let fallbacks: &[&Path] = &[Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")];
    #[cfg(not(target_os = "macos"))]
    let fallbacks: &[&Path] = &[];

    let path_env = std::env::var_os("PATH");
    resolve_binary_with(name, get_sidecar_path(name), path_env.as_deref(), fallbacks)
}

/// Get the sidecar path for a binary.
///
/// This checks if we've initialized the sidecar paths during app startup.
fn get_sidecar_path(name: &str) -> Option<PathBuf> {
    match name {
        "ffmpeg" => FFMPEG_PATH.get().cloned(),
        "ffprobe" => FFPROBE_PATH.get().cloned(),
        _ => None,
    }
}

/// Initialize sidecar paths during app startup.
///
/// Call this from main.rs with the app handle to resolve sidecar paths.
/// This should be called once during app initialization.
pub fn init_sidecar_paths(app: &tauri::AppHandle) {
    let resolver = app.path();

    // Resolve ffmpeg sidecar path
    if let Ok(resource_dir) = resolver.resource_dir() {
        let binaries_dir = resource_dir.join("binaries");
        let ffmpeg_path = binaries_dir.join(ffmpeg_sidecar_name());
        let _ = FFMPEG_PATH.set(ffmpeg_path);

        // Resolve ffprobe sidecar path
        let ffprobe_path = binaries_dir.join(ffprobe_sidecar_name());
        let _ = FFPROBE_PATH.set(ffprobe_path);
    }
}

/// Compute the target-triple sidecar filename for a given tool, OS, and arch.
fn sidecar_name_for(tool: &str, os: &str, arch: &str) -> String {
    match os {
        "macos" => match arch {
            "aarch64" => format!("{}-aarch64-apple-darwin", tool),
            "x86_64" => format!("{}-x86_64-apple-darwin", tool),
            other => format!("{}-{}-apple-darwin", tool, other),
        },
        "windows" => match arch {
            "aarch64" => format!("{}-aarch64-pc-windows-msvc.exe", tool),
            "x86_64" => format!("{}-x86_64-pc-windows-msvc.exe", tool),
            other => format!("{}-{}-pc-windows-msvc.exe", tool, other),
        },
        "linux" => match arch {
            "aarch64" => format!("{}-aarch64-unknown-linux-gnu", tool),
            "x86_64" => format!("{}-x86_64-unknown-linux-gnu", tool),
            other => format!("{}-{}-unknown-linux-gnu", tool, other),
        },
        other_os => format!("{}-{}-{}", tool, arch, other_os),
    }
}

/// Get the sidecar binary name for a given tool (ffmpeg or ffprobe).
fn sidecar_name(tool: &str) -> String {
    sidecar_name_for(tool, std::env::consts::OS, std::env::consts::ARCH)
}

/// Get the FFmpeg sidecar binary name.
pub fn ffmpeg_sidecar_name() -> String {
    sidecar_name("ffmpeg")
}

/// Get the ffprobe sidecar binary name.
pub fn ffprobe_sidecar_name() -> String {
    sidecar_name("ffprobe")
}

pub(crate) const LEGACY_CONFIG_DIR: &str = "jorja-clipper";

fn config_base_from(config_dir: Option<PathBuf>, home_dir: Option<PathBuf>) -> PathBuf {
    let base = config_dir.or_else(|| {
        home_dir.map(|h| {
            eprintln!("[warn] Platform config dir unavailable; using ~/.config as fallback");
            h.join(".config")
        })
    });
    base.unwrap_or_else(|| {
        eprintln!(
            "[warn] Could not resolve config or home directory; using current working directory"
        );
        PathBuf::from(".")
    })
}

/// Only a missing entry is safe to treat as absent. In particular, following a
/// dangling link could create a second profile or replace the link on save.
fn checked_entry(path: &Path, expected: fn(&fs::Metadata) -> bool) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    };
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        // Junctions also redirect writes but are not necessarily symlinks.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let is_link = metadata.is_symlink();
    if is_link || !expected(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Unexpected file type or link at {}", path.display()),
        ));
    }
    Ok(true)
}

fn has_profile(dir: &Path) -> io::Result<bool> {
    if !checked_entry(dir, fs::Metadata::is_dir)? {
        return Ok(false);
    }
    let settings = checked_entry(&dir.join("config.json"), fs::Metadata::is_file)?;
    let history = checked_entry(&dir.join("clips.db"), fs::Metadata::is_file)?;
    for name in ["clips.db-wal", "clips.db-shm", "clips.db-journal"] {
        let path = dir.join(name);
        if checked_entry(&path, fs::Metadata::is_file)? && !history {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Found {} without clips.db", path.display()),
            ));
        }
    }
    checked_entry(&dir.join("clips"), fs::Metadata::is_dir)?;
    Ok(settings || history)
}

/// Resolve one root for settings, history and cache before opening any of them.
/// Prefer upgrades in place, even if a second profile has already been created.
/// Empty directories and disposable conversion caches are not profiles.
fn app_config_dir_from(base: &Path) -> io::Result<PathBuf> {
    let legacy = base.join(LEGACY_CONFIG_DIR);
    if has_profile(&legacy)? {
        return Ok(legacy);
    }
    let current = base.join("buzzercut");
    has_profile(&current)?;
    Ok(current)
}

/// Get the application config directory.
///
/// Falls back from the platform config dir → the user's home/.config → the
/// current working directory, so the app keeps working (with a warning) even
/// in sandboxed/headless contexts where `dirs::config_dir()` returns None.
pub fn app_config_dir() -> io::Result<PathBuf> {
    app_config_dir_from(&config_base_from(dirs::config_dir(), dirs::home_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_binary(dir: &Path, name: &str, executable: bool) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = executable;
        path
    }

    #[test]
    fn test_resolve_binary_fallback() {
        // Without initialization, should fall back to system PATH or homebrew paths
        let path = resolve_binary("ffmpeg");
        assert!(!path.as_os_str().is_empty());
    }

    #[test]
    fn test_resolve_binary_unknown_name() {
        let path = resolve_binary("nonexistent-tool");
        assert_eq!(path, Path::new("nonexistent-tool"));
    }

    #[test]
    fn test_get_sidecar_path_unknown_binary() {
        assert!(get_sidecar_path("unknown-tool").is_none());
        assert!(get_sidecar_path("ffmpeg-custom").is_none());
    }

    #[test]
    fn test_get_sidecar_path_ffmpeg() {
        let _ = get_sidecar_path("ffmpeg");
    }

    #[test]
    fn test_get_sidecar_path_ffprobe() {
        let _ = get_sidecar_path("ffprobe");
    }

    #[test]
    fn test_sidecar_names() {
        let ffmpeg_name = ffmpeg_sidecar_name();
        let ffprobe_name = ffprobe_sidecar_name();

        assert!(ffmpeg_name.starts_with("ffmpeg-"));
        assert!(ffprobe_name.starts_with("ffprobe-"));

        #[cfg(target_os = "macos")]
        {
            assert!(ffmpeg_name.contains("apple-darwin"));
            assert!(ffprobe_name.contains("apple-darwin"));
        }
        #[cfg(target_os = "windows")]
        {
            assert!(ffmpeg_name.ends_with(".exe"));
            assert!(ffprobe_name.ends_with(".exe"));
        }
        #[cfg(target_os = "linux")]
        {
            assert!(ffmpeg_name.contains("linux"));
            assert!(ffprobe_name.contains("linux"));
        }
    }

    #[test]
    fn test_sidecar_name_for_all_platforms_and_arches() {
        assert_eq!(
            sidecar_name_for("ffmpeg", "macos", "aarch64"),
            "ffmpeg-aarch64-apple-darwin"
        );
        assert_eq!(
            sidecar_name_for("ffmpeg", "macos", "x86_64"),
            "ffmpeg-x86_64-apple-darwin"
        );
        assert_eq!(
            sidecar_name_for("ffprobe", "linux", "x86_64"),
            "ffprobe-x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            sidecar_name_for("ffprobe", "linux", "aarch64"),
            "ffprobe-aarch64-unknown-linux-gnu"
        );
        assert_eq!(
            sidecar_name_for("ffmpeg", "windows", "x86_64"),
            "ffmpeg-x86_64-pc-windows-msvc.exe"
        );
        assert_eq!(
            sidecar_name_for("ffmpeg", "windows", "aarch64"),
            "ffmpeg-aarch64-pc-windows-msvc.exe"
        );
        assert_eq!(
            sidecar_name_for("ffmpeg", "freebsd", "riscv64"),
            "ffmpeg-riscv64-freebsd"
        );
    }

    #[test]
    fn fresh_install_uses_buzzercut_without_creating_directories() {
        let base = TempDir::new().unwrap();
        let config = app_config_dir_from(base.path()).unwrap();
        assert_eq!(config, base.path().join("buzzercut"));
        assert!(!config.exists());
        let controller = crate::controller::Controller::from_config_dir(&config).unwrap();
        assert!(controller.config_path.is_file());
        assert!(config.join("clips.db").is_file());
        assert!(controller.clips_dir.is_dir());
        assert!(!base.path().join(LEGACY_CONFIG_DIR).exists());
    }

    #[test]
    fn current_profile_wins_over_empty_legacy_or_cache_only() {
        let base = TempDir::new().unwrap();
        let current = base.path().join("buzzercut");
        let legacy = base.path().join(LEGACY_CONFIG_DIR);
        fs::create_dir(&current).unwrap();
        fs::write(current.join("config.json"), r#"{"clip_key":"k"}"#).unwrap();
        assert_eq!(app_config_dir_from(base.path()).unwrap(), current);
        fs::create_dir(&legacy).unwrap();
        assert_eq!(app_config_dir_from(base.path()).unwrap(), current);
        fs::create_dir(legacy.join("clips")).unwrap();
        fs::write(legacy.join("clips/test.converted.mp4"), b"cache").unwrap();
        let selected = app_config_dir_from(base.path()).unwrap();
        let controller = crate::controller::Controller::from_config_dir(&selected).unwrap();
        assert_eq!(controller.settings.clip_key, "k");
        assert!(current.join("clips.db").is_file());
        assert!(!legacy.join("clips.db").exists());
    }

    #[test]
    fn either_legacy_marker_takes_precedence_over_a_second_profile() {
        for marker in ["config.json", "clips.db"] {
            let base = TempDir::new().unwrap();
            let legacy = base.path().join(LEGACY_CONFIG_DIR);
            fs::create_dir(&legacy).unwrap();
            fs::write(legacy.join(marker), b"fixture").unwrap();
            assert_eq!(app_config_dir_from(base.path()).unwrap(), legacy);
            let current = base.path().join("buzzercut");
            fs::create_dir(&current).unwrap();
            fs::write(current.join("config.json"), b"{}").unwrap();
            assert_eq!(app_config_dir_from(base.path()).unwrap(), legacy);
        }
    }

    #[test]
    fn upgrade_reuses_settings_output_and_sqlite_history_without_split_writes() {
        use crate::{controller::Controller, settings::Settings, storage::ClipStore};

        let base = TempDir::new().unwrap();
        let legacy = base.path().join(LEGACY_CONFIG_DIR);
        let current = base.path().join("buzzercut");
        let video = base.path().join("game.mp4");
        let output = base.path().join("saved highlights");
        let saved = output.join("first.mp4");
        fs::create_dir(&output).unwrap();
        fs::write(&video, b"source").unwrap();
        fs::write(&saved, b"highlight").unwrap();
        let config = legacy.join("config.json");
        let db = legacy.join("clips.db");
        let settings = Settings {
            output_dir: Some(output.clone()),
            clip_key: "k".into(),
            buffer_before: 13.0,
            ..Settings::default()
        };
        settings.save_to_path(&config).unwrap();
        let source = video.to_str().unwrap();
        let original = ClipStore::with_path(&db)
            .unwrap()
            .add_clip(source, saved.to_str().unwrap(), 1.0, 3.0)
            .unwrap();

        let selected = app_config_dir_from(base.path()).unwrap();
        let mut controller = Controller::from_config_dir(&selected).unwrap();
        assert_eq!(controller.settings, settings);
        assert_eq!(controller.clipper.buffer_before, 13.0);
        assert_eq!(controller.clips_dir, legacy.join("clips"));
        controller.current_video = Some(video.clone());
        let clips = controller.get_clips().unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].clip_path, original.clip_path);
        assert!(!current.exists());

        // A second profile appearing during the session must not divert saves.
        Settings::default()
            .save_to_path(&current.join("config.json"))
            .unwrap();
        let mut updated = settings;
        updated.clip_key = "z".into();
        controller.update_settings(updated.clone()).unwrap();
        let second = output.join("second.mp4");
        fs::write(&second, b"second").unwrap();
        controller
            .store
            .add_clip(source, second.to_str().unwrap(), 4.0, 8.0)
            .unwrap();
        drop(controller);

        assert_eq!(Settings::load_with_path(&config).unwrap(), updated);
        assert_eq!(
            ClipStore::with_path(&db)
                .unwrap()
                .get_clips_for_video(source)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(fs::read(&saved).unwrap(), b"highlight");
        assert_eq!(app_config_dir_from(base.path()).unwrap(), legacy);
        assert_eq!(
            Settings::load_with_path(&current.join("config.json")).unwrap(),
            Settings::default()
        );
        assert!(!current.join("clips.db").exists());
        assert!(!current.join("clips").exists());
    }

    #[test]
    fn upgrade_does_not_rename_or_replace_unreadable_settings() {
        let base = TempDir::new().unwrap();
        let legacy = base.path().join(LEGACY_CONFIG_DIR);
        fs::create_dir(&legacy).unwrap();
        let config = legacy.join("config.json");
        fs::write(&config, b"{truncated").unwrap();
        let selected = app_config_dir_from(base.path()).unwrap();
        assert!(crate::controller::Controller::from_config_dir(&selected).is_err());
        assert_eq!(fs::read(&config).unwrap(), b"{truncated");
        assert_eq!(fs::read_dir(legacy).unwrap().count(), 1);
        assert!(!base.path().join("buzzercut").exists());
    }

    #[test]
    fn collisions_and_orphaned_sqlite_files_do_not_trigger_a_fresh_install() {
        for name in [LEGACY_CONFIG_DIR, "buzzercut"] {
            let base = TempDir::new().unwrap();
            let dir = base.path().join(name);
            fs::write(&dir, b"unrelated").unwrap();
            assert!(app_config_dir_from(base.path()).is_err());
            assert_eq!(fs::read(&dir).unwrap(), b"unrelated");

            let base = TempDir::new().unwrap();
            let dir = base.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("clips.db-wal"), b"unrecovered").unwrap();
            assert!(app_config_dir_from(base.path()).is_err());
            assert!(!dir.join("clips.db").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_profiles_and_dangling_entries_are_not_followed_or_replaced() {
        use std::os::unix::fs::symlink;

        for name in [LEGACY_CONFIG_DIR, "buzzercut"] {
            let base = TempDir::new().unwrap();
            let target = base.path().join("me.buzzercut.app");
            fs::create_dir(&target).unwrap();
            symlink(&target, base.path().join(name)).unwrap();
            assert!(app_config_dir_from(base.path()).is_err());
            assert!(!target.join("config.json").exists());

            for entry in ["config.json", "clips.db", "clips", "clips.db-wal"] {
                let base = TempDir::new().unwrap();
                let dir = base.path().join(name);
                fs::create_dir(&dir).unwrap();
                let link = dir.join(entry);
                symlink(base.path().join("offline"), &link).unwrap();
                assert!(app_config_dir_from(base.path()).is_err());
                assert!(link.is_symlink());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_does_not_divert_writes_to_the_new_profile() {
        use std::os::unix::fs::PermissionsExt;

        let base = TempDir::new().unwrap();
        let legacy = base.path().join(LEGACY_CONFIG_DIR);
        fs::create_dir(&legacy).unwrap();
        let config = legacy.join("config.json");
        fs::write(&config, b"{}").unwrap();
        let original = fs::metadata(&legacy).unwrap().permissions();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o000)).unwrap();
        let accessible = fs::metadata(&config).is_ok();
        let result = app_config_dir_from(base.path());
        fs::set_permissions(&legacy, original).unwrap();
        if accessible {
            // Privileged test runners can bypass mode bits.
            assert_eq!(result.unwrap(), legacy);
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        assert!(!base.path().join("buzzercut").exists());
    }

    #[cfg(unix)]
    #[test]
    fn lookup_errors_are_not_treated_as_absent() {
        let base = TempDir::new().unwrap();
        let inaccessible = base.path().join("loop");
        std::os::unix::fs::symlink(&inaccessible, &inaccessible).unwrap();
        let error = app_config_dir_from(&inaccessible).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn config_base_preserves_platform_home_and_working_directory_fallbacks() {
        let base = TempDir::new().unwrap();
        let home = base.path().join("home");
        let platform = base.path().join("platform");
        assert_eq!(
            config_base_from(Some(platform.clone()), Some(home.clone())),
            platform
        );
        assert_eq!(
            config_base_from(None, Some(home.clone())),
            home.join(".config")
        );
        assert_eq!(config_base_from(None, None), Path::new("."));
    }

    #[test]
    fn test_sidecar_name_linux() {
        #[cfg(target_os = "linux")]
        {
            let arch = std::env::consts::ARCH;
            assert_eq!(
                sidecar_name("ffmpeg"),
                format!("ffmpeg-{}-unknown-linux-gnu", arch)
            );
            assert_eq!(
                sidecar_name("ffprobe"),
                format!("ffprobe-{}-unknown-linux-gnu", arch)
            );
            assert_eq!(
                sidecar_name("custom-tool"),
                format!("custom-tool-{}-unknown-linux-gnu", arch)
            );
        }
    }

    #[test]
    fn test_resolve_binary_multiple_calls() {
        let path1 = resolve_binary("ffmpeg");
        let path2 = resolve_binary("ffmpeg");
        assert_eq!(path1, path2);

        let path3 = resolve_binary("ffprobe");
        let path4 = resolve_binary("ffprobe");
        assert_eq!(path3, path4);
    }

    #[test]
    fn test_resolve_binary_empty_name() {
        let path = resolve_binary("");
        assert_eq!(path, Path::new(""));
    }

    #[test]
    fn test_ffmpeg_sidecar_name_format() {
        let name = ffmpeg_sidecar_name();
        assert!(!name.is_empty());
        assert!(name.contains("ffmpeg"));

        #[cfg(target_os = "linux")]
        assert!(name.ends_with("-unknown-linux-gnu"));
    }

    #[test]
    fn test_ffprobe_sidecar_name_format() {
        let name = ffprobe_sidecar_name();
        assert!(!name.is_empty());
        assert!(name.contains("ffprobe"));

        #[cfg(target_os = "linux")]
        assert!(name.ends_with("-unknown-linux-gnu"));
    }

    #[test]
    fn test_resolve_binary_ffmpeg() {
        let path = resolve_binary("ffmpeg");
        assert!(path.to_str().unwrap().contains("ffmpeg") || path == Path::new("ffmpeg"));
    }

    #[test]
    fn test_resolve_binary_ffprobe() {
        let path = resolve_binary("ffprobe");
        assert!(path.to_str().unwrap().contains("ffprobe") || path == Path::new("ffprobe"));
    }

    #[test]
    fn test_resolve_binary_unknown_binary() {
        let path = resolve_binary("unknown_binary_xyz");
        assert_eq!(path.to_str().unwrap(), "unknown_binary_xyz");
    }

    #[test]
    fn test_resolve_binary_empty_string() {
        let path = resolve_binary("");
        assert_eq!(path.to_str().unwrap(), "");
    }

    #[test]
    fn test_resolve_binary_with_extension() {
        let path = resolve_binary("ffmpeg.exe");
        assert!(path.to_str().unwrap().contains("ffmpeg.exe"));
    }

    #[test]
    fn test_resolve_binary_with_path_separator() {
        let path = resolve_binary("./ffmpeg");
        assert_eq!(path.to_str().unwrap(), "./ffmpeg");

        let win_path = resolve_binary(r"C:\ffmpeg\bin\ffmpeg.exe");
        assert_eq!(win_path.to_str().unwrap(), r"C:\ffmpeg\bin\ffmpeg.exe");
    }

    #[test]
    fn test_resolve_binary_absolute_path() {
        let path = resolve_binary("/usr/bin/ffmpeg");
        assert_eq!(path.to_str().unwrap(), "/usr/bin/ffmpeg");
    }

    #[test]
    fn test_resolve_binary_order_and_file_checks() {
        let sidecar_dir = TempDir::new().unwrap();
        let path_dir = TempDir::new().unwrap();
        let fallback_dir = TempDir::new().unwrap();

        let sidecar_bin = create_test_binary(sidecar_dir.path(), "mytool", true);
        let path_bin = create_test_binary(path_dir.path(), "mytool", true);
        let fallback_bin = create_test_binary(fallback_dir.path(), "mytool", true);

        let joined_path = std::env::join_paths([path_dir.path()]).unwrap();

        // 1. Sidecar wins over PATH and fallback
        let resolved = resolve_binary_with(
            "mytool",
            Some(sidecar_bin.clone()),
            Some(joined_path.as_os_str()),
            &[fallback_dir.path()],
        );
        assert_eq!(resolved, sidecar_bin);

        // 2. PATH wins over Homebrew/fallback when sidecar is absent
        let resolved = resolve_binary_with(
            "mytool",
            None,
            Some(joined_path.as_os_str()),
            &[fallback_dir.path()],
        );
        assert_eq!(resolved, path_bin);

        // 3. Fallback used when neither sidecar nor PATH contains the binary
        let empty_dir = TempDir::new().unwrap();
        let empty_path = std::env::join_paths([empty_dir.path()]).unwrap();
        let resolved = resolve_binary_with(
            "mytool",
            None,
            Some(empty_path.as_os_str()),
            &[fallback_dir.path()],
        );
        assert_eq!(resolved, fallback_bin);

        // 4. Directories with the same name as the binary are ignored
        let dir_only = TempDir::new().unwrap();
        std::fs::create_dir(dir_only.path().join("mytool")).unwrap();
        let dir_path = std::env::join_paths([dir_only.path()]).unwrap();
        let resolved = resolve_binary_with(
            "mytool",
            Some(dir_only.path().join("mytool")),
            Some(dir_path.as_os_str()),
            &[dir_only.path()],
        );
        assert_eq!(resolved, Path::new("mytool"));

        // 5. On Unix, non-executable files are ignored
        #[cfg(unix)]
        {
            let nonexec_dir = TempDir::new().unwrap();
            let nonexec_file = create_test_binary(nonexec_dir.path(), "mytool", false);
            let nonexec_path = std::env::join_paths([nonexec_dir.path()]).unwrap();
            let resolved = resolve_binary_with(
                "mytool",
                Some(nonexec_file),
                Some(nonexec_path.as_os_str()),
                &[nonexec_dir.path()],
            );
            assert_eq!(resolved, Path::new("mytool"));
        }

        // 6. On Windows (`prefer_exe = true`), `.exe` takes precedence over extensionless files
        let win_dir = TempDir::new().unwrap();
        let _extensionless = create_test_binary(win_dir.path(), "mytool", true);
        let exe_bin = create_test_binary(win_dir.path(), "mytool.exe", true);
        let win_path = std::env::join_paths([win_dir.path()]).unwrap();
        let resolved =
            resolve_binary_with_platform("mytool", None, Some(win_path.as_os_str()), &[], true);
        assert_eq!(resolved, exe_bin);
    }
}
