use buzzercut::{
    cleanup, commands,
    controller::Controller,
    editor::{
        EditorDraft, EditorDraftItem, ExportPresetId, ExportRequest, ExportStatus, Exporter,
        FramingMode, TimelineClipSpec,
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
    assert!(failure.contains("Failed to finalize"), "{failure}");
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
