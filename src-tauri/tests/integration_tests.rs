use buzzercut::{
    cleanup, commands,
    controller::Controller,
    editor::{
        AudioTrackClipSpec, BoundaryTransition, ColorAdjustments, CustomExportSettings,
        EditorDraft, EditorDraftItem, EditorProject, EditorProjectAudioItem, EditorProjectClipItem,
        ExportContainer, ExportOverlaySpec, ExportPresetId, ExportRequest, ExportStatus,
        ExportVideoCodec, Exporter, FramingMode, NleClipSpec, NleExportRequest, NormalizedCrop,
        OverlayItem, OverlayKind, TimelineClipSpec, TransitionKind, EDITOR_CACHE_SUBDIR,
        EDITOR_PROJECT_SCHEMA_VERSION,
    },
    settings::{Settings, Theme},
    video_server::VideoServer,
};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};

// Helper to create an isolated test controller without touching real user config/DB
fn create_test_controller() -> (Arc<Mutex<Controller>>, TempDir) {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join("config.json");
    let db_path = temp_dir.path().join("test.db");
    let clips_dir = temp_dir.path().join("clips");

    let controller = Controller::with_paths(config_path, db_path, clips_dir).unwrap();
    (Arc::new(Mutex::new(controller)), temp_dir)
}

#[tokio::test]
async fn test_get_settings_command() {
    let (controller_state, _temp_dir) = create_test_controller();

    let settings = commands::get_settings_logic(controller_state)
        .await
        .unwrap();

    assert_eq!(settings.buffer_before, 5.0);
    assert_eq!(settings.buffer_after, 5.0);
    assert_eq!(settings.clip_key, "c");
}

#[tokio::test]
async fn test_save_settings_command() {
    let (controller_state, _temp_dir) = create_test_controller();

    let new_settings = Settings {
        buffer_before: 10.0,
        buffer_after: 10.0,
        clip_key: "v".to_string(),
        output_dir: None,
        theme: Theme::Dark,
    };

    let result = commands::save_settings_logic(controller_state.clone(), new_settings).await;
    assert!(result.is_ok());

    let settings = commands::get_settings_logic(controller_state)
        .await
        .unwrap();

    assert_eq!(settings.buffer_before, 10.0);
    assert_eq!(settings.buffer_after, 10.0);
    assert_eq!(settings.clip_key, "v");
}

#[tokio::test]
async fn test_get_clips_command() {
    let (controller_state, temp_dir) = create_test_controller();

    let video_path = temp_dir.path().join("test_video.mp4");
    std::fs::write(&video_path, "fake video content").unwrap();

    let clip1_path = temp_dir.path().join("clip1.mp4");
    let clip2_path = temp_dir.path().join("clip2.mp4");
    std::fs::write(&clip1_path, "clip 1 content").unwrap();
    std::fs::write(&clip2_path, "clip 2 content").unwrap();

    {
        let mut ctrl = controller_state.lock().await;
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

    let clips = commands::get_clips_logic(controller_state).await.unwrap();
    assert_eq!(clips.len(), 2);
}

#[tokio::test]
async fn test_delete_clip_command() {
    let (controller_state, temp_dir) = create_test_controller();

    let video_path = temp_dir.path().join("test_video.mp4");
    std::fs::write(&video_path, "fake video content").unwrap();

    let clip_path = temp_dir.path().join("clip1.mp4");
    std::fs::write(&clip_path, "fake clip content").unwrap();

    let clip_id = {
        let mut ctrl = controller_state.lock().await;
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

    let result = commands::delete_clip_logic(controller_state, clip_id).await;
    assert!(result.is_ok());
    assert!(!clip_path.exists());
}

#[tokio::test]
async fn test_start_video_server_command() {
    let (controller_state, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let video_path = temp_dir.path().join("test_video.mp4");
    std::fs::write(&video_path, "fake video content").unwrap();

    {
        let mut ctrl = controller_state.lock().await;
        ctrl.last_play_path = Some(video_path.clone());
    }

    let url = commands::start_video_server_logic(controller_state, server.clone())
        .await
        .unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    assert!(url.contains("/video?v="));

    let port = {
        let mut srv = server.lock().await;
        srv.start(video_path).unwrap()
    };

    assert!(port > 0);
}

#[tokio::test]
async fn test_controller_initialization() {
    let (controller_state, _temp_dir) = create_test_controller();

    let ctrl = controller_state.lock().await;
    assert_eq!(ctrl.clip_count, 0);
    assert!(!ctrl.is_clipping());
    assert!(ctrl.current_video.is_none());
}

#[tokio::test]
async fn test_multiple_clips_workflow() {
    let (controller_state, temp_dir) = create_test_controller();

    let video_path = temp_dir.path().join("video.mp4");
    std::fs::write(&video_path, "video content").unwrap();

    {
        let mut ctrl = controller_state.lock().await;
        ctrl.current_video = Some(video_path.clone());

        for i in 0..5 {
            let clip_path = temp_dir.path().join(format!("clip_{}.mp4", i));
            std::fs::write(&clip_path, format!("clip {} content", i)).unwrap();

            ctrl.store
                .add_clip(
                    video_path.to_str().unwrap(),
                    clip_path.to_str().unwrap(),
                    i as f64 * 10.0,
                    i as f64 * 10.0 + 5.0,
                )
                .unwrap();
        }
    }

    let clips = commands::get_clips_logic(controller_state.clone())
        .await
        .unwrap();
    assert_eq!(clips.len(), 5);

    let clip_to_delete = &clips[2];
    let result = commands::delete_clip_logic(controller_state.clone(), clip_to_delete.id).await;
    assert!(result.is_ok());

    let remaining_clips = commands::get_clips_logic(controller_state).await.unwrap();
    assert_eq!(remaining_clips.len(), 4);
}

#[allow(clippy::too_many_arguments)]
async fn make_fixture_video(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    duration_secs: f64,
    color: &str,
    with_audio: bool,
    pix_fmt: &str,
    video_codec: &str,
) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={width}x{height}:r={fps}:d={duration_secs}"),
    ]);
    if with_audio {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:sample_rate=48000:duration={duration_secs}"),
        ]);
    }
    cmd.args(["-c:v", video_codec, "-pix_fmt", pix_fmt]);
    if with_audio {
        cmd.args(["-c:a", "aac", "-b:a", "128k"]);
    }
    cmd.arg(path.to_str().unwrap());

    let out = cmd
        .output()
        .await
        .expect("ffmpeg must be available for integration tests");
    assert!(
        out.status.success(),
        "Failed to generate fixture {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn export_channel() -> (mpsc::Sender<ExportStatus>, mpsc::Receiver<ExportStatus>) {
    mpsc::channel(128)
}

#[tokio::test]
async fn test_editor_export_all_presets_and_framing_modes() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let c1_path = temp_dir.path().join("c1.mp4");
    let c2_path = temp_dir.path().join("c2.mp4");
    make_fixture_video(
        &c1_path, 320, 180, 30, 1.5, "red", true, "yuv420p", "libx264",
    )
    .await;
    make_fixture_video(
        &c2_path, 320, 180, 30, 1.5, "blue", true, "yuv420p", "libx264",
    )
    .await;

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c1_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c2_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // 1. Desktop/Original untrimmed -> lossless stream-copy fast-path
    let desktop_copy_out = temp_dir.path().join("out_desktop_copy.mp4");
    let (tx, _rx) = export_channel();
    let res = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p1.duration,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p2.duration,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: desktop_copy_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(res.used_stream_copy);
    let probe = Exporter::probe_media(&desktop_copy_out).await.unwrap();
    assert_eq!((probe.width, probe.height), (320, 180));
    assert_eq!(probe.video_codec.as_deref(), Some("h264"));
    assert_eq!(probe.pix_fmt.as_deref(), Some("yuv420p"));
    assert!(probe.has_audio);
    assert!((probe.duration - 3.0).abs() < 0.4);

    let remuxed_path = temp_dir.path().join("different_time_base.mp4");
    let remux = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&c2_path)
        .args(["-c", "copy", "-video_track_timescale", "90000"])
        .arg(&remuxed_path)
        .output()
        .await
        .unwrap();
    assert!(
        remux.status.success(),
        "{}",
        String::from_utf8_lossy(&remux.stderr)
    );
    let remuxed = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(remuxed_path.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let mixed_time_base_out = temp_dir.path().join("out_desktop_mixed_time_base.mp4");
    let (tx, _rx) = export_channel();
    let mixed_time_base = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: [p1.clone(), remuxed]
                .into_iter()
                .map(|clip| TimelineClipSpec {
                    asset_id: clip.asset_id,
                    trim_start: 0.0,
                    trim_end: clip.duration,
                })
                .collect(),
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: mixed_time_base_out.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(!mixed_time_base.used_stream_copy);
    let mixed_probe = Exporter::probe_media(&mixed_time_base_out).await.unwrap();
    assert!(
        (mixed_probe.duration - 3.0).abs() < 0.067,
        "duration={}",
        mixed_probe.duration
    );

    // 2. Desktop/Original trimmed -> normalized re-encode
    let desktop_trim_out = temp_dir.path().join("out_desktop_trim.mp4");
    let (tx, _rx) = export_channel();
    let res_trim = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id.clone(),
                    trim_start: 0.2,
                    trim_end: 1.2,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: 1.0,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: desktop_trim_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(!res_trim.used_stream_copy);
    let probe_trim = Exporter::probe_media(&desktop_trim_out).await.unwrap();
    assert!((probe_trim.duration - 2.0).abs() < 0.35);

    // 3. All social platform presets and framing modes
    let cases = [
        (
            "yt.mp4",
            ExportPresetId::YouTube1080p,
            FramingMode::Letterbox,
            1920,
            1080,
        ),
        (
            "reels_blur.mp4",
            ExportPresetId::Vertical9x16,
            FramingMode::BlurFill,
            1080,
            1920,
        ),
        (
            "reels_crop.mp4",
            ExportPresetId::Vertical9x16,
            FramingMode::CenterCrop,
            1080,
            1920,
        ),
        (
            "reels_lb.mp4",
            ExportPresetId::Vertical9x16,
            FramingMode::Letterbox,
            1080,
            1920,
        ),
        (
            "ig_sq.mp4",
            ExportPresetId::InstagramSquare,
            FramingMode::BlurFill,
            1080,
            1080,
        ),
        (
            "ig_port.mp4",
            ExportPresetId::InstagramPortrait,
            FramingMode::CenterCrop,
            1080,
            1350,
        ),
        (
            "x.mp4",
            ExportPresetId::TwitterX,
            FramingMode::Letterbox,
            1920,
            1080,
        ),
    ];

    for (file, preset, framing, exp_w, exp_h) in cases {
        let out_path = temp_dir.path().join(file);
        let (tx, _rx) = export_channel();
        let out = commands::export_video_logic(
            ctrl.clone(),
            ExportRequest {
                clips: vec![
                    TimelineClipSpec {
                        asset_id: p1.asset_id.clone(),
                        trim_start: 0.0,
                        trim_end: 0.8,
                    },
                    TimelineClipSpec {
                        asset_id: p2.asset_id.clone(),
                        trim_start: 0.0,
                        trim_end: 0.8,
                    },
                ],
                preset_id: preset,
                framing_mode: framing,
                transition_secs: 0.0,
                output_path: out_path.to_string_lossy().to_string(),
            },
            tx,
        )
        .await
        .unwrap_or_else(|e| panic!("Preset {:?} ({:?}) failed: {}", preset, framing, e));

        assert!(!out.used_stream_copy);
        assert!(out.file_size_bytes > 0);
        let probed = Exporter::probe_media(&out_path).await.unwrap();
        assert_eq!((probed.width, probed.height), (exp_w, exp_h), "file={file}");
        assert_eq!(probed.video_codec.as_deref(), Some("h264"), "file={file}");
        assert_eq!(probed.pix_fmt.as_deref(), Some("yuv420p"), "file={file}");
        assert!(probed.has_audio, "file={file}");
        assert_eq!(probed.audio_codec.as_deref(), Some("aac"), "file={file}");
        assert!(
            (probed.duration - 1.6).abs() < 0.35,
            "file={file}, dur={}",
            probed.duration
        );
    }
}

#[tokio::test]
async fn test_editor_export_mixed_silent_and_audio_clips_ge1() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let unshifted_audio = temp_dir.path().join("unshifted_audio.mp4");
    let audio_clip = temp_dir.path().join("with_audio.mp4");
    let silent_clip = temp_dir.path().join("silent.mp4");
    make_fixture_video(
        &unshifted_audio,
        320,
        180,
        30,
        1.5,
        "green",
        true,
        "yuv420p",
        "libx264",
    )
    .await;
    let remux = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&unshifted_audio)
        .args(["-itsoffset", "0.6", "-i"])
        .arg(&unshifted_audio)
        .args(["-map", "0:v", "-map", "1:a", "-c", "copy", "-t", "1.5"])
        .arg(&audio_clip)
        .output()
        .await
        .unwrap();
    assert!(remux.status.success(), "{:?}", remux.stderr);
    make_fixture_video(
        &silent_clip,
        320,
        180,
        30,
        1.5,
        "yellow",
        false,
        "yuv420p",
        "libx264",
    )
    .await;

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(audio_clip.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(silent_clip.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    assert!(p1.has_audio);
    assert!(!p2.has_audio);

    let out_path = temp_dir.path().join("mixed_audio_ge1.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p1.duration,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p2.duration,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.3,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    let probed = Exporter::probe_media(&out_path).await.unwrap();
    assert!(probed.has_audio);
    assert_eq!(probed.audio_codec.as_deref(), Some("aac"));
    assert!((probed.duration - 2.7).abs() < 0.35);
    for (start, silent) in [("0.25", true), ("0.75", false), ("2.0", true)] {
        let audio = Command::new("ffmpeg")
            .args(["-v", "error", "-ss", start, "-i"])
            .arg(&out_path)
            .args([
                "-t", "0.2", "-map", "0:a:0", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1",
            ])
            .output()
            .await
            .unwrap();
        assert!(audio.status.success() && audio.stdout.len() >= 3000);
        let peak = audio
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| i16::from_le_bytes(*bytes).unsigned_abs())
            .max()
            .unwrap();
        assert!(
            if silent { peak < 10 } else { peak > 1000 },
            "start={start} peak={peak}"
        );
    }
}

#[tokio::test]
async fn test_editor_export_crossfade_clamping_and_single_clip_ge2() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let c1 = temp_dir.path().join("clip_a.mp4");
    let c2 = temp_dir.path().join("clip_b.mp4");
    make_fixture_video(&c1, 320, 180, 30, 2.0, "blue", true, "yuv420p", "libx264").await;
    make_fixture_video(&c2, 320, 180, 30, 2.0, "red", true, "yuv420p", "libx264").await;

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c1.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c2.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Single clip with crossfade requested -> succeeds without xfade failure
    let single_out = temp_dir.path().join("single_ge2.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![TimelineClipSpec {
                asset_id: p1.asset_id.clone(),
                trim_start: 0.0,
                trim_end: 1.0,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.5,
            output_path: single_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    let single_probe = Exporter::probe_media(&single_out).await.unwrap();
    assert!((single_probe.duration - 1.0).abs() < 0.3);

    // Short trimmed clip (0.5s) with 1.0s requested transition -> clamped to 0.2s overlap (total ~1.3s)
    let clamped_out = temp_dir.path().join("clamped_ge2.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: 1.0,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: 0.5,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 1.0,
            output_path: clamped_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    let clamped_probe = Exporter::probe_media(&clamped_out).await.unwrap();
    assert!((clamped_probe.duration - 1.3).abs() < 0.067);

    let mixed_out = temp_dir.path().join("mixed_ge2.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl,
        ExportRequest {
            clips: [
                (p1.asset_id.clone(), 0.2),
                (p2.asset_id, 1.0),
                (p1.asset_id, 1.0),
            ]
            .into_iter()
            .map(|(asset_id, trim_end)| TimelineClipSpec {
                asset_id,
                trim_start: 0.0,
                trim_end,
            })
            .collect(),
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.5,
            output_path: mixed_out.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let mixed_probe = Exporter::probe_media(&mixed_out).await.unwrap();
    assert!(
        (mixed_probe.duration - 1.8).abs() < 0.067,
        "duration={}",
        mixed_probe.duration
    );
}

#[tokio::test]
async fn test_editor_export_heterogeneous_resolutions_odd_dims_fps_ge3() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let odd_portrait = temp_dir.path().join("odd_portrait.mp4");
    let landscape = temp_dir.path().join("landscape.mp4");
    make_fixture_video(
        &odd_portrait,
        181,
        321,
        24,
        1.0,
        "purple",
        false,
        "yuv444p",
        "libx264",
    )
    .await;
    let make_vfr = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=orange:s=320x240:r=30:d=1",
            "-vf",
            "setsar=4/3,select='eq(n,0)+eq(n,12)+eq(n,13)+eq(n,24)+eq(n,29)'",
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&landscape)
        .output()
        .await;
    assert!(make_vfr.unwrap().status.success());

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(odd_portrait.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(landscape.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // DesktopOriginal rounds first clip's odd 181x321 up to even 182x322 and normalizes to yuv420p
    let out_path = temp_dir.path().join("hetero_ge3.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id,
                    trim_start: 0.0,
                    trim_end: p1.duration,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id,
                    trim_start: 0.1,
                    trim_end: 0.35,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    let probed = Exporter::probe_media(&out_path).await.unwrap();
    assert_eq!((probed.width, probed.height), (182, 322));
    assert_eq!(probed.pix_fmt.as_deref(), Some("yuv420p"));
    assert!(
        (probed.duration - 1.25).abs() < 0.06,
        "expected both clips to contribute frames; got {}s",
        probed.duration
    );
    assert!((probed.fps - 24.0).abs() < 0.01);
    let sar = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=sample_aspect_ratio",
            "-of",
            "csv=p=0",
        ])
        .arg(&out_path)
        .output()
        .await
        .unwrap();
    assert!(sar.status.success());
    assert_eq!(String::from_utf8(sar.stdout).unwrap().trim(), "1:1");
}

#[tokio::test]
async fn test_editor_prepare_external_mkv_clip_ge4() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let mkv_path = temp_dir.path().join("external_clip.mkv");
    make_fixture_video(
        &mkv_path, 320, 180, 30, 1.2, "cyan", true, "yuv420p", "mpeg4",
    )
    .await;

    let prepare_before_close = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(mkv_path.to_string_lossy().into_owned()),
    );
    tokio::pin!(prepare_before_close);
    tokio::select! {
        biased;
        _ = &mut prepare_before_close => panic!("Preparation completed without yielding"),
        _ = std::future::ready(()) => {}
    }
    commands::release_editor_assets_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();
    assert_eq!(
        prepare_before_close.await.unwrap_err(),
        "Editor closed while preparing clips"
    );
    assert!(ctrl.lock().await.protected_cache_paths().is_empty());

    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(mkv_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    assert!(prepared.stream_url.contains("/asset/"));
    assert!(!prepared.missing);
    // Source path remains the original MKV while preview path in controller is a converted MP4
    assert!(prepared.source_path.ends_with(".mkv"));
    let (preview_path, clips_dir) = {
        let guard = ctrl.lock().await;
        let reg = guard
            .registered_editor_assets
            .get(&prepared.asset_id)
            .unwrap();
        assert!(reg.source_path.ends_with("external_clip.mkv"));
        assert!(reg
            .preview_path
            .to_string_lossy()
            .ends_with(".converted.mp4"));
        assert!(reg.preview_path.exists());
        (reg.preview_path.clone(), guard.clips_dir.clone())
    };

    // Age converted preview past 7 days: cleanup must protect it while editor holds the asset
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 60 * 60);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&preview_path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    cleanup::cleanup_old_files_for_controller(&clips_dir, 7, &ctrl).await;
    assert!(
        preview_path.exists(),
        "Converted editor preview must stay protected while registered"
    );

    let out_path = temp_dir.path().join("from_mkv.mp4");
    let (tx, _rx) = export_channel();
    commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![TimelineClipSpec {
                asset_id: prepared.asset_id,
                trim_start: 0.0,
                trim_end: prepared.duration,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(out_path.exists());

    // Closing the editor releases cache protection so aged previews can expire
    commands::release_editor_assets_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();
    cleanup::cleanup_old_files_for_controller(&clips_dir, 7, &ctrl).await;
    assert!(
        !preview_path.exists(),
        "Aged converted preview should expire once editor releases its assets"
    );
}

#[tokio::test]
async fn test_editor_draft_persistence_and_missing_clip_rejection_ge5() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let source_game = temp_dir.path().join("game.mp4");
    std::fs::write(&source_game, b"game").unwrap();
    let c1 = temp_dir.path().join("clip1.mp4");
    let c2 = temp_dir.path().join("clip2.mp4");
    make_fixture_video(&c1, 320, 180, 30, 1.0, "red", false, "yuv420p", "libx264").await;
    make_fixture_video(&c2, 320, 180, 30, 1.0, "blue", false, "yuv420p", "libx264").await;

    let (id1, id2) = {
        let guard = ctrl.lock().await;
        let r1 = guard
            .store
            .add_clip(
                source_game.to_str().unwrap(),
                c1.to_str().unwrap(),
                0.0,
                1.0,
            )
            .unwrap();
        let r2 = guard
            .store
            .add_clip(
                source_game.to_str().unwrap(),
                c2.to_str().unwrap(),
                2.0,
                3.0,
            )
            .unwrap();
        (r1.id, r2.id)
    };

    commands::save_editor_draft_logic(
        ctrl.clone(),
        EditorDraft {
            source_video_path: source_game.to_string_lossy().to_string(),
            items: vec![
                EditorDraftItem {
                    clip_id: Some(id1),
                    source_path: c1.to_string_lossy().to_string(),
                    trim_start: 0.1,
                    trim_end: 0.9,
                },
                EditorDraftItem {
                    clip_id: Some(id2),
                    source_path: c2.to_string_lossy().to_string(),
                    trim_start: 0.0,
                    trim_end: 1.0,
                },
            ],
            preset_id: ExportPresetId::Vertical9x16,
            framing_mode: FramingMode::BlurFill,
            transition_secs: 0.3,
            updated_at: None,
        },
    )
    .await
    .unwrap();

    // Delete clip 2 from disk before reloading draft
    std::fs::remove_file(&c2).unwrap();

    let loaded = commands::load_editor_draft_logic(
        ctrl.clone(),
        server.clone(),
        Some(source_game.to_string_lossy().to_string()),
    )
    .await
    .unwrap()
    .expect("draft should exist");

    assert_eq!(loaded.items.len(), 2);
    assert!(!loaded.items[0].clip.missing);
    assert!(loaded.items[1].clip.missing);
    assert_eq!(loaded.preset_id, ExportPresetId::Vertical9x16);
    assert_eq!(loaded.framing_mode, FramingMode::BlurFill);

    commands::delete_clip_logic(ctrl.clone(), id2)
        .await
        .unwrap();
    std::fs::copy(&c1, &c2).unwrap();
    let reused_path = commands::load_editor_draft_logic(
        ctrl.clone(),
        server,
        Some(source_game.to_string_lossy().into_owned()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(reused_path.items[1].clip.missing);

    // Export must reject timelines containing missing clips
    let out_path = temp_dir.path().join("should_fail.mp4");
    let (tx, _rx) = export_channel();
    let err = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: loaded
                .items
                .iter()
                .map(|i| TimelineClipSpec {
                    asset_id: i.clip.asset_id.clone(),
                    trim_start: i.trim_start,
                    trim_end: i.trim_end,
                })
                .collect(),
            preset_id: loaded.preset_id,
            framing_mode: loaded.framing_mode,
            transition_secs: loaded.transition_secs,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_lowercase().contains("missing"),
        "unexpected err: {err}"
    );
    assert!(!out_path.exists());
}

#[tokio::test]
async fn test_editor_export_rejects_input_collision_and_cleans_temp_files_ge7() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let active_source = temp_dir.path().join("active_game.mp4");
    let clip_path = temp_dir.path().join("clip_in.mp4");
    make_fixture_video(
        &active_source,
        320,
        180,
        30,
        1.0,
        "gray",
        false,
        "yuv420p",
        "libx264",
    )
    .await;
    make_fixture_video(
        &clip_path, 320, 180, 30, 1.5, "red", false, "yuv420p", "libx264",
    )
    .await;

    {
        let mut guard = ctrl.lock().await;
        guard.current_video = Some(active_source.clone());
    }

    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(clip_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Destination == input clip must be rejected
    let (tx, _rx) = export_channel();
    let err_in = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![TimelineClipSpec {
                asset_id: prepared.asset_id.clone(),
                trim_start: 0.0,
                trim_end: prepared.duration,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: clip_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap_err();
    assert!(err_in.contains("overwrite"), "err={err_in}");

    // Destination == active source video must be rejected
    let (tx, _rx) = export_channel();
    let err_src = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![TimelineClipSpec {
                asset_id: prepared.asset_id.clone(),
                trim_start: 0.0,
                trim_end: prepared.duration,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: active_source.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap_err();
    assert!(err_src.contains("overwrite"), "err={err_src}");

    #[cfg(unix)]
    {
        let alias = temp_dir.path().join("input_alias.mp4");
        std::os::unix::fs::symlink(&clip_path, &alias).unwrap();
        let (tx, _rx) = export_channel();
        let alias_error = commands::export_video_logic(
            ctrl.clone(),
            ExportRequest {
                clips: vec![TimelineClipSpec {
                    asset_id: prepared.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: prepared.duration,
                }],
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                transition_secs: 0.0,
                output_path: alias.to_string_lossy().into_owned(),
            },
            tx,
        )
        .await
        .unwrap_err();
        assert!(alias_error.contains("overwrite"), "err={alias_error}");
        assert!(std::fs::symlink_metadata(&alias).unwrap().is_symlink());
    }

    // Clean trimmed export leaves zero temp files behind
    let out_dir = temp_dir.path().join("exports");
    std::fs::create_dir_all(&out_dir).unwrap();
    let out_file = out_dir.join("clean_export.mp4");
    std::fs::write(&out_file, b"previous export").unwrap();
    let request = ExportRequest {
        clips: vec![TimelineClipSpec {
            asset_id: prepared.asset_id,
            trim_start: 0.2,
            trim_end: 1.2,
        }],
        preset_id: ExportPresetId::DesktopOriginal,
        framing_mode: FramingMode::Letterbox,
        transition_secs: 0.0,
        output_path: out_file.to_string_lossy().to_string(),
    };
    let (tx, _rx) = export_channel();
    commands::export_video_logic(ctrl.clone(), request.clone(), tx)
        .await
        .unwrap();
    assert!(Exporter::probe_media(&out_file).await.is_ok());

    let directory_target = out_dir.join("directory.mp4");
    std::fs::create_dir(&directory_target).unwrap();
    let (tx, _rx) = export_channel();
    let failure = commands::export_video_logic(
        ctrl,
        ExportRequest {
            output_path: directory_target.to_string_lossy().into_owned(),
            ..request
        },
        tx,
    )
    .await
    .unwrap_err();
    assert!(failure.contains("existing directory"), "{failure}");
    assert!(directory_target.is_dir());

    let leftovers: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| {
            name.ends_with(".exporting.tmp")
                || name.ends_with(".filter.txt")
                || name.ends_with(".concat.txt")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "Unexpected temp files: {:?}",
        leftovers
    );
}

#[tokio::test]
async fn test_editor_cancel_export_releases_semaphore_and_cleans_temp_files() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // Longer fixture + 1080p blur-fill gives a reliable window to cancel mid-encode
    let c1 = temp_dir.path().join("long1.mp4");
    let c2 = temp_dir.path().join("long2.mp4");
    make_fixture_video(&c1, 640, 360, 30, 8.0, "blue", true, "yuv420p", "libx264").await;
    make_fixture_video(&c2, 640, 360, 30, 8.0, "red", true, "yuv420p", "libx264").await;

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c1.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c2.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    let out_dir = temp_dir.path().join("cancel_out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let cancelled_out = out_dir.join("cancelled.mp4");

    let (tx, mut rx) = export_channel();
    let export_handle = tokio::spawn(commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: p1.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p1.duration,
                },
                TimelineClipSpec {
                    asset_id: p2.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: p2.duration,
                },
            ],
            preset_id: ExportPresetId::Vertical9x16,
            framing_mode: FramingMode::BlurFill,
            transition_secs: 0.5,
            output_path: cancelled_out.to_string_lossy().to_string(),
        },
        tx,
    ));

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, ExportStatus::Progress(percent) if percent < 100.0) {
                return;
            }
        }
        panic!("FFmpeg never emitted in-progress encoding status");
    })
    .await
    .unwrap();
    assert!(commands::cancel_export_logic(ctrl.clone()).await.unwrap());

    let res = export_handle.await.unwrap();
    assert!(res.is_err());
    assert!(
        res.unwrap_err().to_lowercase().contains("cancel"),
        "Expected cancellation error"
    );
    assert!(!cancelled_out.exists());

    // Semaphore must be released and zero temp files left behind
    {
        let guard = ctrl.lock().await;
        assert!(!guard.is_exporting());
        assert_eq!(guard.export_semaphore.available_permits(), 1);
    }
    let leftovers: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        leftovers.is_empty(),
        "Leftover files after cancel: {:?}",
        leftovers
    );

    // Follow-up export must succeed proving semaphore and state recovered cleanly
    let followup_out = out_dir.join("followup.mp4");
    let (tx2, _rx2) = export_channel();
    let followup = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![TimelineClipSpec {
                asset_id: p1.asset_id,
                trim_start: 0.0,
                trim_end: 0.5,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: followup_out.to_string_lossy().to_string(),
        },
        tx2,
    )
    .await;
    assert!(followup.is_ok(), "Follow-up export failed: {:?}", followup);
    assert!(followup_out.exists());
}

#[tokio::test]
async fn test_video_server_asset_endpoint_auth_range_and_isolation() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let clip_path = temp_dir.path().join("preview_clip.mp4");
    make_fixture_video(
        &clip_path, 320, 180, 30, 1.0, "green", false, "yuv420p", "libx264",
    )
    .await;

    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(clip_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Parse host:port and path from http://127.0.0.1:{port}/{token}/asset/{asset_id}
    let without_scheme = prepared.stream_url.strip_prefix("http://").unwrap();
    let (addr, req_path) = without_scheme.split_once('/').unwrap();
    let full_path = format!("/{req_path}");
    let token = server.lock().await.token().to_string();

    let send_raw = |raw_req: &str| -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(raw_req.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        String::from_utf8_lossy(&buf).to_string()
    };

    // 1. Authorized Range request returns 206 Partial Content with exact 64 bytes
    let ok_resp = send_raw(&format!(
        "GET {full_path} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-63\r\n\r\n"
    ));
    assert!(
        ok_resp.starts_with("HTTP/1.1 206 Partial Content"),
        "{ok_resp}"
    );
    assert!(ok_resp.contains("Content-Length: 64"), "{ok_resp}");

    // 2. Wrong token returns 403 Forbidden
    let bad_token_resp = send_raw(&format!(
        "GET /00000000000000000000000000000000/asset/{} HTTP/1.1\r\nHost: localhost\r\n\r\n",
        prepared.asset_id
    ));
    assert!(
        bad_token_resp.starts_with("HTTP/1.1 403 Forbidden"),
        "{bad_token_resp}"
    );

    // 3. Unknown asset ID returns 404 Not Found
    let unknown_resp = send_raw(&format!(
        "GET /{token}/asset/nonexistent_asset HTTP/1.1\r\nHost: localhost\r\n\r\n"
    ));
    assert!(
        unknown_resp.starts_with("HTTP/1.1 404 Not Found"),
        "{unknown_resp}"
    );

    // 4. Raw path / traversal attempt returns 404 Not Found
    let traversal_resp = send_raw(&format!(
        "GET /{token}/asset/../../etc/passwd HTTP/1.1\r\nHost: localhost\r\n\r\n"
    ));
    assert!(
        traversal_resp.starts_with("HTTP/1.1 404 Not Found"),
        "{traversal_resp}"
    );
}

#[tokio::test]
async fn test_editor_export_frame_quantized_xfade_preserves_all_clips_and_av_sync() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let src_path = temp_dir.path().join("src_30fps.mp4");
    make_fixture_video(
        &src_path, 320, 180, 30, 2.0, "blue", true, "yuv420p", "libx264",
    )
    .await;

    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(src_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // 7x 0.216s (each quantizes to 6 frames = 0.200s @ 30fps, hard cut) + 1.0s + 1.0s
    // with 0.1s crossfade on the final boundary -> expected 3.300s video & audio.
    let mut clips: Vec<TimelineClipSpec> = (0..7)
        .map(|_| TimelineClipSpec {
            asset_id: prepared.asset_id.clone(),
            trim_start: 0.0,
            trim_end: 0.216,
        })
        .collect();
    clips.push(TimelineClipSpec {
        asset_id: prepared.asset_id.clone(),
        trim_start: 0.0,
        trim_end: 1.0,
    });
    clips.push(TimelineClipSpec {
        asset_id: prepared.asset_id,
        trim_start: 0.0,
        trim_end: 1.0,
    });

    let out_path = temp_dir.path().join("quantized_xfade.mp4");
    let (tx, _rx) = export_channel();
    let result = commands::export_video_logic(
        ctrl,
        ExportRequest {
            clips,
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.1,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(!result.used_stream_copy);
    assert!((result.duration - 3.3).abs() < 0.01);

    let probe_out = Command::new("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_streams"])
        .arg(&out_path)
        .output()
        .await
        .unwrap();
    assert!(probe_out.status.success());

    let root: serde_json::Value = serde_json::from_slice(&probe_out.stdout).unwrap();
    let streams = root["streams"].as_array().unwrap();
    let stream_dur = |kind: &str| -> f64 {
        streams
            .iter()
            .find(|s| s["codec_type"].as_str() == Some(kind))
            .and_then(|s| s["duration"].as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("missing {kind} duration in {root}"))
    };
    let video_dur = stream_dur("video");
    let audio_dur = stream_dur("audio");

    assert!(
        (video_dur - 3.3).abs() < 0.07,
        "expected full ~3.3s video (no dropped final clip), got {video_dur}s"
    );
    assert!(
        (audio_dur - 3.3).abs() < 0.07,
        "expected ~3.3s audio, got {audio_dur}s"
    );
    assert!(
        (video_dur - audio_dur).abs() < 0.07,
        "A/V duration desync: video={video_dur}s audio={audio_dur}s"
    );
}

#[tokio::test]
async fn test_editor_export_rejects_stream_copy_for_edit_list_and_display_vflip() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // 6s base MP4 with default GOP so `-ss 2.0 -t 3.0 -c copy` produces an edit-list pre-roll
    let base_path = temp_dir.path().join("base_6s.mp4");
    make_fixture_video(
        &base_path, 320, 180, 30, 6.0, "green", true, "yuv420p", "libx264",
    )
    .await;

    let elst_path = temp_dir.path().join("edit_list.mp4");
    let elst_cmd = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", "2.0", "-i"])
        .arg(&base_path)
        .args(["-t", "3.0", "-c", "copy", "-y"])
        .arg(&elst_path)
        .output()
        .await
        .unwrap();
    assert!(
        elst_cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&elst_cmd.stderr)
    );

    // Clean 1.5s clip remuxed with `-display_vflip` (Display Matrix with rotation: 0)
    let short_path = temp_dir.path().join("short_clean.mp4");
    make_fixture_video(
        &short_path,
        320,
        180,
        30,
        1.5,
        "red",
        true,
        "yuv420p",
        "libx264",
    )
    .await;
    let vflip_path = temp_dir.path().join("vflip.mp4");
    let vflip_cmd = Command::new("ffmpeg")
        .args(["-v", "error", "-display_vflip", "-i"])
        .arg(&short_path)
        .args(["-c", "copy", "-y"])
        .arg(&vflip_path)
        .output()
        .await
        .unwrap();
    assert!(
        vflip_cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&vflip_cmd.stderr)
    );

    let elst_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(elst_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let vflip_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(vflip_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // 1. Edit-list clip must fall back to normalized encode (no leaked pre-roll)
    let elst_out = temp_dir.path().join("elst_out.mp4");
    let (tx, _rx) = export_channel();
    let elst_res = commands::export_video_logic(
        ctrl.clone(),
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: elst_prep.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: elst_prep.duration,
                },
                TimelineClipSpec {
                    asset_id: elst_prep.asset_id,
                    trim_start: 0.0,
                    trim_end: elst_prep.duration,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: elst_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(
        !elst_res.used_stream_copy,
        "edit-list clip must not use stream-copy fast-path"
    );
    let elst_probed = Exporter::probe_media(&elst_out).await.unwrap();
    let expected_elst_dur = elst_prep.duration * 2.0;
    assert!(
        (elst_probed.duration - expected_elst_dur).abs() < 0.25,
        "expected ~{expected_elst_dur}s without leaked pre-roll, got {}s",
        elst_probed.duration
    );

    // 2. Display Matrix vertical flip (rotation: 0) must not use stream-copy fast-path
    let vflip_out = temp_dir.path().join("vflip_out.mp4");
    let (tx, _rx) = export_channel();
    let vflip_res = commands::export_video_logic(
        ctrl,
        ExportRequest {
            clips: vec![
                TimelineClipSpec {
                    asset_id: vflip_prep.asset_id.clone(),
                    trim_start: 0.0,
                    trim_end: vflip_prep.duration,
                },
                TimelineClipSpec {
                    asset_id: vflip_prep.asset_id,
                    trim_start: 0.0,
                    trim_end: vflip_prep.duration,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            transition_secs: 0.0,
            output_path: vflip_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    assert!(
        !vflip_res.used_stream_copy,
        "-display_vflip clip must not use stream-copy fast-path"
    );
    let vflip_probed = Exporter::probe_media(&vflip_out).await.unwrap();
    assert!(
        (vflip_probed.duration - 3.0).abs() < 0.2,
        "expected ~3.0s vflip output, got {}s",
        vflip_probed.duration
    );
}

#[tokio::test]
async fn test_editor_probe_mkv_prefers_stream_tags_duration_over_format_duration() {
    let temp_dir = TempDir::new().unwrap();
    let mkv_path = temp_dir.path().join("skewed_streams.mkv");

    // MKV with 1.0s video stream + 3.0s audio stream (format.duration ~= 3.0s, v.tags.DURATION = 1.0s)
    let mkv_cmd = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=320x180:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-y",
        ])
        .arg(&mkv_path)
        .output()
        .await
        .unwrap();
    assert!(
        mkv_cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&mkv_cmd.stderr)
    );

    let probed = Exporter::probe_media(&mkv_path).await.unwrap();
    assert!(
        (probed.duration - 1.0).abs() < 0.15,
        "expected ~1.0s video stream tags.DURATION instead of ~3.0s format.duration, got {}s",
        probed.duration
    );
}

// ---------------------------------------------------------------------------
// Pro NLE Core Integration Tests (GE1–GE7, GE9)
// ---------------------------------------------------------------------------

fn encode_base64_test(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

async fn create_solid_video_fixture(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    duration_secs: f64,
    color: &str,
    audio_freq: Option<u32>,
) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c={color}:s={width}x{height}:r={fps}:d={duration_secs}"),
    ]);
    if let Some(freq) = audio_freq {
        cmd.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=f={freq}:r=48000:d={duration_secs}"),
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ]);
    }
    cmd.args([
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-preset",
        "ultrafast",
        "-y",
    ])
    .arg(path);
    let out = cmd.output().await.unwrap();
    assert!(
        out.status.success(),
        "Failed to create video fixture {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn create_audio_tone_fixture(path: &Path, freq: u32, duration_secs: f64) {
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=f={freq}:r=48000:d={duration_secs}"),
            "-c:a",
            "pcm_s16le",
            "-y",
        ])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "Failed to create audio fixture {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn create_solid_png_fixture(path: &Path, width: u32, height: u32, color: &str) {
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:s={width}x{height}:d=0.1"),
            "-frames:v",
            "1",
            "-y",
        ])
        .arg(path)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "Failed to create PNG fixture {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn sample_rgb_at(video_path: &Path, time_secs: f64) -> (u8, u8, u8) {
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-ss",
            &format!("{time_secs:.3}"),
            "-i",
            video_path.to_str().unwrap(),
            "-frames:v",
            "1",
            "-vf",
            "scale=1:1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success() && out.stdout.len() >= 3,
        "Failed to sample RGB at {time_secs}s from {}: {}",
        video_path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.stdout[0], out.stdout[1], out.stdout[2])
}

async fn sample_audio_rms(video_path: &Path, start_secs: f64, dur_secs: f64) -> f64 {
    sample_audio_band_rms(video_path, start_secs, dur_secs, None).await
}

async fn sample_audio_band_rms(
    video_path: &Path,
    start_secs: f64,
    dur_secs: f64,
    audio_filter: Option<&str>,
) -> f64 {
    let mut args = vec![
        "-v".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        format!("{start_secs:.3}"),
        "-t".to_string(),
        format!("{dur_secs:.3}"),
        "-i".to_string(),
        video_path.to_str().unwrap().to_string(),
        "-vn".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        if audio_filter.is_some() {
            "48000".to_string()
        } else {
            "8000".to_string()
        },
    ];
    if let Some(af) = audio_filter {
        args.push("-af".to_string());
        args.push(af.to_string());
    }
    args.extend(["-f".to_string(), "f32le".to_string(), "pipe:1".to_string()]);
    let out = Command::new("ffmpeg").args(&args).output().await.unwrap();
    assert!(
        out.status.success(),
        "Failed to sample audio RMS from {}: {}",
        video_path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for &chunk in out.stdout.as_chunks::<4>().0 {
        let s = f32::from_le_bytes(chunk) as f64;
        if s.is_finite() {
            sum_sq += s * s;
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum_sq / count as f64).sqrt()
    }
}

fn default_nle_clip_spec(asset_id: String, trim_start: f64, trim_end: f64) -> NleClipSpec {
    NleClipSpec {
        asset_id,
        trim_start,
        trim_end,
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

#[tokio::test]
async fn test_nle_ge1_preserves_source_audio_delay_through_trim_and_speed() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    let delayed = temp_dir.path().join("delayed.mp4");
    create_solid_video_fixture(&source, 160, 90, 30, 1.5, "blue", Some(440)).await;
    let remux = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&source)
        .args(["-itsoffset", "0.6", "-i"])
        .arg(&source)
        .args(["-map", "0:v", "-map", "1:a", "-c", "copy", "-t", "1.5"])
        .arg(&delayed)
        .output()
        .await
        .unwrap();
    assert!(remux.status.success(), "{:?}", remux.stderr);
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(delayed.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();

    for (index, start, end, speed, audible_at) in [
        (0, 0.0, 1.5, 1.0, Some(0.85)),
        (1, 0.2, 1.4, 2.0, Some(0.35)),
        (2, 0.0, 0.4, 1.0, None),
    ] {
        let mut clip = default_nle_clip_spec(prepared.asset_id.clone(), start, end);
        clip.speed = speed;
        let output = temp_dir.path().join(format!("delay_{index}.mp4"));
        let (tx, _rx) = export_channel();
        commands::export_nle_video_logic(
            ctrl.clone(),
            NleExportRequest {
                clips: vec![clip],
                transitions: vec![],
                audio_clips: vec![],
                overlays: vec![],
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                custom_export: Some(CustomExportSettings {
                    width: Some(160),
                    height: Some(90),
                    ..CustomExportSettings::default()
                }),
                output_path: output.to_string_lossy().into_owned(),
            },
            tx,
        )
        .await
        .unwrap();
        let probe = Exporter::probe_media(&output).await.unwrap();
        assert!(probe.has_audio);
        assert!((probe.duration - (end - start) / speed).abs() < 0.04);
        let before = sample_audio_rms(&output, 0.03, 0.1).await;
        assert!(
            before < 0.001,
            "case {index}: source delay erased, early RMS={before}"
        );
        if let Some(time) = audible_at {
            let during = sample_audio_rms(&output, time, 0.1).await;
            assert!(
                during > 0.03,
                "case {index}: delayed tone missing, RMS={during}"
            );
        } else {
            assert!(sample_audio_rms(&output, 0.2, 0.1).await < 0.001);
        }
    }
}

#[tokio::test]
async fn test_nle_ge9_lossless_crf_zero_exports_h264() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    create_solid_video_fixture(&source, 160, 90, 30, 0.5, "red", None).await;
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let output = temp_dir.path().join("lossless.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                prepared.asset_id,
                0.0,
                prepared.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                crf: Some(0),
                ..CustomExportSettings::default()
            }),
            output_path: output.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let probe = Exporter::probe_media(&output).await.unwrap();
    assert_eq!(probe.video_codec.as_deref(), Some("h264"));
    let (r, g, b) = sample_rgb_at(&output, 0.2).await;
    assert!(r > 200 && g < 30 && b < 30, "RGB={r},{g},{b}");
}

#[tokio::test]
async fn test_nle_ge1_speed_audio_fades_and_per_boundary_xfade() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let c1_path = temp_dir.path().join("c1.mp4");
    let c2_path = temp_dir.path().join("c2.mp4");
    let c3_path = temp_dir.path().join("c3.mp4");
    create_solid_video_fixture(&c1_path, 320, 180, 30, 1.0, "red", Some(440)).await;
    create_solid_video_fixture(&c2_path, 320, 180, 30, 2.5, "green", Some(660)).await;
    create_solid_video_fixture(&c3_path, 320, 180, 30, 2.0, "blue", Some(880)).await;

    let p1 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c1_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p2 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c2_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();
    let p3 = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(c3_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Clip 1: 0.5s at 0.25x -> 2.0s (muted)
    let mut s1 = default_nle_clip_spec(p1.asset_id, 0.0, 0.5);
    s1.speed = 0.25;
    s1.muted = true;

    // Clip 2: 2.5s at 2.5x -> 1.0s (boosted 1.5x, fade in/out 0.25s)
    let mut s2 = default_nle_clip_spec(p2.asset_id, 0.0, 2.5);
    s2.speed = 2.5;
    s2.volume = 1.5;
    s2.audio_fade_in = 0.25;
    s2.audio_fade_out = 0.25;

    // Clip 3: 2.0s at 1.0x -> 2.0s (normal volume 0.5)
    let mut s3 = default_nle_clip_spec(p3.asset_id, 0.0, 2.0);
    s3.volume = 0.5;

    let out_path = temp_dir.path().join("ge1_out.mp4");
    let (tx, _rx) = export_channel();
    let res = commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![s1, s2, s3],
            transitions: vec![
                BoundaryTransition {
                    kind: TransitionKind::Fade,
                    duration: 0.3,
                },
                BoundaryTransition {
                    kind: TransitionKind::WipeLeft,
                    duration: 0.3,
                },
            ],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                fps: Some(30.0),
                ..CustomExportSettings::default()
            }),
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    assert!(!res.used_stream_copy);
    let probed = Exporter::probe_media(&out_path).await.unwrap();
    assert!(probed.has_audio);
    // Expected: 2.0 + 1.0 + 2.0 - 0.3 - 0.3 = 4.4s
    assert!(
        (probed.duration - 4.4).abs() < 0.2,
        "expected ~4.4s post-speed xfade duration, got {}s",
        probed.duration
    );

    // Muted Clip 1 interior should be silent, Clip 2 interior loud (> Clip 3 at 0.5 vol)
    let rms_muted = sample_audio_rms(&out_path, 0.2, 1.2).await;
    let rms_boosted = sample_audio_rms(&out_path, 2.05, 0.3).await;
    let rms_half = sample_audio_rms(&out_path, 3.2, 0.8).await;
    assert!(
        rms_muted < 0.01,
        "muted clip 1 should be silent, got rms={rms_muted}"
    );
    assert!(
        rms_boosted > 0.1 && rms_boosted > rms_half * 2.0,
        "boosted clip 2 (rms={rms_boosted}) should exceed 0.5-vol clip 3 (rms={rms_half})"
    );
    assert!(
        rms_half > 0.03,
        "clip 3 should be audible, got rms={rms_half}"
    );
}

#[tokio::test]
async fn test_nle_ge5_gif_logo_with_literal_filename() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    create_solid_video_fixture(&source, 160, 90, 30, 1.5, "blue", None).await;
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let image = temp_dir.path().join("logo%03d.gif");
    let image_result = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=lime:s=160x90:d=0.1",
            "-frames:v",
            "1",
        ])
        .arg(&image)
        .output()
        .await
        .unwrap();
    assert!(image_result.status.success(), "{:?}", image_result.stderr);
    let image_asset = commands::prepare_editor_image_logic(
        ctrl.clone(),
        server,
        image.to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    let output = temp_dir.path().join("gif_overlay.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                prepared.asset_id,
                0.0,
                prepared.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![ExportOverlaySpec::ImageAsset {
                asset_id: image_asset.asset_id,
                start_time: 0.3,
                end_time: 1.0,
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                opacity: 1.0,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: output.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    for (time, green) in [(0.1, false), (0.6, true), (1.2, false)] {
        let (r, g, b) = sample_rgb_at(&output, time).await;
        assert!(
            if green {
                g > 200 && b < 30
            } else {
                b > 200 && g < 30
            },
            "t={time}: RGB={r},{g},{b}"
        );
    }
}

#[tokio::test]
async fn test_nle_cancel_preserves_destination_and_cleans_staged_overlays() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    create_solid_video_fixture(&source, 640, 360, 30, 8.0, "blue", Some(440)).await;
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let png = temp_dir.path().join("overlay.png");
    create_solid_png_fixture(&png, 64, 64, "lime").await;
    let output_dir = temp_dir.path().join("exports");
    std::fs::create_dir(&output_dir).unwrap();
    let output = output_dir.join("cancelled.mp4");
    std::fs::write(&output, b"previous export").unwrap();
    let request = NleExportRequest {
        clips: vec![default_nle_clip_spec(
            prepared.asset_id,
            0.0,
            prepared.duration,
        )],
        transitions: vec![],
        audio_clips: vec![],
        overlays: vec![ExportOverlaySpec::RasterizedPng {
            start_time: 0.0,
            end_time: 8.0,
            opacity: 0.5,
            png_base64: encode_base64_test(&std::fs::read(png).unwrap()),
        }],
        preset_id: ExportPresetId::YouTube1080p,
        framing_mode: FramingMode::BlurFill,
        custom_export: None,
        output_path: output.to_string_lossy().into_owned(),
    };
    let (tx, mut rx) = export_channel();
    let handle = tokio::spawn(commands::export_nle_video_logic(
        ctrl.clone(),
        request.clone(),
        tx,
    ));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(status) = rx.recv().await {
            if matches!(status, ExportStatus::Progress(pct) if pct < 100.0) {
                return;
            }
        }
        panic!("NLE export finished without an in-progress event");
    })
    .await
    .unwrap();
    assert!(commands::cancel_export_logic(ctrl.clone()).await.unwrap());
    let error = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.contains("cancel"), "{error}");
    assert_eq!(std::fs::read(&output).unwrap(), b"previous export");
    assert!(std::fs::read_dir(&output_dir).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".buzzercut.")));
    {
        let guard = ctrl.lock().await;
        assert!(!guard.is_exporting());
        assert!(guard.active_export_cancel.is_none());
    }
    let mut followup = request;
    followup.clips[0].trim_end = 0.3;
    followup.custom_export = Some(CustomExportSettings {
        width: Some(320),
        height: Some(180),
        ..CustomExportSettings::default()
    });
    followup.output_path = output_dir
        .join("followup.mp4")
        .to_string_lossy()
        .into_owned();
    let (tx, _rx) = export_channel();
    assert!(commands::export_nle_video_logic(ctrl, followup, tx)
        .await
        .is_ok());
}

#[tokio::test]
async fn test_nle_ge2_stream_copy_disabled_when_nle_edits_active() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let black_path = temp_dir.path().join("black.mp4");
    create_solid_video_fixture(&black_path, 320, 180, 30, 1.5, "black", Some(440)).await;

    let prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(black_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Untrimmed DesktopOriginal clip with additive brightness edit must NOT stream-copy
    let mut spec = default_nle_clip_spec(prep.asset_id, 0.0, prep.duration);
    spec.color.brightness = 0.25;

    let out_path = temp_dir.path().join("ge2_bright.mp4");
    let (tx, _rx) = export_channel();
    let res = commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![spec],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    assert!(
        !res.used_stream_copy,
        "color edit must disable stream-copy fast path"
    );
    let (r, g, b) = sample_rgb_at(&out_path, 0.5).await;
    assert!(
        r > 40 && g > 40 && b > 40,
        "expected brightness edit to lift black frame above 40, got ({r}, {g}, {b})"
    );
}

#[tokio::test]
async fn test_nle_ge3_rotate_flip_crop_color_and_even_dimensions() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // Left half red (160x180), right half blue (160x180) -> 320x180 split frame
    let split_path = temp_dir.path().join("split.mp4");
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=160x180:r=30:d=1.5",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x180:r=30:d=1.5",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2[v]",
            "-map",
            "[v]",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "ultrafast",
            "-y",
        ])
        .arg(&split_path)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(split_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Rotate 90° CW -> red becomes top half, blue becomes bottom half;
    // flip_v swaps top/bottom -> blue is now top half; crop top 45% -> pure blue frame!
    let mut spec = default_nle_clip_spec(prep.asset_id, 0.0, prep.duration);
    spec.rotation = 90;
    spec.flip_v = true;
    spec.crop = Some(NormalizedCrop {
        x: 0.01,
        y: 0.01,
        width: 0.98,
        height: 0.45,
    });
    spec.color = ColorAdjustments {
        brightness: 0.05,
        contrast: 1.1,
        saturation: 1.2,
        gamma: 1.0,
    };

    // 1. DesktopOriginal should produce post-rotation portrait even dimensions (180x320)
    let desktop_out = temp_dir.path().join("ge3_desktop.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![spec.clone()],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::CenterCrop,
            custom_export: None,
            output_path: desktop_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    let desktop_probe = Exporter::probe_media(&desktop_out).await.unwrap();
    assert_eq!((desktop_probe.width, desktop_probe.height), (180, 320));
    assert_eq!(desktop_probe.width % 2, 0);
    assert_eq!(desktop_probe.height % 2, 0);
    let (r, _g, b) = sample_rgb_at(&desktop_out, 0.5).await;
    assert!(
        u16::from(b) > u16::from(r) + 80,
        "rotated+flipped+cropped frame should be predominantly blue, got rgb=({r}, {_g}, {b})"
    );

    // 2. Vertical9x16 preset -> 1080x1920
    let vert_out = temp_dir.path().join("ge3_vertical.mp4");
    let (tx2, _rx2) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![spec],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::Vertical9x16,
            framing_mode: FramingMode::BlurFill,
            custom_export: None,
            output_path: vert_out.to_string_lossy().to_string(),
        },
        tx2,
    )
    .await
    .unwrap();
    let vert_probe = Exporter::probe_media(&vert_out).await.unwrap();
    assert_eq!((vert_probe.width, vert_probe.height), (1080, 1920));

    // 3. Full-Range BT.709 YUV color/gamma parity between export `eq` and preview SVG filter (`B6`)
    fn preview_svg_bt709_yuv_eq(rgb: (u8, u8, u8), color: &ColorAdjustments) -> (u8, u8, u8) {
        let r = rgb.0 as f64 / 255.0;
        let g = rgb.1 as f64 / 255.0;
        let b = rgb.2 as f64 / 255.0;
        let mut y = 0.212600 * r + 0.715200 * g + 0.072200 * b;
        let mut cb = -0.114572 * r - 0.385428 * g + 0.500000 * b + 0.5;
        let mut cr = 0.500000 * r - 0.454153 * g - 0.045847 * b + 0.5;
        y = (y * color.contrast + 0.5 * (1.0 - color.contrast) + color.brightness).clamp(0.0, 1.0);
        cb = (cb * color.saturation + 0.5 * (1.0 - color.saturation)).clamp(0.0, 1.0);
        cr = (cr * color.saturation + 0.5 * (1.0 - color.saturation)).clamp(0.0, 1.0);
        y = if y > 0.0 {
            y.powf(1.0 / color.gamma.max(0.1)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ro = (y + 1.574800 * (cr - 0.5)).clamp(0.0, 1.0);
        let go = (y - 0.187324 * (cb - 0.5) - 0.468124 * (cr - 0.5)).clamp(0.0, 1.0);
        let bo = (y + 1.855600 * (cb - 0.5)).clamp(0.0, 1.0);
        (
            (ro * 255.0).round() as u8,
            (go * 255.0).round() as u8,
            (bo * 255.0).round() as u8,
        )
    }

    let parity_cases: [(&str, &str, ColorAdjustments); 4] = [
        (
            "black_gamma2",
            "0x000000",
            ColorAdjustments {
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.0,
                gamma: 2.0,
            },
        ),
        (
            "black_bright025",
            "0x000000",
            ColorAdjustments {
                brightness: 0.25,
                contrast: 1.0,
                saturation: 1.0,
                gamma: 1.0,
            },
        ),
        (
            "gray_combined",
            "0x808080",
            ColorAdjustments {
                brightness: 0.15,
                contrast: 1.3,
                saturation: 1.0,
                gamma: 1.4,
            },
        ),
        (
            "red_sat_gamma",
            "0xdc2828",
            ColorAdjustments {
                brightness: 0.0,
                contrast: 1.0,
                saturation: 1.5,
                gamma: 1.5,
            },
        ),
    ];

    for (label, hex_color, color) in parity_cases {
        let src_clip = temp_dir.path().join(format!("parity_src_{label}.mp4"));
        create_solid_video_fixture(&src_clip, 64, 64, 30, 0.5, hex_color, None).await;
        let src_rgb = sample_rgb_at(&src_clip, 0.2).await;
        let prep_p = commands::prepare_editor_clip_logic(
            ctrl.clone(),
            server.clone(),
            None,
            Some(src_clip.to_string_lossy().to_string()),
        )
        .await
        .unwrap();
        let mut pspec = default_nle_clip_spec(prep_p.asset_id, 0.0, prep_p.duration);
        pspec.color = color;
        let dst_clip = temp_dir.path().join(format!("parity_out_{label}.mp4"));
        let (tx_p, _rx_p) = export_channel();
        commands::export_nle_video_logic(
            ctrl.clone(),
            NleExportRequest {
                clips: vec![pspec],
                transitions: vec![],
                audio_clips: vec![],
                overlays: vec![],
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                custom_export: Some(CustomExportSettings {
                    width: Some(64),
                    height: Some(64),
                    crf: Some(16),
                    ..CustomExportSettings::default()
                }),
                output_path: dst_clip.to_string_lossy().to_string(),
            },
            tx_p,
        )
        .await
        .unwrap();
        let exp_rgb = sample_rgb_at(&dst_clip, 0.2).await;
        let svg_rgb = preview_svg_bt709_yuv_eq(src_rgb, &color);
        let max_diff = [
            exp_rgb.0.abs_diff(svg_rgb.0),
            exp_rgb.1.abs_diff(svg_rgb.1),
            exp_rgb.2.abs_diff(svg_rgb.2),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        assert!(
            max_diff <= 6,
            "BT.709 YUV color/gamma parity failed for {label}: src={src_rgb:?}, export={exp_rgb:?}, svg_yuv={svg_rgb:?}, max_diff={max_diff}"
        );
    }
}

#[tokio::test]
async fn test_nle_ge4_multitrack_audio_trim_offset_ducking_loudnorm_and_video_only() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // Silent 4s video
    let silent_path = temp_dir.path().join("silent.mp4");
    create_solid_video_fixture(&silent_path, 320, 180, 30, 4.0, "navy", None).await;
    let silent_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(silent_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Part A: Silent-only video with NO external audio remains video-only (`audio_out_label = None`)
    let vo_out = temp_dir.path().join("ge4_video_only.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                silent_prep.asset_id.clone(),
                0.0,
                silent_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                ..CustomExportSettings::default()
            }),
            output_path: vo_out.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();
    let vo_probe = Exporter::probe_media(&vo_out).await.unwrap();
    assert!(
        !vo_probe.has_audio,
        "silent video with no external audio must emit video-only output"
    );

    // Part B: Silent video + 6s external audio (2400 Hz tone for clean frequency separation in Part C)
    // with nonzero trim_start=2.0, trim_end=4.0, offset=1.5s, duck=true, loudnorm=true
    let music_path = temp_dir.path().join("music.wav");
    create_audio_tone_fixture(&music_path, 2400, 6.0).await;
    let music_prep = commands::prepare_editor_audio_logic(
        ctrl.clone(),
        server.clone(),
        music_path.to_string_lossy().to_string(),
    )
    .await
    .unwrap();

    let trimmed_out = temp_dir.path().join("ge4_trimmed_offset.mp4");
    let (tx2, _rx2) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                silent_prep.asset_id,
                0.0,
                silent_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![AudioTrackClipSpec {
                asset_id: music_prep.asset_id.clone(),
                track_index: 0,
                timeline_offset: 1.5,
                trim_start: 2.0,
                trim_end: 4.0,
                volume: 0.9,
                muted: false,
                fade_in: 0.1,
                fade_out: 0.1,
                duck_under_video: true,
            }],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                loudnorm: true,
                ..CustomExportSettings::default()
            }),
            output_path: trimmed_out.to_string_lossy().to_string(),
        },
        tx2,
    )
    .await
    .unwrap();

    let trimmed_probe = Exporter::probe_media(&trimmed_out).await.unwrap();
    assert!(trimmed_probe.has_audio);
    assert!(
        (trimmed_probe.duration - 4.0).abs() < 0.2,
        "output duration must match video (4.0s), got {}s",
        trimmed_probe.duration
    );
    let rms_before = sample_audio_rms(&trimmed_out, 0.2, 1.0).await;
    let rms_during = sample_audio_rms(&trimmed_out, 1.8, 1.4).await;
    let rms_after = sample_audio_rms(&trimmed_out, 3.65, 0.25).await;
    assert!(
        rms_before < 0.02,
        "expected silence before 1.5s offset, got rms={rms_before}"
    );
    assert!(
        rms_during > 0.08,
        "expected audible trimmed audio during [1.5s, 3.5s], got rms={rms_during}"
    );
    assert!(
        rms_after < 0.02,
        "expected silence after 3.5s audio end, got rms={rms_after}"
    );

    // Part C: Audio-bearing video clip with loud [0..1.5s], silent [1.5..3.5s], loud [3.5..5.0s]
    // Verify signal-dependent `sidechaincompress` ducks during loud main audio and releases during silent interval!
    let burst_video = temp_dir.path().join("burst.mp4");
    let burst_cmd = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=gray:s=320x180:r=30:d=5",
            "-f",
            "lavfi",
            "-i",
            "sine=f=200:r=48000:d=5",
            "-filter_complex",
            "[1:a]volume='if(between(t,1.5,3.5),0,4.0)':eval=frame[a]",
            "-map",
            "0:v",
            "-map",
            "[a]",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-y",
        ])
        .arg(&burst_video)
        .output()
        .await
        .unwrap();
    assert!(
        burst_cmd.status.success(),
        "{}",
        String::from_utf8_lossy(&burst_cmd.stderr)
    );

    let burst_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(burst_video.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Export with ducked music AND compare silent-video-interval energy (where music must be full/released)
    let duck_out = temp_dir.path().join("ge4_ducked.mp4");
    let (tx3, _rx3) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                burst_prep.asset_id,
                0.0,
                burst_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![AudioTrackClipSpec {
                asset_id: music_prep.asset_id,
                track_index: 0,
                timeline_offset: 0.0,
                trim_start: 0.0,
                trim_end: 5.0,
                volume: 0.6,
                muted: false,
                fade_in: 0.0,
                fade_out: 0.0,
                duck_under_video: true,
            }],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                ..CustomExportSettings::default()
            }),
            output_path: duck_out.to_string_lossy().to_string(),
        },
        tx3,
    )
    .await
    .unwrap();

    let duck_probe = Exporter::probe_media(&duck_out).await.unwrap();
    assert!((duck_probe.duration - 5.0).abs() < 0.2);
    // During [0.4s..1.3s], loud 200 Hz main video audio triggers sidechain ducking on the 2400 Hz music;
    // during [2.0s..3.2s], main video is silent so music releases cleanly back to full level.
    let rms_loud_burst = sample_audio_rms(&duck_out, 0.4, 0.9).await;
    let music_rms_ducked =
        sample_audio_band_rms(&duck_out, 0.4, 0.9, Some("highpass=f=1500,highpass=f=1500")).await;
    let music_rms_released =
        sample_audio_band_rms(&duck_out, 2.0, 1.2, Some("highpass=f=1500,highpass=f=1500")).await;
    assert!(
        rms_loud_burst > 0.2,
        "loud burst interval [0.4..1.3s] should carry strong main audio, got rms={rms_loud_burst}"
    );
    assert!(
        music_rms_released > 0.04,
        "music must release from sidechain ducking during quiet interval [2.0..3.2s], got highpass rms={music_rms_released}"
    );
    assert!(
        music_rms_ducked < music_rms_released * 0.65,
        "music must be attenuated by sidechaincompress during loud main audio: ducked={music_rms_ducked}, released={music_rms_released}"
    );
}

#[tokio::test]
async fn test_nle_ge5_delayed_overlays_temp_cleanup_and_input_collision_protection() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let base_video = temp_dir.path().join("blue.mp4");
    create_solid_video_fixture(&base_video, 320, 180, 30, 4.0, "blue", None).await;
    let video_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(base_video.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    let audio_file = temp_dir.path().join("bgm.wav");
    create_audio_tone_fixture(&audio_file, 440, 2.0).await;
    let audio_orig_bytes = std::fs::read(&audio_file).unwrap();
    let audio_prep = commands::prepare_editor_audio_logic(
        ctrl.clone(),
        server.clone(),
        audio_file.to_string_lossy().to_string(),
    )
    .await
    .unwrap();

    let logo_png = temp_dir.path().join("logo_green.png");
    create_solid_png_fixture(&logo_png, 320, 180, "lime").await;
    let logo_orig_bytes = std::fs::read(&logo_png).unwrap();
    let logo_prep = commands::prepare_editor_image_logic(
        ctrl.clone(),
        server,
        logo_png.to_string_lossy().to_string(),
    )
    .await
    .unwrap();

    let raster_png = temp_dir.path().join("raster_red.png");
    create_solid_png_fixture(&raster_png, 320, 180, "red").await;
    let raster_b64 = format!(
        "data:image/png;base64,{}",
        encode_base64_test(&std::fs::read(&raster_png).unwrap())
    );

    // 1. Delayed overlays [1.0s..2.5s] on 4.0s blue video (raster red + full-frame green logo on top)
    let out_dir = temp_dir.path().join("exports");
    std::fs::create_dir_all(&out_dir).unwrap();
    let out_path = out_dir.join("ge5_overlay.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                video_prep.asset_id.clone(),
                0.0,
                video_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![
                ExportOverlaySpec::RasterizedPng {
                    start_time: 1.0,
                    end_time: 2.5,
                    opacity: 1.0,
                    png_base64: raster_b64,
                },
                ExportOverlaySpec::ImageAsset {
                    asset_id: logo_prep.asset_id.clone(),
                    start_time: 1.0,
                    end_time: 2.5,
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    opacity: 1.0,
                },
            ],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                ..CustomExportSettings::default()
            }),
            output_path: out_path.to_string_lossy().to_string(),
        },
        tx,
    )
    .await
    .unwrap();

    // Assert before (0.3s -> blue), during (1.7s -> green overlay visible), after (3.2s -> blue)
    let (r0, g0, b0) = sample_rgb_at(&out_path, 0.3).await;
    let (r1, g1, b1) = sample_rgb_at(&out_path, 1.7).await;
    let (r2, g2, b2) = sample_rgb_at(&out_path, 3.2).await;
    assert!(
        u16::from(b0) > u16::from(r0) + 80 && u16::from(b0) > u16::from(g0) + 80,
        "t=0.3s should be blue, got ({r0},{g0},{b0})"
    );
    assert!(
        u16::from(g1) > u16::from(b1) + 80,
        "t=1.7s delayed overlay must be visible (green), got ({r1},{g1},{b1})"
    );
    assert!(
        u16::from(b2) > u16::from(r2) + 80 && u16::from(b2) > u16::from(g2) + 80,
        "t=3.2s should return to blue, got ({r2},{g2},{b2})"
    );

    // Verify zero temp files leaked in export directory
    let leftover: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".buzzercut."))
        .collect();
    assert!(leftover.is_empty(), "leaked temp files: {:?}", leftover);

    // 2. Reject invalid PNG payload
    let (tx_bad, _rx_bad) = export_channel();
    let bad_res = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                video_prep.asset_id.clone(),
                0.0,
                video_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![ExportOverlaySpec::RasterizedPng {
                start_time: 0.0,
                end_time: 1.0,
                opacity: 1.0,
                png_base64: encode_base64_test(b"NOT_A_PNG_HEADER_AT_ALL"),
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: out_dir.join("bad_png.mp4").to_string_lossy().to_string(),
        },
        tx_bad,
    )
    .await;
    assert!(bad_res.is_err(), "non-PNG payload must be rejected");

    // 3. Destination collision against input audio file and input logo image must fail & preserve bytes
    let (tx_col_a, _rx_col_a) = export_channel();
    let col_a = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                video_prep.asset_id.clone(),
                0.0,
                video_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![AudioTrackClipSpec {
                asset_id: audio_prep.asset_id,
                track_index: 0,
                timeline_offset: 0.0,
                trim_start: 0.0,
                trim_end: 1.0,
                volume: 1.0,
                muted: false,
                fade_in: 0.0,
                fade_out: 0.0,
                duck_under_video: false,
            }],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: audio_file.to_string_lossy().to_string(),
        },
        tx_col_a,
    )
    .await;
    assert!(col_a.is_err(), "colliding with input audio must fail");
    assert_eq!(
        std::fs::read(&audio_file).unwrap(),
        audio_orig_bytes,
        "input audio bytes must remain untouched"
    );

    let (tx_col_i, _rx_col_i) = export_channel();
    let col_i = commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                video_prep.asset_id,
                0.0,
                video_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![ExportOverlaySpec::ImageAsset {
                asset_id: logo_prep.asset_id,
                start_time: 0.0,
                end_time: 1.0,
                x: 0.0,
                y: 0.0,
                width: 0.2,
                height: 0.2,
                opacity: 1.0,
            }],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: logo_png.to_string_lossy().to_string(),
        },
        tx_col_i,
    )
    .await;
    assert!(
        col_i.is_err(),
        "colliding with input overlay image must fail"
    );
    assert_eq!(
        std::fs::read(&logo_png).unwrap(),
        logo_orig_bytes,
        "input image bytes must remain untouched"
    );
}

#[tokio::test]
async fn test_nle_ge6_thumbnails_waveforms_concurrent_cache_auth_and_cleanup() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let clip_path = temp_dir.path().join("media.mp4");
    create_solid_video_fixture(&clip_path, 320, 180, 30, 2.0, "orange", Some(440)).await;
    let prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(clip_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // Concurrent thumbnail & waveform requests for the same asset must serialize cleanly
    let (t1, t2, t3) = tokio::join!(
        commands::get_clip_thumbnails_logic(
            ctrl.clone(),
            server.clone(),
            prep.asset_id.clone(),
            Some(4)
        ),
        commands::get_clip_thumbnails_logic(
            ctrl.clone(),
            server.clone(),
            prep.asset_id.clone(),
            Some(4)
        ),
        commands::get_clip_thumbnails_logic(
            ctrl.clone(),
            server.clone(),
            prep.asset_id.clone(),
            Some(4)
        ),
    );
    let strip = t1.unwrap();
    assert_eq!(strip.count, 4);
    assert_eq!(strip.stream_url, t2.unwrap().stream_url);
    assert_eq!(strip.stream_url, t3.unwrap().stream_url);

    let (w1, w2) = tokio::join!(
        commands::get_audio_waveform_logic(ctrl.clone(), prep.asset_id.clone(), Some(32)),
        commands::get_audio_waveform_logic(ctrl.clone(), prep.asset_id.clone(), Some(32)),
    );
    let wave = w1.unwrap();
    assert_eq!(wave.peaks.len(), 32);
    assert_eq!(wave.peaks, w2.unwrap().peaks);
    assert!(
        wave.peaks.iter().any(|&p| p > 0.1),
        "audio clip waveform should contain non-zero peaks"
    );

    // Verify VideoServer serves thumbnail with 200 + image/jpeg and rejects bad token with 403
    let url_stripped = strip.stream_url.strip_prefix("http://").unwrap();
    let (host_port, req_path) = url_stripped.split_once('/').unwrap();
    let req_path = format!("/{req_path}");

    let mut ok_stream = TcpStream::connect(host_port).unwrap();
    write!(
        ok_stream,
        "GET {req_path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut ok_buf = Vec::new();
    ok_stream.read_to_end(&mut ok_buf).unwrap();
    let ok_head = String::from_utf8_lossy(&ok_buf[..ok_buf.len().min(512)]);
    assert!(ok_head.starts_with("HTTP/1.1 200 OK"), "head={ok_head}");
    assert!(
        ok_head
            .to_ascii_lowercase()
            .contains("content-type: image/jpeg"),
        "expected image/jpeg MIME, got {ok_head}"
    );

    let mut bad_stream = TcpStream::connect(host_port).unwrap();
    write!(
        bad_stream,
        "GET /badtoken/asset/a1 HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut bad_buf = String::new();
    bad_stream.read_to_string(&mut bad_buf).unwrap();
    assert!(bad_buf.starts_with("HTTP/1.1 403"), "bad_buf={bad_buf}");

    // Backdate editor_cache files to 10 days ago: active thumbnail must survive cleanup while open,
    // and be removed after `release_editor_assets_logic`!
    let clips_dir = ctrl.lock().await.clips_dir.clone();
    let cache_dir = clips_dir.join(EDITOR_CACHE_SUBDIR);
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 24 * 3600);
    let mut thumb_cache_file = None;
    for entry in std::fs::read_dir(&cache_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("jpg") {
            thumb_cache_file = Some(path.clone());
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
    }
    let thumb_file = thumb_cache_file.expect("thumbnail jpg must exist in editor_cache");

    cleanup::cleanup_old_files_for_controller(&clips_dir, 7, &ctrl).await;
    assert!(
        thumb_file.exists(),
        "active registered thumbnail cache file must be protected during editor session"
    );

    commands::release_editor_assets_logic(ctrl.clone(), server)
        .await
        .unwrap();
    cleanup::cleanup_old_files_for_controller(&clips_dir, 7, &ctrl).await;
    assert!(
        !thumb_file.exists(),
        "expired thumbnail cache file must be pruned after release_editor_assets"
    );
}

#[tokio::test]
async fn test_nle_ge7_v1_draft_migration_multiproject_crud_and_missing_assets() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let src_video = temp_dir.path().join("game.mp4");
    let clip_path = temp_dir.path().join("clip1.mp4");
    let audio_path = temp_dir.path().join("song.wav");
    let logo_path = temp_dir.path().join("logo.png");
    std::fs::write(&src_video, b"source").unwrap();
    create_solid_video_fixture(&clip_path, 320, 180, 30, 2.0, "purple", None).await;
    create_audio_tone_fixture(&audio_path, 440, 2.0).await;
    create_solid_png_fixture(&logo_path, 64, 64, "yellow").await;

    // 1. Save a legacy v1 draft and verify lossless v1 -> v2 auto-migration on `load_editor_project_logic`
    commands::save_editor_draft_logic(
        ctrl.clone(),
        EditorDraft {
            source_video_path: src_video.to_string_lossy().to_string(),
            items: vec![EditorDraftItem {
                clip_id: None,
                source_path: clip_path.to_string_lossy().to_string(),
                trim_start: 0.2,
                trim_end: 1.5,
            }],
            preset_id: ExportPresetId::Vertical9x16,
            framing_mode: FramingMode::BlurFill,
            transition_secs: 0.5,
            updated_at: None,
        },
    )
    .await
    .unwrap();

    let migrated = commands::load_editor_project_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(src_video.to_string_lossy().to_string()),
    )
    .await
    .unwrap()
    .expect("legacy v1 draft must migrate into v2 project");
    assert_eq!(migrated.schema_version, EDITOR_PROJECT_SCHEMA_VERSION);
    assert_eq!(migrated.preset_id, ExportPresetId::Vertical9x16);
    assert_eq!(migrated.framing_mode, FramingMode::BlurFill);
    assert_eq!(migrated.clips.len(), 1);
    assert!((migrated.clips[0].trim_start - 0.2).abs() < 1e-6);
    assert!((migrated.clips[0].trim_end - 1.5).abs() < 1e-6);
    assert!(!migrated.clips[0].clip.missing);

    // 2. Multi-project CRUD with video, audio, and image overlay
    let proj2 = EditorProject {
        id: "proj_custom_2".to_string(),
        name: "Finals Cut".to_string(),
        source_video_path: Some(src_video.to_string_lossy().to_string()),
        schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
        clips: vec![EditorProjectClipItem {
            id: "c1".to_string(),
            clip_id: None,
            source_path: clip_path.to_string_lossy().to_string(),
            trim_start: 0.0,
            trim_end: 2.0,
            speed: 1.5,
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
        transitions: vec![],
        audio_clips: vec![EditorProjectAudioItem {
            id: "a1".to_string(),
            source_path: audio_path.to_string_lossy().to_string(),
            track_index: 0,
            timeline_offset: 0.0,
            trim_start: 0.0,
            trim_end: 1.5,
            volume: 0.8,
            muted: false,
            fade_in: 0.0,
            fade_out: 0.0,
            duck_under_video: true,
        }],
        overlays: vec![OverlayItem {
            id: "ov1".to_string(),
            kind: OverlayKind::Image,
            start_time: 0.0,
            end_time: 1.0,
            x: 0.1,
            y: 0.1,
            width: 0.2,
            height: 0.2,
            opacity: 1.0,
            text: String::new(),
            subtitle: String::new(),
            font_family: String::new(),
            font_size: 24.0,
            color: "#ffffff".to_string(),
            background_color: "transparent".to_string(),
            accent_color: "#ff6b1a".to_string(),
            text_align: "center".to_string(),
            home_team: String::new(),
            away_team: String::new(),
            home_score: String::new(),
            away_score: String::new(),
            period_label: String::new(),
            image_path: Some(logo_path.to_string_lossy().to_string()),
        }],
        preset_id: ExportPresetId::YouTube1080p,
        framing_mode: FramingMode::Letterbox,
        custom_export: None,
        created_at: None,
        updated_at: None,
    };

    let summary = commands::save_editor_project_logic(ctrl.clone(), proj2)
        .await
        .unwrap();
    assert_eq!(summary.id, "proj_custom_2");
    assert_eq!(summary.clip_count, 1);

    let list = commands::list_editor_projects_logic(ctrl.clone(), None)
        .await
        .unwrap();
    assert!(list.len() >= 2);

    // 3. Delete video, audio, and logo from disk -> each independently marked missing: true
    std::fs::remove_file(&clip_path).unwrap();
    std::fs::remove_file(&audio_path).unwrap();
    std::fs::remove_file(&logo_path).unwrap();

    let reloaded = commands::load_editor_project_logic(
        ctrl.clone(),
        server,
        Some("proj_custom_2".to_string()),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(reloaded.clips[0].clip.missing);
    assert!(reloaded.audio_clips[0].audio.missing);
    assert!(reloaded.overlays[0]
        .image_asset
        .as_ref()
        .is_some_and(|img| img.missing));

    // Export must reject missing assets
    let (tx, _rx) = export_channel();
    let export_err = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                reloaded.clips[0].clip.asset_id.clone(),
                0.0,
                1.0,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: temp_dir
                .path()
                .join("blocked.mp4")
                .to_string_lossy()
                .to_string(),
        },
        tx,
    )
    .await;
    assert!(export_err.is_err());

    commands::delete_editor_project_logic(ctrl.clone(), "proj_custom_2".to_string())
        .await
        .unwrap();
    let after_del = commands::list_editor_projects_logic(ctrl, None)
        .await
        .unwrap();
    assert!(!after_del.iter().any(|p| p.id == "proj_custom_2"));
}

#[tokio::test]
async fn test_nle_ge9_custom_mp4_webm_export_and_validation() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let clip_path = temp_dir.path().join("src.mp4");
    create_solid_video_fixture(&clip_path, 320, 180, 30, 1.5, "teal", Some(440)).await;
    let prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(clip_path.to_string_lossy().to_string()),
    )
    .await
    .unwrap();

    // 1. Custom MP4 (H.264 + AAC, 640x360, 24fps, CRF 26)
    let mp4_out = temp_dir.path().join("custom.mp4");
    let (tx1, _rx1) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                prep.asset_id.clone(),
                0.0,
                prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                container: ExportContainer::Mp4,
                video_codec: ExportVideoCodec::H264,
                width: Some(640),
                height: Some(360),
                fps: Some(24.0),
                crf: Some(26),
                video_bitrate_kbps: None,
                loudnorm: false,
            }),
            output_path: mp4_out.to_string_lossy().to_string(),
        },
        tx1,
    )
    .await
    .unwrap();
    let mp4_probe = Exporter::probe_media(&mp4_out).await.unwrap();
    assert_eq!((mp4_probe.width, mp4_probe.height), (640, 360));
    assert_eq!(mp4_probe.video_codec.as_deref(), Some("h264"));
    assert_eq!(mp4_probe.audio_codec.as_deref(), Some("aac"));

    // 2. Custom WebM (VP9 + Opus, 480x272, 24fps, CRF 34)
    let webm_out = temp_dir.path().join("custom.webm");
    let (tx2, _rx2) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                prep.asset_id.clone(),
                0.0,
                prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                container: ExportContainer::Webm,
                video_codec: ExportVideoCodec::Vp9,
                width: Some(480),
                height: Some(272),
                fps: Some(24.0),
                crf: Some(34),
                video_bitrate_kbps: None,
                loudnorm: false,
            }),
            output_path: webm_out.to_string_lossy().to_string(),
        },
        tx2,
    )
    .await
    .unwrap();
    let webm_probe = Exporter::probe_media(&webm_out).await.unwrap();
    assert_eq!((webm_probe.width, webm_probe.height), (480, 272));
    assert_eq!(webm_probe.video_codec.as_deref(), Some("vp9"));
    assert_eq!(webm_probe.audio_codec.as_deref(), Some("opus"));

    // 3. Invalid custom export configs rejected up front
    let invalid_cases = [
        CustomExportSettings {
            width: Some(641),
            height: Some(360),
            ..CustomExportSettings::default()
        },
        CustomExportSettings {
            fps: Some(0.0),
            ..CustomExportSettings::default()
        },
        CustomExportSettings {
            crf: Some(60),
            ..CustomExportSettings::default()
        },
        CustomExportSettings {
            container: ExportContainer::Webm,
            video_codec: ExportVideoCodec::H264,
            ..CustomExportSettings::default()
        },
    ];
    for (idx, bad) in invalid_cases.into_iter().enumerate() {
        let (tx_bad, _rx_bad) = export_channel();
        let res = commands::export_nle_video_logic(
            ctrl.clone(),
            NleExportRequest {
                clips: vec![default_nle_clip_spec(
                    prep.asset_id.clone(),
                    0.0,
                    prep.duration,
                )],
                transitions: vec![],
                audio_clips: vec![],
                overlays: vec![],
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                custom_export: Some(bad),
                output_path: temp_dir
                    .path()
                    .join(format!("invalid_{idx}.mp4"))
                    .to_string_lossy()
                    .to_string(),
            },
            tx_bad,
        )
        .await;
        assert!(
            res.is_err(),
            "invalid custom export case #{idx} must be rejected"
        );
    }
}

#[tokio::test]
async fn test_nle_ge1_fractional_frame_transitions_keep_video_audio_and_layout_in_sync() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    create_solid_video_fixture(&source, 160, 90, 30, 1.0, "blue", Some(440)).await;
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let output = temp_dir.path().join("fractional_transitions.mp4");
    let (tx, _rx) = export_channel();
    let result = commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: (0..8)
                .map(|_| default_nle_clip_spec(prepared.asset_id.clone(), 0.0, 0.5))
                .collect(),
            transitions: vec![
                BoundaryTransition {
                    kind: TransitionKind::Fade,
                    duration: 0.15
                };
                7
            ],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(160),
                height: Some(90),
                fps: Some(30.0),
                ..CustomExportSettings::default()
            }),
            output_path: output.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&output)
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    let root: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let duration = |kind: &str| {
        root["streams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["codec_type"] == kind)
            .unwrap()["duration"]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    let video = duration("video");
    let audio = duration("audio");
    assert!(
        (video - result.duration).abs() < 0.01 && (video - audio).abs() < 0.025,
        "fractional transitions drift: video={video}, audio={audio}, reported={}",
        result.duration
    );
}

#[tokio::test]
async fn test_nle_ge6_thumbnail_samples_the_whole_long_source() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("long_source.mp4");
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=32x32:r=1:d=200",
            "-vf",
            "drawbox=color=blue:t=fill:enable='gte(t,75)'",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&source)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let strip =
        commands::get_clip_thumbnails_logic(ctrl.clone(), server, prepared.asset_id, Some(1))
            .await
            .unwrap();
    let cache_path = ctrl
        .lock()
        .await
        .registered_thumbnail_assets
        .values()
        .find(|t| t.stream_url == strip.stream_url)
        .unwrap()
        .cache_path
        .clone();
    let (r, g, b) = sample_rgb_at(&cache_path, 0.0).await;
    assert!(
        b > 200 && r < 30,
        "thumbnail must sample at 100s (blue), not 50s (red): RGB={r},{g},{b}"
    );
}

#[tokio::test]
async fn test_nle_ge6_waveform_preserves_delayed_audio_and_video_duration() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("source.mp4");
    let delayed = temp_dir.path().join("delayed.mp4");
    create_solid_video_fixture(&source, 160, 90, 30, 1.5, "blue", Some(440)).await;
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&source)
        .args(["-itsoffset", "0.6", "-i"])
        .arg(&source)
        .args(["-map", "0:v", "-map", "1:a", "-c", "copy", "-t", "1.5"])
        .arg(&delayed)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(delayed.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let wave = commands::get_audio_waveform_logic(ctrl, prepared.asset_id, Some(32))
        .await
        .unwrap();
    assert!(
        wave.peaks[..8].iter().all(|&p| p < 0.001),
        "delayed audio must leave the first 0.375s of the waveform silent: {:?}",
        wave.peaks
    );
    assert!(
        wave.peaks[16..24].iter().any(|&p| p > 0.05),
        "delayed tone missing from waveform: {:?}",
        wave.peaks
    );
}

#[tokio::test]
async fn test_nle_ge3_prepared_anamorphic_dimensions_match_export() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("anamorphic.mp4");
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=720x480:r=30:d=0.5",
            "-vf",
            "setsar=32/27",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&source)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    assert_eq!(prepared.sample_aspect_ratio, Some((32, 27)));
    let strip = commands::get_clip_thumbnails_logic(
        ctrl.clone(),
        server,
        prepared.asset_id.clone(),
        Some(1),
    )
    .await
    .unwrap();
    assert_eq!((strip.tile_width, strip.tile_height), (160, 90));
    let output = temp_dir.path().join("anamorphic_export.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                prepared.asset_id,
                0.0,
                prepared.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: output.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let probe = Exporter::probe_media(&output).await.unwrap();
    assert_eq!((probe.width, probe.height), (854, 480));
    let (r, g, b) = sample_rgb_at(&output, 0.2).await;
    assert!(b > 200 && r < 30 && g < 30, "RGB={r},{g},{b}");
}

#[tokio::test]
async fn test_nle_ge3_letterbox_bars_bypass_color_adjustments() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let source = temp_dir.path().join("black.mp4");
    create_solid_video_fixture(&source, 64, 32, 30, 0.5, "black", None).await;
    let prepared = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(source.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let mut clip = default_nle_clip_spec(prepared.asset_id, 0.0, prepared.duration);
    clip.color.brightness = 0.25;
    let output = temp_dir.path().join("letterbox.mp4");
    let (tx, _rx) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![clip],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(64),
                height: Some(64),
                crf: Some(0),
                ..CustomExportSettings::default()
            }),
            output_path: output.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", "0.2", "-i"])
        .arg(&output)
        .args([
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success() && out.stdout.len() == 64 * 64 * 3);
    let bar = &out.stdout[..3];
    let center = &out.stdout[(32 * 64 + 32) * 3..(32 * 64 + 32) * 3 + 3];
    assert!(
        bar.iter().all(|&channel| channel <= 2),
        "letterbox bars must stay black: {bar:?}"
    );
    assert!(
        center.iter().all(|&channel| (60..=68).contains(&channel)),
        "content brightness must still apply: {center:?}"
    );
}

#[tokio::test]
async fn test_nle_midstream_resolution_change_and_short_audio_cut_fade_cut() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // 1. Build a mid-stream resolution-changing MP4 (360x640 -> 270x480, 44.1kHz AAC),
    // mimicking adaptive-bitrate social media (e.g. Facebook/DASH) recordings.
    let seg1 = temp_dir.path().join("seg1.ts");
    let seg2 = temp_dir.path().join("seg2.ts");
    let adaptive_ts = temp_dir.path().join("adaptive.ts");
    let adaptive_mp4 = temp_dir.path().join("adaptive.mp4");
    for (path, size) in [(&seg1, "360x640"), (&seg2, "270x480")] {
        let out = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=s={size}:r=30:d=1.5"),
                "-f",
                "lavfi",
                "-i",
                "sine=f=440:r=44100:d=1.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-ar",
                "44100",
            ])
            .arg(path)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
    }
    let mut combined = std::fs::read(&seg1).unwrap();
    combined.extend_from_slice(&std::fs::read(&seg2).unwrap());
    std::fs::write(&adaptive_ts, combined).unwrap();
    let remux = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&adaptive_ts)
        .args(["-c", "copy"])
        .arg(&adaptive_mp4)
        .output()
        .await
        .unwrap();
    assert!(remux.status.success(), "{:?}", remux.stderr);

    let adaptive_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(adaptive_mp4.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let clip_dur = adaptive_prep.duration.min(2.6);

    // 4 clips with Cut | Fade 0.5s | Cut under YouTube1080p + BlurFill
    let clips = vec![
        default_nle_clip_spec(adaptive_prep.asset_id.clone(), 0.0, clip_dur),
        default_nle_clip_spec(adaptive_prep.asset_id.clone(), 0.0, clip_dur),
        default_nle_clip_spec(adaptive_prep.asset_id.clone(), 0.0, clip_dur),
        default_nle_clip_spec(adaptive_prep.asset_id.clone(), 0.0, clip_dur),
    ];
    let transitions = vec![
        BoundaryTransition {
            kind: TransitionKind::Cut,
            duration: 0.0,
        },
        BoundaryTransition {
            kind: TransitionKind::Fade,
            duration: 0.5,
        },
        BoundaryTransition {
            kind: TransitionKind::Cut,
            duration: 0.0,
        },
    ];
    let yt_out = temp_dir.path().join("yt_adaptive.mp4");
    let (tx, _rx) = export_channel();
    let result = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips,
            transitions,
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::BlurFill,
            custom_export: None,
            output_path: yt_out.to_string_lossy().into_owned(),
        },
        tx,
    )
    .await
    .unwrap();
    let out_probe = Exporter::probe_media(&yt_out).await.unwrap();
    assert_eq!((out_probe.width, out_probe.height), (1920, 1080));
    assert!(out_probe.has_audio);
    let expected_dur = clip_dur * 4.0 - 0.5;
    assert!(
        (out_probe.duration - expected_dur).abs() < 0.25,
        "expected ~{expected_dur:.2}s adaptive YouTube export, got {:.2}s (result={:.2}s)",
        out_probe.duration,
        result.duration
    );

    // 2. Short-audio stream (video 4s, audio 1.5s) trimmed into the audio-less tail (2.0..3.5s)
    // must pad with valid monotonic timestamps (no AV_NOPTS_VALUE / Non-monotonic DTS).
    let short_audio = temp_dir.path().join("short_audio.mp4");
    let sa_cmd = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=320x180:r=30:d=4.0",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=44100:d=1.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-ar",
            "44100",
        ])
        .arg(&short_audio)
        .output()
        .await
        .unwrap();
    assert!(sa_cmd.status.success(), "{:?}", sa_cmd.stderr);

    let sa_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server,
        None,
        Some(short_audio.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let c0 = default_nle_clip_spec(sa_prep.asset_id.clone(), 0.0, 1.5);
    let c1 = default_nle_clip_spec(sa_prep.asset_id, 2.0, 3.5);
    let sa_out = temp_dir.path().join("short_audio_out.mp4");
    let (tx2, _rx2) = export_channel();
    commands::export_nle_video_logic(
        ctrl,
        NleExportRequest {
            clips: vec![c0, c1],
            transitions: vec![BoundaryTransition {
                kind: TransitionKind::Fade,
                duration: 0.4,
            }],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: Some(CustomExportSettings {
                width: Some(320),
                height: Some(180),
                ..CustomExportSettings::default()
            }),
            output_path: sa_out.to_string_lossy().into_owned(),
        },
        tx2,
    )
    .await
    .unwrap();
    let sa_out_probe = Exporter::probe_media(&sa_out).await.unwrap();
    assert!(sa_out_probe.has_audio);
    assert!(
        (sa_out_probe.duration - 2.6).abs() < 0.25,
        "expected ~2.6s output with padded tail audio, got {:.2}s",
        sa_out_probe.duration
    );
}

#[tokio::test]
async fn test_export_audit_regressions_mismatched_overlays_audio_reinit_avi_exif_and_percent_cache()
{
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // 1. #3 (P0): Extension-mismatched image overlays (PNG-as-.jpg, PNG-as-.gif, JPEG-as-.png,
    // WebP-as-.jpg, GIF-as-.png) must export cleanly without hanging FFmpeg.
    let base_vid = temp_dir.path().join("base.mp4");
    make_fixture_video(
        &base_vid, 320, 180, 30, 1.0, "blue", true, "yuv420p", "libx264",
    )
    .await;
    let base_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(base_vid.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();

    let png_as_jpg = temp_dir.path().join("100%_logo.jpg");
    let png_as_gif = temp_dir.path().join("100%_logo.gif");
    let jpg_as_png = temp_dir.path().join("photo.png");
    let webp_as_jpg = temp_dir.path().join("sticker.jpg");
    let gif_as_png = temp_dir.path().join("anim.png");

    let mk_png = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=64x64:d=0.1",
            "-frames:v",
            "1",
            "-f",
            "image2",
            "-update",
            "1",
            "-vcodec",
            "png",
        ])
        .arg(&png_as_jpg)
        .output()
        .await
        .unwrap();
    assert!(mk_png.status.success(), "{:?}", mk_png.stderr);
    std::fs::copy(&png_as_jpg, &png_as_gif).unwrap();

    let mk_jpg = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green:s=64x64:d=0.1",
            "-frames:v",
            "1",
            "-f",
            "image2",
            "-update",
            "1",
            "-vcodec",
            "mjpeg",
        ])
        .arg(&jpg_as_png)
        .output()
        .await
        .unwrap();
    assert!(mk_jpg.status.success(), "{:?}", mk_jpg.stderr);

    // Minimal valid 1x1 lossless WebP saved with `.jpg` extension.
    let minimal_webp: [u8; 34] = [
        0x52, 0x49, 0x46, 0x46, 0x1a, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x4c, 0x0d, 0x00, 0x00, 0x00, 0x2f, 0x00, 0x00, 0x00, 0x10, 0x07, 0x10, 0x11, 0x11, 0x88,
        0x88, 0xfe, 0x07, 0x00,
    ];
    std::fs::write(&webp_as_jpg, minimal_webp).unwrap();

    let mk_gif = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:r=10:d=0.5",
            "-f",
            "gif",
        ])
        .arg(&gif_as_png)
        .output()
        .await
        .unwrap();
    assert!(mk_gif.status.success(), "{:?}", mk_gif.stderr);

    let mut overlays = Vec::new();
    for path in [
        &png_as_jpg,
        &png_as_gif,
        &jpg_as_png,
        &webp_as_jpg,
        &gif_as_png,
    ] {
        let img = commands::prepare_editor_image_logic(
            ctrl.clone(),
            server.clone(),
            path.to_string_lossy().into_owned(),
        )
        .await
        .unwrap();
        overlays.push(ExportOverlaySpec::ImageAsset {
            asset_id: img.asset_id,
            start_time: 0.0,
            end_time: 1.0,
            x: 0.1,
            y: 0.1,
            width: 0.2,
            height: 0.2,
            opacity: 1.0,
        });
    }

    let mismatch_out = temp_dir.path().join("mismatched_overlays.mp4");
    let (tx, _rx) = export_channel();
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        commands::export_nle_video_logic(
            ctrl.clone(),
            NleExportRequest {
                clips: vec![default_nle_clip_spec(base_prep.asset_id.clone(), 0.0, 1.0)],
                transitions: vec![],
                audio_clips: vec![],
                overlays,
                preset_id: ExportPresetId::DesktopOriginal,
                framing_mode: FramingMode::Letterbox,
                custom_export: None,
                output_path: mismatch_out.to_string_lossy().into_owned(),
            },
            tx,
        ),
    )
    .await
    .expect("mismatched-extension overlay export must not hang")
    .unwrap();
    let out_probe = Exporter::probe_media(&mismatch_out).await.unwrap();
    assert!((out_probe.duration - 1.0).abs() < 0.2);

    // 2. #4 (P1): Mid-stream audio parameter change (44.1kHz mono -> 48kHz stereo TS) must
    // export cleanly with `-reinit_filter:v 0` (not crash with rc=234).
    let ts_a = temp_dir.path().join("audio_change_a.ts");
    let ts_b = temp_dir.path().join("audio_change_b.ts");
    let ts_joined = temp_dir.path().join("audio_change_joined.ts");
    let mk_ts_a = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x180:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=44100:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac",
            "1",
        ])
        .arg(&ts_a)
        .output()
        .await
        .unwrap();
    assert!(mk_ts_a.status.success());
    let mk_ts_b = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x180:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=f=880:r=48000:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac",
            "2",
        ])
        .arg(&ts_b)
        .output()
        .await
        .unwrap();
    assert!(mk_ts_b.status.success());
    let mut joined_bytes = std::fs::read(&ts_a).unwrap();
    joined_bytes.extend_from_slice(&std::fs::read(&ts_b).unwrap());
    std::fs::write(&ts_joined, joined_bytes).unwrap();

    let ts_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(ts_joined.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let ts_out = temp_dir.path().join("audio_change_out.mp4");
    let (tx_ts, _rx_ts) = export_channel();
    commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                ts_prep.asset_id,
                0.0,
                ts_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: ts_out.to_string_lossy().into_owned(),
        },
        tx_ts,
    )
    .await
    .unwrap();
    assert!(Exporter::probe_media(&ts_out).await.unwrap().has_audio);

    // 3. #7 (P1): PTS-less B-frame H.264 + MP3 `.avi` must NOT use stream-copy fast-path.
    let avi_path = temp_dir.path().join("bframe.avi");
    let mk_avi = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x180:r=30:d=1.5",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=44100:d=1.5",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-bf",
            "2",
            "-c:a",
            "libmp3lame",
        ])
        .arg(&avi_path)
        .output()
        .await
        .unwrap();
    assert!(mk_avi.status.success(), "{:?}", mk_avi.stderr);
    let avi_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(avi_path.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();
    let avi_out = temp_dir.path().join("avi_reencoded.mp4");
    let (tx_avi, _rx_avi) = export_channel();
    let avi_res = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(
                avi_prep.asset_id,
                0.0,
                avi_prep.duration,
            )],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: avi_out.to_string_lossy().into_owned(),
        },
        tx_avi,
    )
    .await
    .unwrap();
    assert!(
        !avi_res.used_stream_copy,
        "PTS-less B-frame AVI must re-encode instead of stream-copying into MP4"
    );

    // 4. #11 (P1): EXIF-rotated portrait JPEG (Orientation = 6, coded 320x160) must probe 160x320.
    let raw_jpg = temp_dir.path().join("raw_exif.jpg");
    let rot_jpg = temp_dir.path().join("rot_exif.jpg");
    let mk_raw_jpg = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x160:d=0.1",
            "-frames:v",
            "1",
        ])
        .arg(&raw_jpg)
        .output()
        .await
        .unwrap();
    assert!(mk_raw_jpg.status.success());
    let raw_bytes = std::fs::read(&raw_jpg).unwrap();
    assert_eq!(&raw_bytes[..2], &[0xFF, 0xD8]);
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
    let app1_len = (2 + 6 + tiff.len()) as u16;
    let mut rot_bytes = Vec::with_capacity(raw_bytes.len() + 20 + tiff.len());
    rot_bytes.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
    rot_bytes.extend_from_slice(&app1_len.to_be_bytes());
    rot_bytes.extend_from_slice(b"Exif\0\0");
    rot_bytes.extend_from_slice(&tiff);
    rot_bytes.extend_from_slice(&raw_bytes[2..]);
    std::fs::write(&rot_jpg, rot_bytes).unwrap();

    let img_probe = Exporter::probe_image(&rot_jpg).await.unwrap();
    assert_eq!((img_probe.width, img_probe.height), (160, 320));

    // 5. #15 (P2): Mismatched container extension rejected before encoding.
    let bad_ext_out = temp_dir.path().join("wrong.webm");
    let (tx_ext, _rx_ext) = export_channel();
    let bad_ext_err = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![default_nle_clip_spec(base_prep.asset_id, 0.0, 1.0)],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: bad_ext_out.to_string_lossy().into_owned(),
        },
        tx_ext,
    )
    .await
    .unwrap_err();
    assert!(bad_ext_err.contains("does not match"), "{bad_ext_err}");

    // 6. #23 (P2): Thumbnail generation in a directory containing `%20` succeeds with `-update 1`.
    let pct_cache_dir = temp_dir.path().join("user%20dir");
    std::fs::create_dir_all(&pct_cache_dir).unwrap();
    let pct_thumb = pct_cache_dir.join("strip.jpg");
    buzzercut::editor::media_cache::generate_thumbnail_strip(
        &base_vid, 1.0, 320, 180, 4, &pct_thumb,
    )
    .await
    .unwrap();
    assert!(pct_thumb.is_file() && std::fs::metadata(&pct_thumb).unwrap().len() > 0);
}

// ---------------------------------------------------------------------------
// In-App Voiceover Recording Integration Tests
// ---------------------------------------------------------------------------

struct FakeVoiceoverBackend {
    sample_rate: u32,
    channels: usize,
    /// Total frames to synthesize before stopping emission (`None` = stream continuously until stopped).
    fixed_frames: Option<usize>,
    /// Optional barrier pair to pause inside `start_capture` for `Starting` cancellation races.
    start_entered: Option<Arc<std::sync::Barrier>>,
    start_release: Option<Arc<std::sync::Barrier>>,
    active_threads: Arc<std::sync::atomic::AtomicUsize>,
    produced_enough: Option<Arc<tokio::sync::Notify>>,
}

impl FakeVoiceoverBackend {
    fn fixed_duration(sample_rate: u32, channels: usize, duration_secs: f64) -> Self {
        Self {
            sample_rate,
            channels,
            fixed_frames: Some((sample_rate as f64 * duration_secs).round() as usize),
            start_entered: None,
            start_release: None,
            active_threads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            produced_enough: Some(Arc::new(tokio::sync::Notify::new())),
        }
    }

    fn continuous(sample_rate: u32, channels: usize) -> Self {
        Self {
            sample_rate,
            channels,
            fixed_frames: None,
            start_entered: None,
            start_release: None,
            active_threads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            produced_enough: Some(Arc::new(tokio::sync::Notify::new())),
        }
    }
}

impl buzzercut::voiceover::AudioCaptureBackend for FakeVoiceoverBackend {
    fn list_devices(
        &self,
    ) -> buzzercut::error::AppResult<Vec<buzzercut::voiceover::AudioInputDevice>> {
        Ok(vec![buzzercut::voiceover::AudioInputDevice {
            id: "mic:0:Studio USB".to_string(),
            name: "Studio USB".to_string(),
            is_default: true,
        }])
    }

    fn start_capture(
        &self,
        device_id: Option<&str>,
        sink_factory: buzzercut::voiceover::SinkFactory,
    ) -> buzzercut::error::AppResult<buzzercut::voiceover::ActiveCaptureStream> {
        if let Some(id) = device_id {
            if id != "mic:0:Studio USB" {
                return Err(buzzercut::error::AppError::Voiceover(format!(
                    "Selected microphone '{}' is no longer available",
                    id
                )));
            }
        }
        if let Some(ref entered) = self.start_entered {
            entered.wait();
        }
        if let Some(ref release) = self.start_release {
            release.wait();
        }

        let sink = sink_factory(self.sample_rate, self.channels)?;
        let sample_rate = self.sample_rate;
        let channels = self.channels;
        let fixed_frames = self.fixed_frames;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let active_threads = Arc::clone(&self.active_threads);
        let produced_enough = self.produced_enough.clone();

        active_threads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handle = std::thread::spawn(move || {
            let mut frames_sent = 0usize;
            let mut notified = false;
            let min_notify_frames = fixed_frames.unwrap_or((sample_rate as usize) / 4);
            let chunk_frames = 512usize;

            while !stop_thread.load(std::sync::atomic::Ordering::Acquire) {
                if let Some(limit) = fixed_frames {
                    if frames_sent >= limit {
                        break;
                    }
                }
                let count = match fixed_frames {
                    Some(limit) => (limit - frames_sent).min(chunk_frames),
                    None => chunk_frames,
                };
                let mut buf = Vec::with_capacity(count * channels);
                for i in 0..count {
                    let t = (frames_sent + i) as f32 / sample_rate as f32;
                    let val = (2.0 * std::f32::consts::PI * 520.0 * t).sin() * 0.45;
                    for _ in 0..channels {
                        buf.push(val);
                    }
                }
                sink.push_interleaved_f32(&buf);
                frames_sent += count;
                if !notified && frames_sent >= min_notify_frames {
                    notified = true;
                    if let Some(ref n) = produced_enough {
                        n.notify_one();
                    }
                }
                if fixed_frames.is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            if !notified {
                if let Some(ref n) = produced_enough {
                    n.notify_one();
                }
            }
            active_threads.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });

        Ok(buzzercut::voiceover::ActiveCaptureStream::new(
            "Studio USB".to_string(),
            sample_rate,
            move || {
                stop.store(true, std::sync::atomic::Ordering::Release);
                let _ = handle.join();
            },
        ))
    }
}

fn dir_entries(dir: &Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    }
}

#[tokio::test]
async fn test_voiceover_record_prepare_waveform_persist_and_export() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    // 1. Record a 0.5s stereo voiceover take via fake backend -> mono 16-bit PCM WAV.
    let backend = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 2, 0.5));
    let produced = backend.produced_enough.clone().unwrap();
    let (ev_tx, _ev_rx) = mpsc::channel(32);

    let start_info = commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend.clone(),
        Some("mic:0:Studio USB".to_string()),
        ev_tx,
    )
    .await
    .unwrap();
    assert_eq!(start_info.device_name, "Studio USB");
    assert!(start_info.file_name.ends_with(".wav"));

    produced.notified().await;
    // Allow writer thread a brief tick to finish flushing queued chunks.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let prepared = commands::stop_voiceover_recording_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();
    assert!(!prepared.missing);
    assert!(prepared.duration >= 0.45 && prepared.duration <= 0.55);
    assert_eq!(prepared.sample_rate, Some(48_000));
    assert_eq!(prepared.channels, Some(1));

    let voiceovers_dir = ctrl.lock().await.voiceovers_dir.clone();
    let saved_path = std::path::PathBuf::from(&prepared.source_path);
    assert!(saved_path.is_file());
    assert!(saved_path.starts_with(std::fs::canonicalize(&voiceovers_dir).unwrap()));

    // 2. Verify HTTP streaming via VideoServer returns 200 audio/wav with RIFF/WAVE bytes.
    let url = prepared.stream_url.strip_prefix("http://").unwrap();
    let (host_port, req_path) = url.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host_port).unwrap();
    write!(
        stream,
        "GET /{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        req_path, host_port
    )
    .unwrap();
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).unwrap();
    let hdr_end = raw_resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header");
    let headers = String::from_utf8_lossy(&raw_resp[..hdr_end]);
    assert!(headers.starts_with("HTTP/1.1 200 OK"), "{headers}");
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: audio/wav"),
        "{headers}"
    );
    let body = &raw_resp[hdr_end + 4..];
    assert_eq!(&body[0..4], b"RIFF");
    assert_eq!(&body[8..12], b"WAVE");

    // 3. Extract waveform peaks via get_audio_waveform_logic.
    let wave =
        commands::get_audio_waveform_logic(ctrl.clone(), prepared.asset_id.clone(), Some(32))
            .await
            .unwrap();
    assert_eq!(wave.peaks.len(), 32);
    assert!(wave.peaks.iter().any(|&p| p > 0.1));

    // 4. Persist inside a v2 EditorProject on track A2 and reload cleanly.
    let vid_path = temp_dir.path().join("game_clip.mp4");
    let mk_vid = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=navy:s=320x180:r=30:d=1.2",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo",
            "-t",
            "1.2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ])
        .arg(&vid_path)
        .output()
        .await
        .unwrap();
    assert!(mk_vid.status.success());

    let clip_prep = commands::prepare_editor_clip_logic(
        ctrl.clone(),
        server.clone(),
        None,
        Some(vid_path.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();

    let project = EditorProject {
        id: "proj_vo_test".to_string(),
        name: "Voiceover Reel".to_string(),
        source_video_path: None,
        schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
        clips: vec![EditorProjectClipItem {
            id: "c1".to_string(),
            clip_id: None,
            source_path: clip_prep.source_path.clone(),
            trim_start: 0.0,
            trim_end: clip_prep.duration,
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
        transitions: vec![],
        audio_clips: vec![EditorProjectAudioItem {
            id: "vo1".to_string(),
            source_path: prepared.source_path.clone(),
            track_index: 1,
            timeline_offset: 0.2,
            trim_start: 0.0,
            trim_end: prepared.duration,
            volume: 1.0,
            muted: false,
            fade_in: 0.0,
            fade_out: 0.0,
            duck_under_video: false,
        }],
        overlays: vec![],
        preset_id: ExportPresetId::DesktopOriginal,
        framing_mode: FramingMode::Letterbox,
        custom_export: None,
        created_at: None,
        updated_at: None,
    };
    commands::save_editor_project_logic(ctrl.clone(), project)
        .await
        .unwrap();

    let loaded = commands::load_editor_project_logic(
        ctrl.clone(),
        server.clone(),
        Some("proj_vo_test".to_string()),
        None,
    )
    .await
    .unwrap()
    .expect("saved project must reload");
    assert_eq!(loaded.audio_clips.len(), 1);
    assert!(!loaded.audio_clips[0].audio.missing);
    assert_eq!(loaded.audio_clips[0].track_index, 1);

    // 5. Export the timeline with the recorded voiceover mixed in via FFmpeg.
    let export_out = temp_dir.path().join("voiceover_export.mp4");
    let (exp_tx, _exp_rx) = mpsc::channel::<ExportStatus>(64);
    let exp_res = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![NleClipSpec {
                asset_id: loaded.clips[0].clip.asset_id.clone(),
                trim_start: 0.0,
                trim_end: loaded.clips[0].clip.duration,
                speed: 1.0,
                volume: 0.5,
                muted: false,
                audio_fade_in: 0.0,
                audio_fade_out: 0.0,
                rotation: 0,
                flip_h: false,
                flip_v: false,
                crop: None,
                color: ColorAdjustments::default(),
            }],
            transitions: vec![],
            audio_clips: vec![AudioTrackClipSpec {
                asset_id: loaded.audio_clips[0].audio.asset_id.clone(),
                track_index: 1,
                timeline_offset: 0.2,
                trim_start: 0.0,
                trim_end: loaded.audio_clips[0].audio.duration,
                volume: 1.0,
                muted: false,
                fade_in: 0.0,
                fade_out: 0.0,
                duck_under_video: false,
            }],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: export_out.to_string_lossy().into_owned(),
        },
        exp_tx,
    )
    .await
    .unwrap();
    assert!(!exp_res.used_stream_copy);
    let exp_probe = Exporter::probe_media(&export_out).await.unwrap();
    assert!(exp_probe.has_audio);
    assert!(exp_probe.duration >= 1.0);
    assert!(sample_audio_rms(&export_out, 0.02, 0.1).await < 0.01);
    assert!(sample_audio_rms(&export_out, 0.3, 0.2).await > 0.1);
    assert!(sample_audio_rms(&export_out, 0.9, 0.1).await < 0.01);
}

#[tokio::test]
async fn test_voiceover_capture_readiness_survives_late_waiter() {
    let (ctrl, _temp_dir) = create_test_controller();
    let backend = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.25));
    let produced = backend.produced_enough.clone().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(ctrl.clone(), backend.clone(), None, tx)
        .await
        .unwrap();
    // Force the fast finite backend to finish before attaching the test's waiter.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while backend
            .active_threads
            .load(std::sync::atomic::Ordering::SeqCst)
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let readiness =
        tokio::time::timeout(std::time::Duration::from_millis(100), produced.notified()).await;
    commands::cancel_voiceover_recording_logic(ctrl.clone())
        .await
        .unwrap();
    assert!(
        readiness.is_ok(),
        "Capture readiness must not be lost before a waiter attaches"
    );
}

#[tokio::test]
async fn test_voiceover_cancel_and_release_lifecycle_across_all_phases() {
    let (ctrl, _temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let voiceovers_dir = ctrl.lock().await.voiceovers_dir.clone();

    // (a) Cancel an active `Recording` session.
    let backend_a = Arc::new(FakeVoiceoverBackend::continuous(48_000, 1));
    let (tx_a, _rx_a) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend_a.clone(),
        None,
        tx_a,
    )
    .await
    .unwrap();
    assert!(ctrl.lock().await.is_recording_voiceover());
    let cancelled = commands::cancel_voiceover_recording_logic(ctrl.clone())
        .await
        .unwrap();
    assert!(cancelled);
    assert_eq!(
        backend_a
            .active_threads
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(dir_entries(&voiceovers_dir).is_empty());

    // (b1) Cancel during off-lock `Starting` (barrier-synchronized).
    let entered_b1 = Arc::new(std::sync::Barrier::new(2));
    let release_b1 = Arc::new(std::sync::Barrier::new(2));
    let backend_b1 = Arc::new(FakeVoiceoverBackend {
        start_entered: Some(Arc::clone(&entered_b1)),
        start_release: Some(Arc::clone(&release_b1)),
        ..FakeVoiceoverBackend::continuous(48_000, 1)
    });
    let (tx_b1, _rx_b1) = mpsc::channel(16);
    let ctrl_b1 = ctrl.clone();
    let backend_b1_clone = backend_b1.clone();
    let start_task = tokio::spawn(async move {
        commands::start_voiceover_recording_with_backend_logic(
            ctrl_b1,
            backend_b1_clone,
            None,
            tx_b1,
        )
        .await
    });
    tokio::task::spawn_blocking(move || entered_b1.wait())
        .await
        .unwrap();
    assert!(ctrl.lock().await.is_recording_voiceover());

    let ctrl_cancel = ctrl.clone();
    let cancel_task =
        tokio::spawn(async move { commands::cancel_voiceover_recording_logic(ctrl_cancel).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !ctrl.lock().await.is_voiceover_cancelling() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancel should signal active voiceover before releasing barrier");
    tokio::task::spawn_blocking(move || release_b1.wait())
        .await
        .unwrap();

    assert!(start_task.await.unwrap().is_err());
    assert!(cancel_task.await.unwrap().unwrap());
    assert_eq!(
        backend_b1
            .active_threads
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(ctrl.lock().await.registered_audio_assets.is_empty());
    assert!(dir_entries(&voiceovers_dir).is_empty());

    // (b2) `release_editor_assets_logic` during off-lock `Starting` (barrier-synchronized).
    let entered_b2 = Arc::new(std::sync::Barrier::new(2));
    let release_b2 = Arc::new(std::sync::Barrier::new(2));
    let backend_b2 = Arc::new(FakeVoiceoverBackend {
        start_entered: Some(Arc::clone(&entered_b2)),
        start_release: Some(Arc::clone(&release_b2)),
        ..FakeVoiceoverBackend::continuous(48_000, 1)
    });
    let (tx_b2, _rx_b2) = mpsc::channel(16);
    let ctrl_b2 = ctrl.clone();
    let backend_b2_clone = backend_b2.clone();
    let start_task2 = tokio::spawn(async move {
        commands::start_voiceover_recording_with_backend_logic(
            ctrl_b2,
            backend_b2_clone,
            None,
            tx_b2,
        )
        .await
    });
    tokio::task::spawn_blocking(move || entered_b2.wait())
        .await
        .unwrap();

    let gen_before_b2 = ctrl.lock().await.editor_generation();
    let ctrl_rel = ctrl.clone();
    let srv_rel = server.clone();
    let rel_task =
        tokio::spawn(async move { commands::release_editor_assets_logic(ctrl_rel, srv_rel).await });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while ctrl.lock().await.editor_generation() == gen_before_b2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("release_editor_assets should bump generation before releasing barrier");
    tokio::task::spawn_blocking(move || release_b2.wait())
        .await
        .unwrap();

    assert!(start_task2.await.unwrap().is_err());
    rel_task.await.unwrap().unwrap();
    assert_eq!(
        backend_b2
            .active_threads
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(ctrl.lock().await.registered_audio_assets.is_empty());
    assert!(dir_entries(&voiceovers_dir).is_empty());

    // (c) `release_editor_assets_logic` while Stop is in `Stopping` (barrier-synchronized).
    let backend_c = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.25));
    let produced_c = backend_c.produced_enough.clone().unwrap();
    let (tx_c, _rx_c) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend_c.clone(),
        None,
        tx_c,
    )
    .await
    .unwrap();
    produced_c.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    let stop_entered_c = Arc::new(tokio::sync::Barrier::new(2));
    let stop_release_c = Arc::new(tokio::sync::Barrier::new(2));
    let ctrl_stop_c = ctrl.clone();
    let srv_stop_c = server.clone();
    let se_c = Arc::clone(&stop_entered_c);
    let sr_c = Arc::clone(&stop_release_c);
    let stop_task_c = tokio::spawn(async move {
        commands::stop_voiceover_recording_with_hook_logic(
            ctrl_stop_c,
            srv_stop_c,
            move || async move {
                se_c.wait().await;
                sr_c.wait().await;
            },
        )
        .await
    });

    stop_entered_c.wait().await;
    let gen_before_c = ctrl.lock().await.editor_generation();
    let ctrl_rel_c = ctrl.clone();
    let srv_rel_c = server.clone();
    let rel_task_c =
        tokio::spawn(
            async move { commands::release_editor_assets_logic(ctrl_rel_c, srv_rel_c).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while ctrl.lock().await.editor_generation() == gen_before_c {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("release_editor_assets should bump generation before releasing barrier");
    stop_release_c.wait().await;

    let stop_err_c = stop_task_c.await.unwrap().unwrap_err();
    assert!(stop_err_c.contains("Editor closed"), "{stop_err_c}");
    rel_task_c.await.unwrap().unwrap();
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(ctrl.lock().await.registered_audio_assets.is_empty());
    assert!(dir_entries(&voiceovers_dir).is_empty());

    // (d) `cancel_voiceover_recording_logic` right before Phase 3 registration (same editor_generation).
    let gen_before_d = ctrl.lock().await.editor_generation();
    let backend_d = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.25));
    let produced_d = backend_d.produced_enough.clone().unwrap();
    let (tx_d, _rx_d) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend_d.clone(),
        None,
        tx_d,
    )
    .await
    .unwrap();
    produced_d.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    let stop_entered_d = Arc::new(tokio::sync::Barrier::new(2));
    let stop_release_d = Arc::new(tokio::sync::Barrier::new(2));
    let ctrl_stop_d = ctrl.clone();
    let srv_stop_d = server.clone();
    let se_d = Arc::clone(&stop_entered_d);
    let sr_d = Arc::clone(&stop_release_d);
    let stop_task_d = tokio::spawn(async move {
        commands::stop_voiceover_recording_with_hook_logic(
            ctrl_stop_d,
            srv_stop_d,
            move || async move {
                se_d.wait().await;
                sr_d.wait().await;
            },
        )
        .await
    });

    stop_entered_d.wait().await;
    let ctrl_cancel_d = ctrl.clone();
    let cancel_task_d =
        tokio::spawn(
            async move { commands::cancel_voiceover_recording_logic(ctrl_cancel_d).await },
        );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !ctrl.lock().await.is_voiceover_cancelling() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancel should signal stopping voiceover before releasing barrier");
    stop_release_d.wait().await;

    let stop_err_d = stop_task_d.await.unwrap().unwrap_err();
    assert!(stop_err_d.contains("cancelled"), "{stop_err_d}");
    assert!(cancel_task_d.await.unwrap().unwrap());
    // editor_generation did NOT change, yet neither Controller nor VideoServer registered anything.
    assert_eq!(ctrl.lock().await.editor_generation(), gen_before_d);
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(ctrl.lock().await.registered_audio_assets.is_empty());
    assert!(dir_entries(&voiceovers_dir).is_empty());

    // Follow-up recording must succeed cleanly and be the first/only registered asset.
    let backend_ok = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.25));
    let produced_ok = backend_ok.produced_enough.clone().unwrap();
    let (tx_ok, _rx_ok) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(ctrl.clone(), backend_ok, None, tx_ok)
        .await
        .unwrap();
    produced_ok.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let prepared_ok = commands::stop_voiceover_recording_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();
    assert_eq!(prepared_ok.asset_id, "a1");
    assert_eq!(ctrl.lock().await.registered_audio_assets.len(), 1);
    assert!(std::path::Path::new(&prepared_ok.source_path).is_file());
}

#[tokio::test]
async fn test_cleanup_preserves_old_voiceovers_while_pruning_converted_cache() {
    let (ctrl, _temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let backend = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.2));
    let produced = backend.produced_enough.clone().unwrap();
    let (tx, _rx) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(ctrl.clone(), backend, None, tx)
        .await
        .unwrap();
    produced.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let prepared = commands::stop_voiceover_recording_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();

    // Release editor assets so nothing is protected in memory, then backdate both files 30 days.
    commands::release_editor_assets_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();

    let clips_dir = ctrl.lock().await.clips_dir.clone();
    let stale_converted = clips_dir.join("stale_game.converted.mp4");
    std::fs::write(&stale_converted, b"stale converted").unwrap();

    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 60 * 60);
    for p in [Path::new(&prepared.source_path), stale_converted.as_path()] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
    }

    cleanup::cleanup_old_files_for_controller(&clips_dir, 7, &ctrl).await;

    assert!(
        Path::new(&prepared.source_path).is_file(),
        "recorded voiceover WAV must never be pruned by 7-day cache cleanup"
    );
    assert!(
        !stale_converted.exists(),
        "expired .converted.mp4 cache file must still be pruned"
    );
}

#[tokio::test]
async fn test_voiceover_error_paths() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let voiceovers_dir = ctrl.lock().await.voiceovers_dir.clone();

    // 1. Stopping when idle fails cleanly; cancelling when idle returns Ok(false).
    let idle_stop = commands::stop_voiceover_recording_logic(ctrl.clone(), server.clone())
        .await
        .unwrap_err();
    assert!(idle_stop.contains("No voiceover recording"), "{idle_stop}");
    assert!(!commands::cancel_voiceover_recording_logic(ctrl.clone())
        .await
        .unwrap());

    // 2. Unknown device ID fails cleanly and leaves recorder idle.
    let backend = Arc::new(FakeVoiceoverBackend::continuous(48_000, 1));
    let (tx1, _rx1) = mpsc::channel(16);
    let bad_dev = commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend.clone(),
        Some("mic:99:Ghost".to_string()),
        tx1,
    )
    .await
    .unwrap_err();
    assert!(bad_dev.contains("no longer available"), "{bad_dev}");
    assert!(!ctrl.lock().await.is_recording_voiceover());

    // 3. Starting while already recording fails; exporting while recording fails.
    let (tx2, _rx2) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend.clone(),
        None,
        tx2,
    )
    .await
    .unwrap();
    let (tx3, _rx3) = mpsc::channel(16);
    let dup_err = commands::start_voiceover_recording_with_backend_logic(
        ctrl.clone(),
        backend.clone(),
        None,
        tx3,
    )
    .await
    .unwrap_err();
    assert!(dup_err.contains("already in progress"), "{dup_err}");

    let (exp_tx, _exp_rx) = mpsc::channel::<ExportStatus>(8);
    let exp_err = commands::export_nle_video_logic(
        ctrl.clone(),
        NleExportRequest {
            clips: vec![NleClipSpec {
                asset_id: "a1".to_string(),
                trim_start: 0.0,
                trim_end: 1.0,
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
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::DesktopOriginal,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            output_path: temp_dir
                .path()
                .join("blocked.mp4")
                .to_string_lossy()
                .into_owned(),
        },
        exp_tx,
    )
    .await
    .unwrap_err();
    assert!(exp_err.contains("recording a voiceover"), "{exp_err}");

    assert!(commands::cancel_voiceover_recording_logic(ctrl.clone())
        .await
        .unwrap());

    // 4. Rejecting a <0.1s recording removes temp files and leaves recorder idle.
    let short_backend = Arc::new(FakeVoiceoverBackend::fixed_duration(48_000, 1, 0.02));
    let produced_short = short_backend.produced_enough.clone().unwrap();
    let (tx4, _rx4) = mpsc::channel(16);
    commands::start_voiceover_recording_with_backend_logic(ctrl.clone(), short_backend, None, tx4)
        .await
        .unwrap();
    produced_short.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let short_err = commands::stop_voiceover_recording_logic(ctrl.clone(), server.clone())
        .await
        .unwrap_err();
    assert!(short_err.contains("too short"), "{short_err}");
    assert!(!ctrl.lock().await.is_recording_voiceover());
    assert!(dir_entries(&voiceovers_dir).is_empty());
}

#[tokio::test]
async fn test_startup_overview_v4_migration_and_session_resume() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join("config.json");
    let db_path = temp_dir.path().join("v4_upgrade.db");
    let clips_dir = temp_dir.path().join("clips");

    let legacy_video = temp_dir.path().join("legacy_game.mp4");
    let legacy_clip = temp_dir.path().join("legacy_game_clip_001.mp4");
    std::fs::write(&legacy_video, b"legacy video").unwrap();
    std::fs::write(&legacy_clip, b"legacy clip").unwrap();
    let legacy_video_str = std::fs::canonicalize(&legacy_video)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let legacy_clip_str = std::fs::canonicalize(&legacy_clip)
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Seed a real schema v4 database prior to v5 upgrade.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE clips (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                video_path TEXT NOT NULL,
                clip_path TEXT NOT NULL,
                start_time REAL NOT NULL,
                end_time REAL NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX idx_clips_video_path_created ON clips(video_path, created_at DESC, id DESC);
            CREATE UNIQUE INDEX idx_clips_path ON clips(clip_path);
            CREATE TABLE editor_drafts (
                source_video_path TEXT PRIMARY KEY,
                draft_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE editor_projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                source_video_path TEXT,
                project_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            PRAGMA user_version = 4;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
             VALUES (?1, ?2, 10.0, 20.0, '2026-06-01T12:00:00.000000000Z')",
            rusqlite::params![legacy_video_str, legacy_clip_str],
        )
        .unwrap();
    }

    // Opening Controller upgrades v4 -> v5 and backfills video_sessions from clips.
    let ctrl = Arc::new(Mutex::new(
        Controller::with_paths(config_path.clone(), db_path.clone(), clips_dir.clone()).unwrap(),
    ));
    let overview = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    assert_eq!(overview.recent_videos.len(), 1);
    assert_eq!(overview.recent_videos[0].video_path, legacy_video_str);
    assert_eq!(overview.recent_videos[0].clip_count, 1);
    assert!(overview.recent_videos[0].exists);
    assert_eq!(overview.clips.len(), 1);

    // Open a real 5s video, save playback position, reject mismatched-source write,
    // and verify resume_position persists across a full Controller restart.
    let active_video = temp_dir.path().join("active_game.mp4");
    make_fixture_video(
        &active_video,
        320,
        180,
        30,
        5.0,
        "blue",
        true,
        "yuv420p",
        "libx264",
    )
    .await;
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let (tx1, _rx1) = mpsc::channel(16);
    let first_open =
        commands::open_video_logic(ctrl.clone(), server.clone(), active_video.clone(), tx1)
            .await
            .unwrap();
    assert_eq!(first_open.resume_position, 0.0);

    commands::update_video_position_logic(
        ctrl.clone(),
        first_open.source_path.clone(),
        2.5,
        first_open.duration,
    )
    .await
    .unwrap();

    // Mismatched source path must be ignored and must not clobber active or legacy sessions.
    commands::update_video_position_logic(ctrl.clone(), legacy_video_str.clone(), 42.0, 100.0)
        .await
        .unwrap();

    // Simulate app restart with a fresh Controller and VideoServer.
    drop(ctrl);
    let restarted_ctrl = Arc::new(Mutex::new(
        Controller::with_paths(config_path, db_path, clips_dir).unwrap(),
    ));
    let restarted_server = Arc::new(Mutex::new(VideoServer::new()));

    let legacy_session = restarted_ctrl
        .lock()
        .await
        .store
        .get_video_session(&legacy_video_str)
        .unwrap()
        .unwrap();
    assert_eq!(legacy_session.last_position, 0.0);

    let (tx2, _rx2) = mpsc::channel(16);
    let resumed_open = commands::open_video_logic(
        restarted_ctrl.clone(),
        restarted_server.clone(),
        active_video.clone(),
        tx2,
    )
    .await
    .unwrap();
    assert!((resumed_open.resume_position - 2.5).abs() < 1e-6);

    // Near-end position (< 1s from duration) resets resume_position to 0.0 on next open.
    commands::update_video_position_logic(
        restarted_ctrl.clone(),
        resumed_open.source_path.clone(),
        resumed_open.duration - 0.3,
        resumed_open.duration,
    )
    .await
    .unwrap();
    let (tx3, _rx3) = mpsc::channel(16);
    let near_end_open = commands::open_video_logic(
        restarted_ctrl.clone(),
        restarted_server.clone(),
        active_video,
        tx3,
    )
    .await
    .unwrap();
    assert_eq!(near_end_open.resume_position, 0.0);
}

#[tokio::test]
async fn test_startup_overview_close_video_and_stale_handling() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let present_video = temp_dir.path().join("present.mp4");
    make_fixture_video(
        &present_video,
        320,
        180,
        30,
        3.0,
        "green",
        true,
        "yuv420p",
        "libx264",
    )
    .await;
    let missing_video = temp_dir.path().join("missing.mp4");
    std::fs::write(&missing_video, b"temporary").unwrap();
    let missing_video_str = std::fs::canonicalize(&missing_video)
        .unwrap()
        .to_string_lossy()
        .to_string();

    let keep_clip = temp_dir.path().join("keep_clip.mp4");
    let stale_clip = temp_dir.path().join("stale_clip.mp4");
    std::fs::write(&keep_clip, b"keep").unwrap();
    std::fs::write(&stale_clip, b"stale").unwrap();
    let unmounted_clip = temp_dir
        .path()
        .join("unmounted_drive_xyz")
        .join("preserved_clip.mp4");

    // Open present video first, then seed older missing session + clips + projects.
    let (tx, _rx) = mpsc::channel(16);
    let opened =
        commands::open_video_logic(ctrl.clone(), server.clone(), present_video.clone(), tx)
            .await
            .unwrap();
    let present_video_str = opened.source_path.clone();

    {
        let c = ctrl.lock().await;
        c.store
            .upsert_video_session(&missing_video_str, 120.0)
            .unwrap();
        c.store
            .add_clip(&present_video_str, keep_clip.to_str().unwrap(), 1.0, 2.0)
            .unwrap();
        c.store
            .add_clip(&present_video_str, stale_clip.to_str().unwrap(), 2.0, 3.0)
            .unwrap();
        c.store
            .add_clip(
                &missing_video_str,
                unmounted_clip.to_str().unwrap(),
                5.0,
                15.0,
            )
            .unwrap();

        let p1 = EditorProject {
            id: "proj_old".to_string(),
            name: "Older Reel".to_string(),
            source_video_path: Some(present_video_str.clone()),
            schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
            clips: vec![],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            created_at: None,
            updated_at: None,
        };
        c.store
            .save_editor_project(
                &p1.id,
                &p1.name,
                p1.source_video_path.as_deref(),
                &serde_json::to_string(&p1).unwrap(),
            )
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    {
        let c = ctrl.lock().await;
        let p2 = EditorProject {
            id: "proj_new".to_string(),
            name: "Newer Reel".to_string(),
            source_video_path: None,
            schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
            clips: vec![],
            transitions: vec![],
            audio_clips: vec![],
            overlays: vec![],
            preset_id: ExportPresetId::YouTube1080p,
            framing_mode: FramingMode::Letterbox,
            custom_export: None,
            created_at: None,
            updated_at: None,
        };
        c.store
            .save_editor_project(
                &p2.id,
                &p2.name,
                p2.source_video_path.as_deref(),
                &serde_json::to_string(&p2).unwrap(),
            )
            .unwrap();
    }

    // Delete the confirmed-stale clip (existing parent) and missing source video.
    std::fs::remove_file(&stale_clip).unwrap();
    std::fs::remove_file(&missing_video).unwrap();

    let overview = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    assert_eq!(
        overview.clips.len(),
        2,
        "stale clip pruned, unmounted clip kept"
    );
    assert_eq!(overview.recent_videos.len(), 2);
    assert_eq!(overview.recent_videos[0].video_path, missing_video_str);
    assert!(!overview.recent_videos[0].exists);
    assert_eq!(overview.recent_videos[0].clip_count, 1);
    assert_eq!(overview.recent_videos[1].video_path, present_video_str);
    assert!(overview.recent_videos[1].exists);
    assert_eq!(overview.recent_videos[1].clip_count, 1);
    assert_eq!(overview.projects.len(), 2);
    assert_eq!(overview.projects[0].id, "proj_new");
    assert_eq!(overview.projects[1].id, "proj_old");

    // Verify stale clip row was actually removed from SQLite.
    assert_eq!(ctrl.lock().await.store.get_all_clips().unwrap().len(), 2);

    // remove_recent_video removes only the session, preserving clips.
    commands::remove_recent_video_logic(ctrl.clone(), missing_video_str.clone())
        .await
        .unwrap();
    let after_remove = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    assert_eq!(after_remove.recent_videos.len(), 1);
    assert_eq!(after_remove.clips.len(), 2);

    // Register an editor asset on VideoServer, then close_video and confirm
    // open_generation advances, controller playback clears, stream URL stops
    // serving the video, and editor assets stay intact.
    let (_asset_id, asset_url) = server
        .lock()
        .await
        .register_asset(keep_clip.clone())
        .unwrap();
    let gen_before = ctrl.lock().await.open_generation;
    commands::close_video_logic(ctrl.clone(), server.clone())
        .await
        .unwrap();
    {
        let c = ctrl.lock().await;
        assert_eq!(c.open_generation, gen_before.wrapping_add(1));
        assert!(c.current_video.is_none());
        assert!(c.last_play_path.is_none());
        assert_eq!(c.clip_count, 0);
    }

    // Old stream URL now returns 404 while registered editor asset still returns 200.
    let fetch_status = |url: &str| -> u16 {
        let stripped = url.strip_prefix("http://").unwrap();
        let (addr, path) = stripped.split_once('/').unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(
            stream,
            "GET /{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            path, addr
        )
        .unwrap();
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).unwrap();
        let line = String::from_utf8_lossy(&buf[..n]);
        line.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap()
    };
    assert_eq!(fetch_status(&opened.stream_url), 404);
    assert_eq!(fetch_status(&asset_url), 200);
}

#[tokio::test]
async fn test_editor_global_resume_and_explicit_entry() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));

    let source_video = temp_dir.path().join("match_day.mp4");
    let clip1_path = temp_dir.path().join("match_clip_1.mp4");
    let clip2_path = temp_dir.path().join("match_clip_2.mp4");
    std::fs::write(&source_video, b"source").unwrap();
    make_fixture_video(
        &clip1_path,
        320,
        180,
        30,
        1.5,
        "red",
        true,
        "yuv420p",
        "libx264",
    )
    .await;
    make_fixture_video(
        &clip2_path,
        320,
        180,
        30,
        1.5,
        "blue",
        true,
        "yuv420p",
        "libx264",
    )
    .await;

    let source_str = std::fs::canonicalize(&source_video)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let clip1_str = std::fs::canonicalize(&clip1_path)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let clip2_str = std::fs::canonicalize(&clip2_path)
        .unwrap()
        .to_string_lossy()
        .to_string();

    let (clip1_id, clip2_id) = {
        let c = ctrl.lock().await;
        let c1 = c.store.add_clip(&source_str, &clip1_str, 0.0, 1.5).unwrap();
        let c2 = c.store.add_clip(&source_str, &clip2_str, 2.0, 3.5).unwrap();
        (c1.id, c2.id)
    };

    // 1. Save an older global project (source_video_path = None).
    let old_global = EditorProject {
        id: "proj_global_old".to_string(),
        name: "Global Old".to_string(),
        source_video_path: None,
        schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
        clips: vec![EditorProjectClipItem {
            id: "c_old".to_string(),
            clip_id: Some(clip1_id),
            source_path: clip1_str.clone(),
            trim_start: 0.0,
            trim_end: 1.5,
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
        transitions: vec![],
        audio_clips: vec![],
        overlays: vec![],
        preset_id: ExportPresetId::YouTube1080p,
        framing_mode: FramingMode::Letterbox,
        custom_export: None,
        created_at: None,
        updated_at: None,
    };
    commands::save_editor_project_logic(ctrl.clone(), old_global)
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(15)).await;

    // 2. Save a newer video-linked project (source_video_path = Some(source_str)).
    let newer_video_linked = EditorProject {
        id: "proj_video_newest".to_string(),
        name: "Match Day Highlights".to_string(),
        source_video_path: Some(source_str.clone()),
        schema_version: EDITOR_PROJECT_SCHEMA_VERSION,
        clips: vec![EditorProjectClipItem {
            id: "c_new".to_string(),
            clip_id: Some(clip2_id),
            source_path: clip2_str.clone(),
            trim_start: 0.0,
            trim_end: 1.5,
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
        transitions: vec![],
        audio_clips: vec![],
        overlays: vec![],
        preset_id: ExportPresetId::YouTube1080p,
        framing_mode: FramingMode::Letterbox,
        custom_export: None,
        created_at: None,
        updated_at: None,
    };
    commands::save_editor_project_logic(ctrl.clone(), newer_video_linked)
        .await
        .unwrap();

    // 3. With no video loaded (current_video = None), load_editor_project(None, None)
    //    must resume the newest project globally, even though it is video-linked.
    assert!(ctrl.lock().await.current_video.is_none());
    let resumed = commands::load_editor_project_logic(ctrl.clone(), server.clone(), None, None)
        .await
        .unwrap()
        .expect("should resume latest project globally");
    assert_eq!(resumed.id, "proj_video_newest");
    assert_eq!(
        resumed.source_video_path.as_deref(),
        Some(source_str.as_str())
    );
    assert_eq!(resumed.clips.len(), 1);
    assert!(!resumed.clips[0].clip.missing);

    // 4. Insert a corrupt newer project globally; load_editor_project(None, None)
    //    must remove the corrupt row and fall back to proj_video_newest.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    {
        let c = ctrl.lock().await;
        c.store
            .save_editor_project("proj_corrupt_top", "Corrupt", None, "{bad json")
            .unwrap();
    }
    let recovered = commands::load_editor_project_logic(ctrl.clone(), server.clone(), None, None)
        .await
        .unwrap()
        .expect("should recover past corrupt global row");
    assert_eq!(recovered.id, "proj_video_newest");
    assert!(ctrl
        .lock()
        .await
        .store
        .get_editor_project("proj_corrupt_top")
        .unwrap()
        .is_none());

    // 5. Explicit project_id loads the requested older project cleanly.
    let explicit = commands::load_editor_project_logic(
        ctrl.clone(),
        server.clone(),
        Some("proj_global_old".to_string()),
        None,
    )
    .await
    .unwrap()
    .expect("should load explicit project_id");
    assert_eq!(explicit.id, "proj_global_old");
    assert_eq!(explicit.clips.len(), 1);
    assert!(!explicit.clips[0].clip.missing);

    // 6. Seeding clips directly via prepare_editor_clip_logic hydrates assets without
    //    inserting any orphan blank project row.
    let count_before = commands::list_editor_projects_logic(ctrl.clone(), None)
        .await
        .unwrap()
        .len();
    let prepared =
        commands::prepare_editor_clip_logic(ctrl.clone(), server.clone(), Some(clip1_id), None)
            .await
            .unwrap();
    assert!(!prepared.missing);
    assert_eq!(prepared.clip_id, Some(clip1_id));
    let count_after = commands::list_editor_projects_logic(ctrl.clone(), None)
        .await
        .unwrap()
        .len();
    assert_eq!(count_before, count_after);
}

#[tokio::test]
async fn test_startup_overview_session_failure_preserves_stream() {
    let (ctrl, temp_dir) = create_test_controller();
    let server = Arc::new(Mutex::new(VideoServer::new()));
    let first = temp_dir.path().join("first.mp4");
    let second = temp_dir.path().join("second.mp4");
    for (path, color) in [(&first, "red"), (&second, "blue")] {
        make_fixture_video(path, 160, 120, 30, 3.0, color, false, "yuv420p", "libx264").await;
    }
    let (tx, _rx) = mpsc::channel(16);
    let opened = commands::open_video_logic(ctrl.clone(), server.clone(), first.clone(), tx)
        .await
        .unwrap();
    // A real SQLite failure after probing must not switch the active HTTP stream.
    let conn = rusqlite::Connection::open(temp_dir.path().join("test.db")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_session BEFORE INSERT ON video_sessions
         BEGIN SELECT RAISE(FAIL, 'session write rejected'); END;",
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let error = commands::open_video_logic(ctrl.clone(), server.clone(), second, tx)
        .await
        .unwrap_err();
    assert!(error.contains("session write rejected"), "{error}");
    assert_eq!(
        ctrl.lock().await.current_video,
        Some(std::fs::canonicalize(&first).unwrap())
    );

    let (addr, route) = opened
        .stream_url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /{route} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let body_start = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap()
        + 4;
    assert!(
        response[body_start..] == std::fs::read(first).unwrap(),
        "failed open must preserve both controller and HTTP playback source"
    );
}

#[tokio::test]
async fn test_startup_overview_preserves_unavailable_source_history() {
    let (ctrl, temp_dir) = create_test_controller();
    // An unmounted volume can leave its mount point directory present.
    let mount_point = temp_dir.path().join("volume");
    std::fs::create_dir(&mount_point).unwrap();
    let source = mount_point.join("game.mp4");
    let clip = mount_point.join("highlight.mp4");
    let source_str = source.to_str().unwrap();
    let id = {
        let c = ctrl.lock().await;
        c.store.upsert_video_session(source_str, 100.0).unwrap();
        c.store
            .add_clip(source_str, clip.to_str().unwrap(), 1.0, 5.0)
            .unwrap()
            .id
    };
    let overview = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    assert!(!overview.recent_videos[0].exists);
    assert_eq!(
        overview.clips.len(),
        1,
        "unavailable sources must preserve clip history even when the mount point exists"
    );
    assert_eq!(overview.recent_videos[0].clip_count, 1);
    assert_eq!(
        commands::get_all_clips_logic(ctrl.clone())
            .await
            .unwrap()
            .len(),
        1,
        "the editor clip picker must also preserve unavailable source history"
    );
    ctrl.lock().await.current_video = Some(source);
    assert_eq!(
        commands::get_clips_logic(ctrl.clone()).await.unwrap().len(),
        1,
        "an active video refresh after unmount must preserve unavailable source history"
    );
    assert!(ctrl
        .lock()
        .await
        .store
        .get_clip_by_id(id)
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn test_get_file_size_logic_and_startup_missing_sources_after_recent_removal() {
    let (ctrl, temp_dir) = create_test_controller();

    // get_file_size_logic returns exact bytes for regular files and rejects missing/dir paths.
    let sample_file = temp_dir.path().join("sample.mkv");
    let payload = vec![0x42u8; 4096];
    std::fs::write(&sample_file, &payload).unwrap();
    assert_eq!(
        commands::get_file_size_logic(sample_file.clone())
            .await
            .unwrap(),
        4096
    );
    assert!(
        commands::get_file_size_logic(temp_dir.path().join("does_not_exist.mkv"))
            .await
            .is_err()
    );
    assert!(commands::get_file_size_logic(temp_dir.path().to_path_buf())
        .await
        .is_err());

    // Seed an existing source + clip and two missing sources (one with a clip, one session-only).
    let present_video = std::fs::canonicalize(&sample_file)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let present_clip = temp_dir.path().join("present_clip.mp4");
    std::fs::write(&present_clip, b"clip").unwrap();

    let missing_with_clip = temp_dir
        .path()
        .join("missing_drive_b")
        .join("game_b.mp4")
        .to_string_lossy()
        .to_string();
    let missing_clip = temp_dir
        .path()
        .join("missing_drive_b")
        .join("game_b_clip.mp4")
        .to_string_lossy()
        .to_string();
    let missing_session_only = temp_dir
        .path()
        .join("missing_drive_a")
        .join("game_a.mp4")
        .to_string_lossy()
        .to_string();

    {
        let c = ctrl.lock().await;
        c.store.upsert_video_session(&present_video, 10.0).unwrap();
        c.store
            .add_clip(&present_video, present_clip.to_str().unwrap(), 0.0, 5.0)
            .unwrap();
        c.store
            .upsert_video_session(&missing_with_clip, 60.0)
            .unwrap();
        c.store
            .add_clip(&missing_with_clip, &missing_clip, 1.0, 6.0)
            .unwrap();
        c.store
            .upsert_video_session(&missing_session_only, 30.0)
            .unwrap();
    }

    let overview = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    let mut expected_missing = vec![missing_session_only.clone(), missing_with_clip.clone()];
    expected_missing.sort();
    assert_eq!(overview.missing_sources, expected_missing);

    // Removing the missing recent video must still report its path in missing_sources
    // while its saved clip remains in overview.clips.
    commands::remove_recent_video_logic(ctrl.clone(), missing_with_clip.clone())
        .await
        .unwrap();
    let after_remove = commands::get_startup_overview_logic(ctrl.clone())
        .await
        .unwrap();
    assert!(after_remove
        .recent_videos
        .iter()
        .all(|entry| entry.video_path != missing_with_clip));
    assert!(after_remove
        .clips
        .iter()
        .any(|clip| clip.video_path == missing_with_clip));
    assert_eq!(after_remove.missing_sources, expected_missing);
}
