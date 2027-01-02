#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::Emitter;
use tokio::sync::Mutex;

use buzzercut::{cleanup, commands, controller, util, video_server};

fn main() {
    // Configure Linux desktop and WebKitGTK environment defaults before GTK
    // caches preferences or Tokio starts worker threads, preserving explicit
    // user overrides.
    #[cfg(target_os = "linux")]
    {
        // GtkFileChooserNative otherwise uses its own GTK chooser in AppImages.
        // Prefer the desktop's chooser on Hyprland so it follows the host's
        // dialog and scaling setup.
        let is_hyprland = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("Hyprland"))
        }) || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")
            .is_some_and(|signature| !signature.is_empty());
        if is_hyprland && std::env::var_os("GTK_USE_PORTAL").is_none() {
            std::env::set_var("GTK_USE_PORTAL", "1");
        }

        // Disable GStreamer's DMA-BUF video sink handoff in WebKitGTK to prevent
        // HTML5 <video> flickering under Wayland/NVIDIA/AppImage setups while
        // preserving page GPU compositing and avoiding WEBKIT_DISABLE_DMABUF_RENDERER
        // crashes on WebKitGTK 2.48+.
        if std::env::var_os("WEBKIT_GST_DMABUF_SINK_DISABLED").is_none() {
            std::env::set_var("WEBKIT_GST_DMABUF_SINK_DISABLED", "1");
        }
    }

    run();
}

#[tokio::main]
async fn run() {
    let ctrl = match controller::Controller::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[main] Failed to initialize controller: {}", e);
            std::process::exit(1);
        }
    };
    let clips_dir = ctrl.clips_dir.clone();
    let controller = Arc::new(Mutex::new(ctrl));

    let video_server = Arc::new(Mutex::new(video_server::VideoServer::new()));

    let mut context = tauri::generate_context!();
    configure_profile_webviews(
        context.config_mut(),
        std::env::var_os("BUZZERCUT_PROFILE_DIR").is_some(),
    );

    let controller_for_close = controller.clone();
    let is_closing = Arc::new(AtomicBool::new(false));

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .on_window_event(move |window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let needs_shutdown = match controller_for_close.try_lock() {
                    Ok(ctrl) => needs_graceful_shutdown(&ctrl),
                    Err(_) => true,
                };

                if !needs_shutdown {
                    return;
                }

                api.prevent_close();
                if is_closing.swap(true, Ordering::SeqCst) {
                    return;
                }

                let _ = window.emit("app-closing", ());
                let window_clone = window.clone();
                let controller_clone = controller_for_close.clone();
                tokio::spawn(async move {
                    shutdown_before_close(
                        controller_clone,
                        Duration::from_secs(5),
                        Duration::from_millis(200),
                    )
                    .await;
                    let _ = window_clone.destroy();
                });
            }
        })
        .setup({
            // Clone the Arc up front so the setup closure owns its own handle
            // and the original can still be moved into `.manage(...)` below.
            let controller_for_cleanup = controller.clone();
            move |app| {
                // Initialize sidecar paths for bundled FFmpeg binaries
                util::init_sidecar_paths(app.handle());

                // Start background cleanup task for converted files
                tokio::spawn(cleanup::start_cleanup_task(
                    clips_dir,
                    7,
                    controller_for_cleanup,
                ));

                Ok(())
            }
        })
        .manage(controller)
        .manage(video_server)
        .invoke_handler(tauri::generate_handler![
            commands::open_video,
            commands::get_file_size,
            commands::close_video,
            commands::update_video_position,
            commands::get_startup_overview,
            commands::remove_recent_video,
            commands::save_clip,
            commands::get_clips,
            commands::delete_clip,
            commands::start_video_server,
            commands::get_settings,
            commands::save_settings,
            commands::get_export_presets,
            commands::get_all_clips,
            commands::prepare_editor_clip,
            commands::prepare_editor_audio,
            commands::prepare_editor_image,
            commands::get_clip_thumbnails,
            commands::get_audio_waveform,
            commands::load_editor_draft,
            commands::save_editor_draft,
            commands::list_editor_projects,
            commands::load_editor_project,
            commands::save_editor_project,
            commands::delete_editor_project,
            commands::export_video,
            commands::export_nle_video,
            commands::cancel_export,
            commands::release_editor_assets,
            commands::list_audio_input_devices,
            commands::start_voiceover_recording,
            commands::stop_voiceover_recording,
            commands::cancel_voiceover_recording,
        ])
        .run(context)
        .expect("error while running tauri application");
}

/// Return true when window closure should emit `app-closing` and run
/// `shutdown_before_close` so active exports, voiceover recordings, editor
/// saves, or clipping playback positions can flush cleanly.
fn needs_graceful_shutdown(ctrl: &controller::Controller) -> bool {
    ctrl.current_video.is_some()
        || ctrl.is_exporting()
        || ctrl.active_export_cancel.is_some()
        || ctrl.is_recording_voiceover()
        || !ctrl.registered_editor_assets.is_empty()
        || !ctrl.registered_audio_assets.is_empty()
        || !ctrl.registered_image_assets.is_empty()
}

/// Cancel any active export or voiceover recording, wait briefly for FFmpeg &
/// `TempFileGuard` cleanup plus any pending debounced frontend project save,
/// and never hang past bounds.
async fn shutdown_before_close(
    controller: Arc<Mutex<controller::Controller>>,
    export_drain_timeout: Duration,
    editor_flush_wait: Duration,
) {
    let (was_exporting, export_semaphore) = {
        let mut ctrl = controller.lock().await;
        ctrl.is_shutting_down = true;
        let signalled = ctrl
            .active_export_cancel
            .take()
            .is_some_and(|signal| signal.send(true).is_ok());
        (
            signalled || ctrl.is_exporting(),
            Arc::clone(&ctrl.export_semaphore),
        )
    };

    if was_exporting {
        let _ = tokio::time::timeout(export_drain_timeout, export_semaphore.acquire_owned()).await;
    }

    let _ = tokio::time::timeout(
        export_drain_timeout,
        commands::cancel_voiceover_recording_logic(controller.clone()),
    )
    .await;

    if !editor_flush_wait.is_zero() {
        tokio::time::sleep(editor_flush_wait).await;
    }

    // Briefly acquire the controller lock (bounded) so any in-flight SQLite project
    // save finishes before destroying the window.
    let _ = tokio::time::timeout(Duration::from_secs(1), controller.lock()).await;
}

/// Keep browser storage out of the user's normal WebKit/WebView profile during
/// an explicitly isolated native session. Settings/history/cache still persist
/// in BUZZERCUT_PROFILE_DIR through the controller.
fn configure_profile_webviews(config: &mut tauri::Config, isolated: bool) {
    if isolated {
        for window in &mut config.app.windows {
            window.incognito = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_graceful_shutdown_triggers_when_clipping_video_is_loaded() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut ctrl = controller::Controller::with_paths(
            temp.path().join("config.json"),
            temp.path().join("clips.db"),
            temp.path().join("clips"),
        )
        .unwrap();
        assert!(!needs_graceful_shutdown(&ctrl));
        ctrl.current_video = Some(temp.path().join("game.mp4"));
        assert!(needs_graceful_shutdown(&ctrl));
        ctrl.current_video = None;
        assert!(!needs_graceful_shutdown(&ctrl));
    }

    #[test]
    fn isolated_profile_uses_nonpersistent_webviews_only_when_requested() {
        let mut config = tauri::Config::default();
        config.app.windows.push(Default::default());
        configure_profile_webviews(&mut config, false);
        assert!(!config.app.windows[0].incognito);
        configure_profile_webviews(&mut config, true);
        assert!(config.app.windows.iter().all(|window| window.incognito));
    }

    #[tokio::test]
    async fn shutdown_before_close_cancels_active_export_and_respects_timeout() {
        let temp = tempfile::TempDir::new().unwrap();
        let ctrl = controller::Controller::with_paths(
            temp.path().join("config.json"),
            temp.path().join("clips.db"),
            temp.path().join("clips"),
        )
        .unwrap();
        let controller = Arc::new(Mutex::new(ctrl));

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let permit = {
            let mut c = controller.lock().await;
            c.active_export_cancel = Some(cancel_tx);
            Arc::clone(&c.export_semaphore).try_acquire_owned().unwrap()
        };

        // Simulate an export task that exits as soon as cancel_rx turns true.
        let mut rx_task = cancel_rx.clone();
        let export_sim = tokio::spawn(async move {
            let _permit = permit;
            let _ = rx_task.wait_for(|v| *v).await;
        });

        shutdown_before_close(
            controller.clone(),
            Duration::from_secs(2),
            Duration::from_millis(0),
        )
        .await;

        assert!(
            *cancel_rx.borrow(),
            "shutdown must signal active export cancel"
        );
        export_sim.await.unwrap();
        assert_eq!(
            controller.lock().await.export_semaphore.available_permits(),
            1
        );
    }

    #[tokio::test]
    async fn shutdown_before_close_cancels_active_voiceover_and_rejects_late_starts() {
        struct ContinuousDummyBackend;

        impl buzzercut::voiceover::AudioCaptureBackend for ContinuousDummyBackend {
            fn list_devices(
                &self,
            ) -> buzzercut::error::AppResult<Vec<buzzercut::voiceover::AudioInputDevice>>
            {
                Ok(vec![])
            }

            fn start_capture(
                &self,
                _device_id: Option<&str>,
                sink_factory: buzzercut::voiceover::SinkFactory,
            ) -> buzzercut::error::AppResult<buzzercut::voiceover::ActiveCaptureStream>
            {
                let sink = sink_factory(48_000, 1)?;
                let stop = Arc::new(AtomicBool::new(false));
                let stop_thread = Arc::clone(&stop);
                let handle = std::thread::spawn(move || {
                    while !stop_thread.load(Ordering::Acquire) {
                        sink.push_mono_i16(vec![1000; 512]);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                });
                Ok(buzzercut::voiceover::ActiveCaptureStream::new(
                    "Dummy Mic".to_string(),
                    48_000,
                    move || {
                        stop.store(true, Ordering::Release);
                        let _ = handle.join();
                    },
                ))
            }
        }

        let temp = tempfile::TempDir::new().unwrap();
        let ctrl = controller::Controller::with_paths(
            temp.path().join("config.json"),
            temp.path().join("clips.db"),
            temp.path().join("clips"),
        )
        .unwrap();
        let voiceovers_dir = ctrl.voiceovers_dir.clone();
        let controller = Arc::new(Mutex::new(ctrl));

        let backend = Arc::new(ContinuousDummyBackend);
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        commands::start_voiceover_recording_with_backend_logic(
            controller.clone(),
            backend.clone(),
            None,
            tx,
        )
        .await
        .unwrap();
        assert!(controller.lock().await.is_recording_voiceover());

        shutdown_before_close(
            controller.clone(),
            Duration::from_secs(2),
            Duration::from_millis(0),
        )
        .await;

        {
            let c = controller.lock().await;
            assert!(c.is_shutting_down);
            assert!(!c.is_recording_voiceover());
            assert_eq!(c.voiceover_semaphore.available_permits(), 1);
        }
        let leftover: Vec<_> = std::fs::read_dir(&voiceovers_dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            leftover.is_empty(),
            "shutdown must remove voiceover files: {:?}",
            leftover
        );

        let (late_tx, _late_rx) = tokio::sync::mpsc::channel(16);
        let late_err = commands::start_voiceover_recording_with_backend_logic(
            controller.clone(),
            backend,
            None,
            late_tx,
        )
        .await
        .unwrap_err();
        assert!(late_err.contains("closing"), "{late_err}");
    }
}
