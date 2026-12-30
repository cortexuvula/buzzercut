pub mod exporter;
pub mod filter_graph;
pub mod media_cache;
pub mod model;

pub use exporter::{decode_overlay_png_base64, Exporter};
pub use filter_graph::{
    build_filter_complex, build_nle_filter_complex, NleFilterGraphPlan, StagedOverlayInput,
};
pub use media_cache::{AudioWaveformData, ClipThumbnailStrip, EDITOR_CACHE_SUBDIR};
pub use model::*;

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::exporter::{
        escape_concat_path, parse_ffprobe_rate, parse_media_probe_json, TempFileGuard,
    };
    use super::model::resolve_target_dimensions_with_sar;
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
