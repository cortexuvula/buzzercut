use crate::editor::model::{
    compute_effective_boundary_transitions, compute_effective_transitions, compute_total_duration,
    resolve_nle_target_dimensions, resolve_nle_target_fps, resolve_target_dimensions_with_sar,
    resolve_target_fps, validate_audio_clip, validate_boundary_transition, validate_clip_speed,
    validate_color, validate_crop, validate_custom_export_settings, validate_fade,
    validate_overlay_params, validate_rotation, validate_transition_secs, validate_trim_bounds,
    validate_volume, BoundaryTransition, CustomExportSettings, ExportPresetId, FilterGraphPlan,
    FramingMode, ResolvedAudioClip, ResolvedNleClip, ResolvedTimelineClip, TransitionKind,
    MAX_OVERLAYS,
};
use crate::error::{AppError, AppResult};

/// Overlay metadata passed to `build_nle_filter_complex`.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedOverlayInput {
    pub start_time: f64,
    pub end_time: f64,
    pub opacity: f64,
    /// `Some((x, y, width, height))` in normalized coordinates for `ImageAsset`;
    /// `None` for full-frame `RasterizedPng`.
    pub rect: Option<(f64, f64, f64, f64)>,
}

/// Generated Pro NLE `filter_complex` script plus active input index maps.
#[derive(Debug, Clone, PartialEq)]
pub struct NleFilterGraphPlan {
    pub plan: FilterGraphPlan,
    /// Indices into `audio_clips` that are active and must be passed as FFmpeg `-i` inputs.
    pub active_audio_indices: Vec<usize>,
    /// Indices into `overlays` that are active and must be passed as looped FFmpeg `-i` inputs.
    pub active_overlay_indices: Vec<usize>,
}

/// Build chained FFmpeg `atempo` filters within `[0.5, 2.0]` for any speed in `[0.25, 4.0]` (`GE1`).
pub(crate) fn build_atempo_chain(speed: f64) -> Vec<String> {
    let mut filters = Vec::new();
    let mut remaining = speed;
    while remaining > 2.0 + 1e-6 {
        filters.push("atempo=2.0".to_string());
        remaining /= 2.0;
    }
    while remaining < 0.5 - 1e-6 {
        filters.push("atempo=0.5".to_string());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 1e-4 {
        filters.push(format!("atempo={remaining:.6}"));
    }
    filters
}

/// Clamp `fade_in` and `fade_out` so their combined duration never exceeds `seg_dur`.
fn clamp_audio_fades(fade_in: f64, fade_out: f64, seg_dur: f64) -> (f64, f64) {
    let fi = fade_in.max(0.0).min(seg_dur);
    let fo = fade_out.max(0.0).min(seg_dur);
    let sum = fi + fo;
    if sum > seg_dur && sum > 0.0 {
        let scale = seg_dur / sum;
        (fi * scale, fo * scale)
    } else {
        (fi, fo)
    }
}

/// Build the normalized FFmpeg `filter_complex` script for assembling, framing,
/// trimming, and transitioning a sequence of legacy v1 clips.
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

/// Build the full Pro NLE FFmpeg `filter_complex` graph supporting:
/// - `GE1`: per-clip speed (`0.25x`–`4x`), chained `atempo`, post-speed quantized durations, and per-boundary `xfade`
/// - `GE3`: canonical Rotate/Flip → Clamped Even Crop → Framing → `eq` Color transform order
/// - `GE4`: per-video-clip mute/volume/fades, multi-track external audio (`atrim` + `asetpts=PTS-STARTPTS` + `aresample` + `aformat` + `volume` + `afade` + `adelay` + `apad` + `atrim`), pinned `sidechaincompress=threshold=0.063:ratio=4:attack=20:release=250` ducking, `amix=normalize=0` + `alimiter`, and optional `loudnorm`, while preserving video-only output when no audio exists
/// - `GE5`: looped finite still-image overlays (`overlay=x:y:shortest=0:eof_action=pass:format=auto:enable='between(t,s,e)'`) + final `format=yuv420p`
/// - `GE9`: custom resolution and FPS validation
pub fn build_nle_filter_complex(
    clips: &[ResolvedNleClip],
    transitions: &[BoundaryTransition],
    audio_clips: &[ResolvedAudioClip],
    overlays: &[StagedOverlayInput],
    preset_id: ExportPresetId,
    framing_mode: FramingMode,
    custom_export: Option<&CustomExportSettings>,
) -> AppResult<NleFilterGraphPlan> {
    if clips.is_empty() {
        return Err(AppError::Validation(
            "Cannot export an empty timeline — add at least one clip".to_string(),
        ));
    }
    if overlays.len() > MAX_OVERLAYS {
        return Err(AppError::Validation(format!(
            "Too many overlays ({}); maximum supported is {}",
            overlays.len(),
            MAX_OVERLAYS
        )));
    }
    if let Some(custom) = custom_export {
        validate_custom_export_settings(custom)?;
    }

    // Validate every video clip and collect normalized parameters.
    struct ValidatedClip {
        trim_start: f64,
        trim_end: f64,
        speed: f64,
        volume: f64,
        fade_in: f64,
        fade_out: f64,
        rotation: i32,
        crop: Option<crate::editor::model::NormalizedCrop>,
        color: crate::editor::model::ColorAdjustments,
    }
    let mut validated_clips = Vec::with_capacity(clips.len());
    for (idx, clip) in clips.iter().enumerate() {
        let label = format!("Clip #{}", idx + 1);
        let (trim_start, trim_end) =
            validate_trim_bounds(clip.trim_start, clip.trim_end, clip.probe.duration)
                .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let speed = validate_clip_speed(clip.speed)
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let volume = validate_volume(clip.volume)
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let fade_in = validate_fade(clip.audio_fade_in, "audio_fade_in")
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let fade_out = validate_fade(clip.audio_fade_out, "audio_fade_out")
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let rotation = validate_rotation(clip.rotation)
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;
        let crop = match clip.crop {
            Some(c) => {
                Some(validate_crop(c).map_err(|e| AppError::Validation(format!("{label}: {e}")))?)
            }
            None => None,
        };
        let color = validate_color(clip.color)
            .map_err(|e| AppError::Validation(format!("{label}: {e}")))?;

        validated_clips.push(ValidatedClip {
            trim_start,
            trim_end,
            speed,
            volume,
            fade_in,
            fade_out,
            rotation,
            crop,
            color,
        });
    }

    let mut validated_transitions = Vec::with_capacity(transitions.len());
    for (idx, &t) in transitions.iter().enumerate() {
        validated_transitions.push(
            validate_boundary_transition(t)
                .map_err(|e| AppError::Validation(format!("Transition #{}: {}", idx + 1, e)))?,
        );
    }

    let mut validated_audio_bounds = Vec::with_capacity(audio_clips.len());
    for (idx, a) in audio_clips.iter().enumerate() {
        let bounds = validate_audio_clip(a)
            .map_err(|e| AppError::Validation(format!("Audio clip #{}: {}", idx + 1, e)))?;
        validated_audio_bounds.push(bounds);
    }

    for (idx, ov) in overlays.iter().enumerate() {
        validate_overlay_params(ov.start_time, ov.end_time, ov.opacity, ov.rect)
            .map_err(|e| AppError::Validation(format!("Overlay #{}: {}", idx + 1, e)))?;
    }

    let (target_w, target_h) = resolve_nle_target_dimensions(preset_id, &clips[0], custom_export)?;
    let target_fps = resolve_nle_target_fps(preset_id, clips, custom_export);

    // Quantize each clip's post-speed duration onto the `target_fps` frame grid (`GE1`).
    struct QuantizedNleTrim {
        trim_start: f64,
        trim_end: f64,
        frame_count: f64,
        actual_dur: f64,
    }
    let mut quantized_trims = Vec::with_capacity(clips.len());
    let mut quantized_durations = Vec::with_capacity(clips.len());
    for vc in &validated_clips {
        let raw_dur = vc.trim_end - vc.trim_start;
        let eff_dur = raw_dur / vc.speed;
        let frame_count = (eff_dur * target_fps).round().max(1.0);
        let actual_dur = frame_count / target_fps;
        quantized_durations.push(actual_dur);
        quantized_trims.push(QuantizedNleTrim {
            trim_start: vc.trim_start,
            trim_end: vc.trim_end,
            frame_count,
            actual_dur,
        });
    }

    let effective_boundary: Vec<(TransitionKind, f64)> =
        compute_effective_boundary_transitions(&quantized_durations, &validated_transitions)
            .into_iter()
            .map(|(kind, duration)| {
                let duration = (duration * target_fps).round() / target_fps;
                (
                    if duration > 0.0 {
                        kind
                    } else {
                        TransitionKind::Cut
                    },
                    duration,
                )
            })
            .collect();
    let effective_transitions: Vec<f64> = effective_boundary.iter().map(|&(_, d)| d).collect();

    // Precompute exact timeline duration (matching the xfade offset rounding below).
    let predicted_total_duration = {
        let mut dur = quantized_durations[0];
        for i in 1..clips.len() {
            let (kind, fade) = effective_boundary[i - 1];
            if kind != TransitionKind::Cut && fade > 0.0 {
                let offset = ((dur - fade) * target_fps).round().max(0.0) / target_fps;
                dur = offset + quantized_durations[i];
            } else {
                dur += quantized_durations[i];
            }
        }
        dur.max(0.0)
    };

    // Determine which external audio clips and overlays are active within `[0, total_duration]`.
    let active_audio_indices: Vec<usize> = audio_clips
        .iter()
        .enumerate()
        .filter(|(_, a)| a.is_audible() && a.timeline_offset < predicted_total_duration - 1e-4)
        .map(|(idx, _)| idx)
        .collect();

    let active_overlay_indices: Vec<usize> = overlays
        .iter()
        .enumerate()
        .filter(|(_, ov)| {
            let s = ov.start_time.clamp(0.0, predicted_total_duration);
            let e = ov.end_time.clamp(0.0, predicted_total_duration);
            e > s + 1e-4 && ov.opacity > 1e-4
        })
        .map(|(idx, _)| idx)
        .collect();

    let has_active_video_audio = clips.iter().any(ResolvedNleClip::has_audible_audio);
    let has_any_output_audio = has_active_video_audio || !active_audio_indices.is_empty();

    let blur_sigma = ((target_w.min(target_h) as f64) * 0.025).clamp(4.0, 24.0);
    let fit_scale = format!(
        "scale=w='if(gte(dar,{target_w}/{target_h}),{target_w},max(2,2*floor({target_h}*dar/2)))':h='if(gte(dar,{target_w}/{target_h}),max(2,2*floor({target_w}/dar/2)),{target_h})',setsar=1"
    );
    let cover_scale = format!(
        "scale=w='if(gte(dar,{target_w}/{target_h}),2*ceil({target_h}*dar/2),{target_w})':h='if(gte(dar,{target_w}/{target_h}),{target_h},2*ceil({target_w}/dar/2))',setsar=1"
    );

    let mut chains: Vec<String> = Vec::new();

    for (i, clip) in clips.iter().enumerate() {
        let vc = &validated_clips[i];
        let qt = &quantized_trims[i];

        // 0. Trim + Speed + Frame-grid quantization (`GE1`).
        // `tpad=stop_mode=clone:stop_duration=0.2` guards against 1-frame rounding shortfall
        // so `trim=start_frame=0:end_frame={frame_count}` always emits exact quantized frames.
        let mut pre_filters: Vec<String> = vec![
            format!("trim=start={:.6}:end={:.6}", qt.trim_start, qt.trim_end),
            if (vc.speed - 1.0).abs() > 1e-4 {
                format!("setpts=(PTS-STARTPTS)/{:.6}", vc.speed)
            } else {
                "setpts=PTS-STARTPTS".to_string()
            },
            format!("fps={target_fps:.3}:start_time=0:round=up"),
            "tpad=stop_mode=clone:stop_duration=0.2".to_string(),
            format!("trim=start_frame=0:end_frame={:.0}", qt.frame_count),
            "setpts=PTS-STARTPTS".to_string(),
            "settb=AVTB".to_string(),
        ];

        // 1. Canonical Transform Step 1: Rotate (`transpose`) & Flip (`hflip`/`vflip`) (`GE3`).
        match vc.rotation {
            90 => pre_filters.push("transpose=1".to_string()),
            180 => {
                pre_filters.push("transpose=1".to_string());
                pre_filters.push("transpose=1".to_string());
            }
            270 => pre_filters.push("transpose=2".to_string()),
            _ => {}
        }
        if clip.flip_h {
            pre_filters.push("hflip".to_string());
        }
        if clip.flip_v {
            pre_filters.push("vflip".to_string());
        }

        // 2. Canonical Transform Step 2: Clamped normalized crop rounded to even pixels >= 2 (`GE3`).
        if let Some(crop) = vc.crop.filter(|c| !c.is_full_frame()) {
            let cw = crop.width;
            let ch = crop.height;
            let cx = crop.x;
            let cy = crop.y;
            pre_filters.push(format!(
                "crop=w='max(2,2*floor(iw*{cw:.6}/2))':h='max(2,2*floor(ih*{ch:.6}/2))':x='min(iw-max(2,2*floor(iw*{cw:.6}/2)),floor(iw*{cx:.6}))':y='min(ih-max(2,2*floor(ih*{ch:.6}/2)),floor(ih*{cy:.6}))'"
            ));
        }

        let base_v = format!("[{i}:V:0]{}", pre_filters.join(","));

        // 4. Canonical Transform Step 4: Color (`eq`) suffix applied after Framing (`GE3`).
        // Operate in full-range BT.709 YUV (`yuvj444p`) before converting back to TV-range
        // BT.709 `yuv420p` so black stays at Y=0 (not limited-range Y=16) and matches the
        // preview's 4-stage BT.709 YUV SVG equalizer filter on black, gray, and colors.
        let color_suffix = if !vc.color.is_identity() {
            format!(
                ",scale=out_color_matrix=bt709:out_range=full,format=yuvj444p,eq=brightness={:.4}:contrast={:.4}:saturation={:.4}:gamma={:.4},scale=in_color_matrix=bt709:in_range=full:out_color_matrix=bt709:out_range=tv",
                vc.color.brightness, vc.color.contrast, vc.color.saturation, vc.color.gamma
            )
        } else {
            ",scale=out_color_matrix=bt709:out_range=tv".to_string()
        };
        let bt709_tv_tail = "setsar=1,settb=AVTB,format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";

        // 3. Canonical Transform Step 3: Framing (`BlurFill`/`CenterCrop`/`Letterbox`) to even target dims.
        match framing_mode {
            FramingMode::BlurFill => {
                chains.push(format!("{base_v},split=2[bg{i}][fg{i}]"));
                chains.push(format!(
                    "[bg{i}]{cover_scale},crop={w}:{h},gblur=sigma={sigma:.1},format=yuv420p[bgb{i}]",
                    w = target_w,
                    h = target_h,
                    sigma = blur_sigma,
                ));
                chains.push(format!("[fg{i}]{fit_scale},format=yuv420p[fgs{i}]"));
                chains.push(format!(
                    "[bgb{i}][fgs{i}]overlay=(W-w)/2:(H-h)/2{color_suffix},{bt709_tv_tail}[v{i}]",
                ));
            }
            FramingMode::CenterCrop => {
                chains.push(format!(
                    "{base_v},{cover_scale},crop={w}:{h}{color_suffix},{bt709_tv_tail}[v{i}]",
                    w = target_w,
                    h = target_h,
                ));
            }
            FramingMode::Letterbox => {
                chains.push(format!(
                    "{base_v},{fit_scale}{color_suffix},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,{bt709_tv_tail}[v{i}]",
                    w = target_w,
                    h = target_h,
                ));
            }
        }

        // Per-video-clip audio chain (`GE1`, `GE4`): mute/volume/fades on speed-adjusted audio.
        if has_any_output_audio {
            if clip.has_audible_audio() {
                let mut a_filters: Vec<String> = vec![
                    // Preserve source A/V offsets before trimming or changing speed. Resetting
                    // to the first surviving sample would move delayed audio to clip time zero.
                    "aresample=48000:async=1:first_pts=0".to_string(),
                    format!("atrim=start={:.6}:end={:.6}", qt.trim_start, qt.trim_end),
                    format!("asetpts=PTS-{:.6}/TB", qt.trim_start),
                ];
                a_filters.extend(build_atempo_chain(vc.speed));
                a_filters.push("aresample=48000:async=1:first_pts=0".to_string());
                a_filters.push("aformat=sample_fmts=fltp:channel_layouts=stereo".to_string());
                a_filters.push(format!("apad=whole_dur={:.6}", qt.actual_dur));
                a_filters.push(format!("atrim=duration={:.6}", qt.actual_dur));
                a_filters.push("asetpts=PTS-STARTPTS".to_string());

                if (vc.volume - 1.0).abs() > 1e-4 {
                    a_filters.push(format!("volume={:.4}", vc.volume));
                }

                let (fi, fo) = clamp_audio_fades(vc.fade_in, vc.fade_out, qt.actual_dur);
                if fi > 1e-4 {
                    a_filters.push(format!("afade=t=in:st=0:d={fi:.6}"));
                }
                if fo > 1e-4 {
                    let fade_out_start = (qt.actual_dur - fo).max(0.0);
                    a_filters.push(format!("afade=t=out:st={fade_out_start:.6}:d={fo:.6}"));
                }

                chains.push(format!("[{i}:a:0]{}[a{i}]", a_filters.join(",")));
            } else {
                chains.push(format!(
                    "anullsrc=r=48000:cl=stereo,atrim=0:{seg_dur:.6},asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:channel_layouts=stereo[a{i}]",
                    seg_dur = qt.actual_dur,
                ));
            }
        }
    }

    // Assemble main V1 video & main audio bus across clip boundaries.
    let (mut cur_v_label, mut cur_a_label, total_duration) = if clips.len() == 1 {
        (
            "v0".to_string(),
            if has_any_output_audio {
                Some("a0".to_string())
            } else {
                None
            },
            quantized_durations[0],
        )
    } else if effective_boundary
        .iter()
        .all(|&(kind, d)| kind == TransitionKind::Cut || d <= 0.0)
    {
        let mut concat_inputs = String::new();
        for i in 0..clips.len() {
            concat_inputs.push_str(&format!("[v{i}]"));
            if has_any_output_audio {
                concat_inputs.push_str(&format!("[a{i}]"));
            }
        }
        let total = compute_total_duration(&quantized_durations, &effective_transitions);
        if has_any_output_audio {
            chains.push(format!(
                "{concat_inputs}concat=n={}:v=1:a=1[vmain][amain]",
                clips.len()
            ));
            ("vmain".to_string(), Some("amain".to_string()), total)
        } else {
            chains.push(format!(
                "{concat_inputs}concat=n={}:v=1:a=0[vmain]",
                clips.len()
            ));
            ("vmain".to_string(), None, total)
        }
    } else {
        let mut cur_v = "v0".to_string();
        let mut cur_a = "a0".to_string();
        let mut timeline_dur = quantized_durations[0];

        for i in 1..clips.len() {
            let is_last = i == clips.len() - 1;
            let next_v = if is_last {
                "vmain".to_string()
            } else {
                format!("vx{i}")
            };
            let next_a = if is_last {
                "amain".to_string()
            } else {
                format!("ax{i}")
            };
            let (kind, fade) = effective_boundary[i - 1];

            if let Some(xfade_name) = kind.xfade_name().filter(|_| fade > 0.0) {
                let offset = ((timeline_dur - fade) * target_fps).round().max(0.0) / target_fps;
                chains.push(format!(
                    "[{cur_v}][v{i}]xfade=transition={xfade_name}:duration={fade:.6}:offset={offset:.6}[{next_v}]"
                ));
                if has_any_output_audio {
                    chains.push(format!(
                        "[{cur_a}][a{i}]acrossfade=d={fade:.6}:c1=tri:c2=tri[{next_a}]"
                    ));
                }
                timeline_dur = offset + quantized_durations[i];
            } else {
                chains.push(format!("[{cur_v}][v{i}]concat=n=2:v=1:a=0[{next_v}]"));
                if has_any_output_audio {
                    chains.push(format!("[{cur_a}][a{i}]concat=n=2:v=0:a=1[{next_a}]"));
                }
                timeline_dur += quantized_durations[i];
            }

            cur_v = next_v;
            cur_a = next_a;
        }

        (
            cur_v,
            if has_any_output_audio {
                Some(cur_a)
            } else {
                None
            },
            timeline_dur.max(0.0),
        )
    };

    // Mix external audio tracks (A1/A2) with normalized timestamps, signal-dependent ducking,
    // and non-attenuating `amix=normalize=0,alimiter` (`GE4`).
    let mut next_input_idx = clips.len();
    if !active_audio_indices.is_empty() {
        let mut ducked_labels: Vec<String> = Vec::new();
        let mut unducked_labels: Vec<String> = Vec::new();

        for (k, &orig_idx) in active_audio_indices.iter().enumerate() {
            let a = &audio_clips[orig_idx];
            let (trim_start, trim_end) = validated_audio_bounds[orig_idx];
            let seg_dur = (trim_end - trim_start).max(0.0);
            let (fi, fo) = clamp_audio_fades(a.fade_in, a.fade_out, seg_dur);
            let offset_ms = (a.timeline_offset * 1_000.0).round() as u64;

            let mut ext_filters: Vec<String> = vec![
                format!("atrim=start={trim_start:.6}:end={trim_end:.6}"),
                "asetpts=PTS-STARTPTS".to_string(),
                "aresample=48000:async=1:first_pts=0".to_string(),
                "aformat=sample_fmts=fltp:channel_layouts=stereo".to_string(),
                format!("volume={:.4}", a.volume),
            ];
            if fi > 1e-4 {
                ext_filters.push(format!("afade=t=in:st=0:d={fi:.6}"));
            }
            if fo > 1e-4 {
                let fo_start = (seg_dur - fo).max(0.0);
                ext_filters.push(format!("afade=t=out:st={fo_start:.6}:d={fo:.6}"));
            }
            if offset_ms > 0 {
                ext_filters.push(format!("adelay={offset_ms}:all=1"));
                // Reset PTS from sample count so `adelay`'s prepended silence frames never carry
                // `AV_NOPTS_VALUE` / negative timestamps into `apad` + `atrim`.
                ext_filters.push("asetpts=N/SR/TB".to_string());
            }
            ext_filters.push(format!("apad=whole_dur={total_duration:.6}"));
            ext_filters.push(format!("atrim=duration={total_duration:.6}"));
            ext_filters.push("asetpts=N/SR/TB".to_string());

            let ext_label = format!("ext_a{k}");
            chains.push(format!(
                "[{next_input_idx}:a:0]{}[{ext_label}]",
                ext_filters.join(",")
            ));
            next_input_idx += 1;

            if a.duck_under_video && has_active_video_audio {
                ducked_labels.push(ext_label);
            } else {
                unducked_labels.push(ext_label);
            }
        }

        let main_a = cur_a_label.expect("main audio bus exists when external audio is active");
        let mut final_mix_inputs: Vec<String> = Vec::new();

        if !ducked_labels.is_empty() {
            chains.push(format!("[{main_a}]asplit=2[amain_mix][amain_sc]"));
            final_mix_inputs.push("[amain_mix]".to_string());

            let duck_in = if ducked_labels.len() == 1 {
                ducked_labels[0].clone()
            } else {
                let joined: String = ducked_labels.iter().map(|l| format!("[{l}]")).collect();
                chains.push(format!(
                    "{joined}amix=inputs={}:duration=first:dropout_transition=0:normalize=0[ext_duck_in]",
                    ducked_labels.len()
                ));
                "ext_duck_in".to_string()
            };

            // Pinned shared compressor parameters matching preview AnalyserNode (`2A` / `GE4`).
            chains.push(format!(
                "[{duck_in}][amain_sc]sidechaincompress=threshold=0.063:ratio=4:attack=20:release=250[ext_ducked]"
            ));
            final_mix_inputs.push("[ext_ducked]".to_string());
        } else {
            final_mix_inputs.push(format!("[{main_a}]"));
        }

        for lbl in &unducked_labels {
            final_mix_inputs.push(format!("[{lbl}]"));
        }

        let mix_count = final_mix_inputs.len();
        chains.push(format!(
            "{}amix=inputs={mix_count}:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.98,atrim=duration={total_duration:.6},asetpts=PTS-STARTPTS[amixed]",
            final_mix_inputs.join("")
        ));
        cur_a_label = Some("amixed".to_string());
    }

    // Optional EBU R128 loudness normalization capped to `total_duration` (`GE4`, `GE9`).
    if custom_export.is_some_and(|c| c.loudnorm) {
        if let Some(a_lbl) = cur_a_label.take() {
            chains.push(format!(
                "[{a_lbl}]loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000:async=1,atrim=duration={total_duration:.6},asetpts=PTS-STARTPTS[anorm]"
            ));
            cur_a_label = Some("anorm".to_string());
        }
    }

    // Composite active looped still-image overlays (`GE5`).
    if !active_overlay_indices.is_empty() {
        for (j, &orig_idx) in active_overlay_indices.iter().enumerate() {
            let ov = &overlays[orig_idx];
            let s = ov.start_time.clamp(0.0, total_duration);
            let e = ov.end_time.clamp(0.0, total_duration);

            let (ow, oh, ox, oy) = match ov.rect {
                Some((nx, ny, nw, nh)) => (
                    ((nw * target_w as f64).round() as i32).max(2),
                    ((nh * target_h as f64).round() as i32).max(2),
                    (nx * target_w as f64).round() as i32,
                    (ny * target_h as f64).round() as i32,
                ),
                None => (target_w as i32, target_h as i32, 0, 0),
            };

            let ov_label = format!("ov{j}");
            let next_v = format!("vov{j}");
            chains.push(format!(
                "[{next_input_idx}:v:0]scale={ow}:{oh}:flags=lanczos,format=rgba,colorchannelmixer=aa={:.4}[{ov_label}]",
                ov.opacity
            ));
            chains.push(format!(
                "[{cur_v_label}][{ov_label}]overlay=x={ox}:y={oy}:shortest=0:eof_action=pass:format=auto:enable='between(t,{s:.6},{e:.6})'[{next_v}]"
            ));
            cur_v_label = next_v;
            next_input_idx += 1;
        }

        chains.push(format!(
            "[{cur_v_label}]format=yuv420p,setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv[vfinal]"
        ));
        cur_v_label = "vfinal".to_string();
    }

    Ok(NleFilterGraphPlan {
        plan: FilterGraphPlan {
            script: chains.join(";\n"),
            video_out_label: format!("[{cur_v_label}]"),
            audio_out_label: cur_a_label.map(|l| format!("[{l}]")),
            target_width: target_w,
            target_height: target_h,
            target_fps,
            total_duration,
            effective_transitions,
        },
        active_audio_indices,
        active_overlay_indices,
    })
}
