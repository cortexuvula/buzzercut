<script lang="ts">
  import { onMount } from 'svelte';
  import type { EditorStore } from '$lib/stores/editorStore.svelte';
  import {
    formatTimecode,
    resolveReelTime,
    type ResolvedReelState,
  } from '$lib/editor/timelineMath';
  import { renderOverlayToContext } from '$lib/editor/overlayRenderer';
  import type {
    ColorAdjustments,
    ExportPresetInfo,
    FramingMode,
    NleTimelineItem,
    TimelineItem,
    TransitionKind,
  } from '$lib/types';

  interface Props {
    store?: EditorStore;
    // Legacy v1 props retained for compile-safe staging before U8 rewires VideoEditor.svelte
    items?: TimelineItem[];
    selectedIndex?: number;
    onSelectIndex?: (index: number) => void;
    preset?: ExportPresetInfo | null;
    framingMode?: FramingMode;
    transitionSecs?: number;
    onPlayheadChange?: (clipTime: number) => void;
  }

  let { store }: Props = $props();

  // Pinned compressor constants matching FFmpeg `sidechaincompress=threshold=0.063:ratio=4:attack=20:release=250` (`2A` / `GE4`)
  const DUCK_THRESHOLD = 0.063;
  const DUCK_RATIO = 4;
  const DUCK_ATTACK_SECS = 0.02;
  const DUCK_RELEASE_SECS = 0.25;
  const AUDIO_DRIFT_TOLERANCE = 0.12;

  let deckA = $state<HTMLVideoElement | undefined>(undefined);
  let deckB = $state<HTMLVideoElement | undefined>(undefined);
  let bgVideo = $state<HTMLVideoElement | undefined>(undefined);
  let overlayCanvas = $state<HTMLCanvasElement | undefined>(undefined);
  let stageFrameEl = $state<HTMLDivElement | undefined>(undefined);

  // Audio elements map for A1/A2 external audio clips
  let audioEls: Record<string, HTMLAudioElement | undefined> = $state({});

  // Web Audio graph state for 0–200% gain, crossfades, and AnalyserNode ducking (`2A`)
  let audioCtx: AudioContext | null = null;
  let mainBusGain: GainNode | null = null;
  let mainAnalyser: AnalyserNode | null = null;
  let analyserBuf: Float32Array<ArrayBuffer> | null = null;
  const mediaGainNodes = new WeakMap<HTMLMediaElement, GainNode>();
  let duckEnvelope = 1.0;

  // Cached HTMLImageElements for image overlays
  const loadedImages = new Map<string, HTMLImageElement>();

  let deckASrc = $state('');
  let deckBSrc = $state('');
  let bgSrc = $state('');
  let playbackError = $state<string | null>(null);

  const resolved: ResolvedReelState = $derived(
    store
      ? resolveReelTime(store.layout, store.reelTime)
      : { primarySegment: null, primaryClipTime: 0, activeTransition: null }
  );

  const outgoingClip = $derived<NleTimelineItem | null>(
    store && resolved.primarySegment ? store.clips[resolved.primarySegment.index] ?? null : null
  );

  const incomingClip = $derived<NleTimelineItem | null>(
    store && resolved.activeTransition
      ? store.clips[resolved.activeTransition.incomingSegment.index] ?? null
      : null
  );

  const stageAspectRatio = $derived.by(() => {
    if (!store) return 16 / 9;
    const dims = store.getEstimatedExportDimensions();
    if (dims.width > 0 && dims.height > 0) {
      return dims.width / dims.height;
    }
    return 16 / 9;
  });

  const stageBackdropColor = $derived.by(() => {
    const kind = resolved.activeTransition?.transition.kind;
    if (kind === 'fade_white') return '#ffffff';
    return '#000000';
  });

  function isColorIdentity(c: ColorAdjustments): boolean {
    return (
      Math.abs(c.brightness) < 1e-4 &&
      Math.abs(c.contrast - 1) < 1e-4 &&
      Math.abs(c.saturation - 1) < 1e-4 &&
      Math.abs(c.gamma - 1) < 1e-4
    );
  }

  /**
   * Canonical transform order (`GE3`):
   * (1) Rotate & Flip -> (2) Normalized Crop -> (3) Framing -> (4) SVG `eq` filter (`3A`).
   */
  function clipVideoStyle(item: NleTimelineItem | null, filterId: string): string {
    if (!item) return '';
    const transforms: string[] = [];
    if (item.crop) {
      const cx = item.crop.x + item.crop.width / 2;
      const cy = item.crop.y + item.crop.height / 2;
      const scaleX = 1 / Math.max(0.05, item.crop.width);
      const scaleY = 1 / Math.max(0.05, item.crop.height);
      const tx = (0.5 - cx) * 100;
      const ty = (0.5 - cy) * 100;
      transforms.push(`scale(${scaleX.toFixed(4)}, ${scaleY.toFixed(4)})`);
      transforms.push(`translate(${tx.toFixed(2)}%, ${ty.toFixed(2)}%)`);
    }
    if (item.flip_h) transforms.push('scaleX(-1)');
    if (item.flip_v) transforms.push('scaleY(-1)');
    if (item.rotation !== 0) transforms.push(`rotate(${item.rotation}deg)`);

    const parts: string[] = [];
    if (transforms.length > 0) {
      parts.push(`transform: ${transforms.join(' ')};`);
    }
    if (!isColorIdentity(item.color)) {
      parts.push(`filter: url(#${filterId});`);
    }
    return parts.join(' ');
  }

  function transitionDeckStyles(
    kind: TransitionKind | null,
    p: number
  ): { outStyle: string; inStyle: string } {
    if (!kind || kind === 'cut') {
      return { outStyle: 'opacity: 1;', inStyle: 'opacity: 0; pointer-events: none;' };
    }
    switch (kind) {
      case 'fade':
        return {
          outStyle: `opacity: ${(1 - p).toFixed(4)};`,
          inStyle: `opacity: ${p.toFixed(4)};`,
        };
      case 'fade_black':
      case 'fade_white':
        return {
          outStyle: `opacity: ${Math.max(0, 1 - 2 * p).toFixed(4)};`,
          inStyle: `opacity: ${Math.max(0, 2 * p - 1).toFixed(4)};`,
        };
      case 'wipe_left':
        return {
          outStyle: 'opacity: 1;',
          inStyle: `opacity: 1; clip-path: inset(0 0 0 ${((1 - p) * 100).toFixed(2)}%);`,
        };
      case 'wipe_right':
        return {
          outStyle: 'opacity: 1;',
          inStyle: `opacity: 1; clip-path: inset(0 ${((1 - p) * 100).toFixed(2)}% 0 0);`,
        };
      case 'slide_left':
        return {
          outStyle: `opacity: 1; transform: translateX(${(-p * 100).toFixed(2)}%);`,
          inStyle: `opacity: 1; transform: translateX(${((1 - p) * 100).toFixed(2)}%);`,
        };
      case 'slide_right':
        return {
          outStyle: `opacity: 1; transform: translateX(${(p * 100).toFixed(2)}%);`,
          inStyle: `opacity: 1; transform: translateX(${(-(1 - p) * 100).toFixed(2)}%);`,
        };
      case 'zoom_in':
        return {
          outStyle: `opacity: ${(1 - p).toFixed(4)}; transform: scale(${(1 + p * 0.25).toFixed(4)});`,
          inStyle: `opacity: ${p.toFixed(4)}; transform: scale(${(0.8 + p * 0.2).toFixed(4)});`,
        };
    }
  }

  const deckTransitionStyles = $derived.by(() => {
    const active = resolved.activeTransition;
    if (!active) return transitionDeckStyles(null, 0);
    return transitionDeckStyles(active.transition.kind, active.progress);
  });

  function ensureAudioGraph() {
    if (audioCtx) {
      if (audioCtx.state === 'suspended') {
        audioCtx.resume().catch(() => {});
      }
      return;
    }
    const Ctor = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return;
    audioCtx = new Ctor();
    mainBusGain = audioCtx.createGain();
    mainAnalyser = audioCtx.createAnalyser();
    mainAnalyser.fftSize = 1024;
    analyserBuf = new Float32Array(new ArrayBuffer(mainAnalyser.fftSize * 4));
    mainBusGain.connect(mainAnalyser);
    mainAnalyser.connect(audioCtx.destination);
  }

  function getOrAttachGain(el: HTMLMediaElement, routeToMainBus: boolean): GainNode | null {
    if (!audioCtx || !mainBusGain) return null;
    const existing = mediaGainNodes.get(el);
    if (existing) return existing;
    try {
      const src = audioCtx.createMediaElementSource(el);
      const gain = audioCtx.createGain();
      src.connect(gain);
      gain.connect(routeToMainBus ? mainBusGain : audioCtx.destination);
      mediaGainNodes.set(el, gain);
      return gain;
    } catch {
      return null;
    }
  }

  function clipGainAtLocalTime(item: NleTimelineItem, localSec: number, segDur: number): number {
    if (item.muted || item.volume <= 1e-4) return 0;
    let g = item.volume;
    const fi = Math.max(0, Math.min(item.audio_fade_in, segDur));
    const fo = Math.max(0, Math.min(item.audio_fade_out, segDur));
    if (fi > 1e-4 && localSec < fi) {
      g *= Math.max(0, localSec / fi);
    }
    if (fo > 1e-4 && localSec > segDur - fo) {
      g *= Math.max(0, (segDur - localSec) / fo);
    }
    return Math.max(0, Math.min(2, g));
  }

  function setMediaVolume(el: HTMLMediaElement, gain: number, routeToMainBus: boolean) {
    const safe = Math.max(0, Math.min(2, Number.isFinite(gain) ? gain : 0));
    const node = getOrAttachGain(el, routeToMainBus);
    if (node) {
      node.gain.value = safe;
      el.volume = 1;
      el.muted = safe <= 1e-4;
    } else {
      el.muted = safe <= 1e-4;
      el.volume = Math.min(1, safe);
    }
  }

  function syncVideoElement(
    el: HTMLVideoElement | undefined,
    src: string,
    targetTime: number,
    speed: number,
    shouldPlay: boolean,
    tolerance = 0.14
  ) {
    if (!el || !src) return;
    if (el.readyState >= 1) {
      const rate = Math.max(0.25, Math.min(4, speed));
      if (Math.abs(el.playbackRate - rate) > 0.01) {
        el.playbackRate = rate;
      }
      if (Math.abs((el.currentTime || 0) - targetTime) > tolerance) {
        try {
          el.currentTime = targetTime;
        } catch {
          // Ignore transient seek before ready
        }
      }
    }
    if (shouldPlay && el.paused) {
      el.play().catch(() => {});
    } else if (!shouldPlay && !el.paused) {
      el.pause();
    }
  }

  // Keep overlay images preloaded when overlays change
  $effect(() => {
    if (!store) return;
    for (const ov of store.overlays) {
      if (ov.kind === 'image' && ov.image_asset && !ov.image_asset.missing && ov.image_asset.stream_url) {
        const url = ov.image_asset.stream_url;
        if (!loadedImages.has(url)) {
          const img = new Image();
          img.crossOrigin = 'anonymous';
          img.src = url;
          loadedImages.set(url, img);
        }
      }
    }
  });

  function drawOverlaysCanvas() {
    if (!store || !overlayCanvas) return;
    const dims = store.getEstimatedExportDimensions();
    const w = Math.max(320, Math.min(1280, dims.width));
    const h = Math.max(180, Math.round(w / stageAspectRatio));
    if (overlayCanvas.width !== w || overlayCanvas.height !== h) {
      overlayCanvas.width = w;
      overlayCanvas.height = h;
    }
    const ctx = overlayCanvas.getContext('2d');
    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);

    const t = store.reelTime;
    for (const ov of store.overlays) {
      if (t >= ov.start_time && t <= ov.end_time) {
        const img =
          ov.kind === 'image' && ov.image_asset?.stream_url
            ? loadedImages.get(ov.image_asset.stream_url) ?? null
            : null;
        renderOverlayToContext(ctx, ov, w, h, { applyOpacity: true, loadedImage: img });
      }
    }
  }

  // Redraw canvas whenever overlays, reelTime, or preset aspect changes
  $effect(() => {
    if (!store) return;
    void store.reelTime;
    void store.overlays;
    void stageAspectRatio;
    drawOverlaysCanvas();
  });

  // Main unified rAF playback & sync loop
  onMount(() => {
    let rafId = 0;
    let lastTs = performance.now();

    const tick = (now: number) => {
      const dt = Math.min(0.1, Math.max(0.001, (now - lastTs) / 1000));
      lastTs = now;

      if (store) {
        const playing = store.isPlaying;
        if (playing && store.totalDuration > 0) {
          const nextTime = store.reelTime + dt * store.shuttleRate;
          if (nextTime >= store.totalDuration) {
            store.reelTime = store.totalDuration;
            store.isPlaying = false;
            store.shuttleRate = 1;
          } else if (nextTime <= 0 && store.shuttleRate < 0) {
            store.reelTime = 0;
            store.isPlaying = false;
            store.shuttleRate = 1;
          } else {
            store.reelTime = nextTime;
          }
        }

        const state = resolveReelTime(store.layout, store.reelTime);
        const outSeg = state.primarySegment;
        const outItem = outSeg ? store.clips[outSeg.index] ?? null : null;
        const tr = state.activeTransition;
        const inSeg = tr ? tr.incomingSegment : null;
        const inItem = inSeg ? store.clips[inSeg.index] ?? null : null;

        // Preload upcoming clip on deckB within 0.6s of boundary so transitions are glitch-free
        let nextPreloadItem: NleTimelineItem | null = null;
        let nextPreloadTime = 0;
        if (!inItem && outSeg && store.clips[outSeg.index + 1]) {
          const candidate = store.clips[outSeg.index + 1];
          if (!candidate.clip.missing && outSeg.endTime - store.reelTime <= 0.6) {
            nextPreloadItem = candidate;
            nextPreloadTime = candidate.trim_start;
          }
        }

        const targetASrc = outItem && !outItem.clip.missing ? outItem.clip.stream_url : '';
        if (deckASrc !== targetASrc) deckASrc = targetASrc;

        const targetBSrc = inItem && !inItem.clip.missing
          ? inItem.clip.stream_url
          : nextPreloadItem
            ? nextPreloadItem.clip.stream_url
            : '';
        if (deckBSrc !== targetBSrc) deckBSrc = targetBSrc;

        if (store.framingMode === 'blur_fill') {
          if (bgSrc !== targetASrc) bgSrc = targetASrc;
        } else if (bgSrc !== '') {
          bgSrc = '';
        }

        const forwardPlay = playing && store.shuttleRate > 0;
        const absShuttle = Math.max(0.25, Math.abs(store.shuttleRate));

        if (outItem && outSeg && !outItem.clip.missing) {
          syncVideoElement(
            deckA,
            targetASrc,
            state.primaryClipTime,
            outItem.speed * absShuttle,
            forwardPlay,
            forwardPlay ? 0.16 : 0.03
          );
          if (bgVideo && store.framingMode === 'blur_fill') {
            syncVideoElement(
              bgVideo,
              targetASrc,
              state.primaryClipTime,
              outItem.speed * absShuttle,
              forwardPlay,
              0.2
            );
          }
          if (deckA) {
            const localOut = Math.max(0, store.reelTime - outSeg.startTime);
            const baseGain = clipGainAtLocalTime(outItem, localOut, outSeg.duration);
            const xfadeMul = tr ? 1 - tr.progress : 1;
            setMediaVolume(deckA, baseGain * xfadeMul, true);
          }
        } else if (deckA && !deckA.paused) {
          deckA.pause();
        }

        if (inItem && inSeg && tr && !inItem.clip.missing) {
          syncVideoElement(
            deckB,
            targetBSrc,
            tr.incomingClipTime,
            inItem.speed * absShuttle,
            forwardPlay,
            forwardPlay ? 0.16 : 0.03
          );
          if (deckB) {
            const localIn = Math.max(0, store.reelTime - inSeg.startTime);
            const baseGain = clipGainAtLocalTime(inItem, localIn, inSeg.duration);
            setMediaVolume(deckB, baseGain * tr.progress, true);
          }
        } else if (nextPreloadItem && deckB) {
          syncVideoElement(deckB, targetBSrc, nextPreloadTime, nextPreloadItem.speed, false, 0.05);
          setMediaVolume(deckB, 0, true);
        } else if (deckB && !deckB.paused) {
          deckB.pause();
        }

        // Compute signal-dependent RMS envelope on main-video bus matching FFmpeg `sidechaincompress` (`2A`)
        if (mainAnalyser && analyserBuf && forwardPlay) {
          mainAnalyser.getFloatTimeDomainData(analyserBuf);
          let sumSq = 0;
          for (let i = 0; i < analyserBuf.length; i++) {
            const s = analyserBuf[i];
            sumSq += s * s;
          }
          const rms = Math.sqrt(sumSq / analyserBuf.length);
          const targetEnv =
            rms > DUCK_THRESHOLD ? Math.pow(rms / DUCK_THRESHOLD, 1 / DUCK_RATIO - 1) : 1.0;
          const tau = targetEnv < duckEnvelope ? DUCK_ATTACK_SECS : DUCK_RELEASE_SECS;
          const alpha = 1 - Math.exp(-dt / tau);
          duckEnvelope += (targetEnv - duckEnvelope) * alpha;
        } else {
          duckEnvelope = 1.0;
        }

        // Synchronize external A1/A2 `<audio>` tracks with fades, ducking, and drift re-seek (`GE8`)
        for (const a of store.audioClips) {
          const el = audioEls[a.uid];
          if (!el || a.audio.missing) continue;
          const segDur = Math.max(0, a.trim_end - a.trim_start);
          const segEnd = a.timeline_offset + segDur;
          const inWindow = store.reelTime >= a.timeline_offset && store.reelTime < segEnd;
          if (!inWindow || !forwardPlay || a.muted || a.volume <= 1e-4) {
            if (!el.paused) el.pause();
            if (inWindow && el.readyState >= 1) {
              const target = a.trim_start + (store.reelTime - a.timeline_offset);
              if (Math.abs((el.currentTime || 0) - target) > 0.08) {
                try { el.currentTime = target; } catch {}
              }
            }
            continue;
          }

          const local = store.reelTime - a.timeline_offset;
          const targetTime = a.trim_start + local;
          if (el.readyState >= 1 && Math.abs((el.currentTime || 0) - targetTime) > AUDIO_DRIFT_TOLERANCE) {
            try { el.currentTime = targetTime; } catch {}
          }
          if (Math.abs(el.playbackRate - absShuttle) > 0.01) {
            el.playbackRate = Math.max(0.25, Math.min(4, absShuttle));
          }
          if (el.paused) {
            el.play().catch(() => {});
          }

          let gain = a.volume;
          const fi = Math.max(0, Math.min(a.fade_in, segDur));
          const fo = Math.max(0, Math.min(a.fade_out, segDur));
          if (fi > 1e-4 && local < fi) gain *= local / fi;
          if (fo > 1e-4 && local > segDur - fo) gain *= Math.max(0, (segDur - local) / fo);
          if (a.duck_under_video) gain *= duckEnvelope;
          setMediaVolume(el, gain, false);
        }

        drawOverlaysCanvas();
      }

      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(rafId);
      if (audioCtx) {
        audioCtx.close().catch(() => {});
        audioCtx = null;
      }
    };
  });

  function togglePlay() {
    if (!store || store.clips.length === 0) return;
    ensureAudioGraph();
    if (store.isPlaying) {
      store.isPlaying = false;
      store.shuttleRate = 1;
    } else {
      if (store.reelTime >= store.totalDuration - 0.02) {
        store.reelTime = 0;
      }
      store.shuttleRate = 1;
      store.isPlaying = true;
    }
  }

  function stepClip(dir: 1 | -1) {
    if (!store || store.layout.segments.length === 0) return;
    const curIdx = resolved.primarySegment?.index ?? 0;
    const target = store.layout.segments[curIdx + dir];
    if (target) {
      store.reelTime = target.startTime;
      store.selection = { kind: 'clip', uid: target.uid };
    }
  }

  // Interactive drag / resize for selected overlay on the stage
  function startStageOverlayDrag(mode: 'move' | 'resize', e: PointerEvent) {
    if (!store || !store.selectedOverlay || !stageFrameEl) return;
    e.stopPropagation();
    const ov = store.selectedOverlay;
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    store.beginTransaction();

    const rect = stageFrameEl.getBoundingClientRect();
    const startX = e.clientX;
    const startY = e.clientY;
    const init = { x: ov.x, y: ov.y, width: ov.width, height: ov.height };

    const onMove = (ev: PointerEvent) => {
      const dx = (ev.clientX - startX) / Math.max(1, rect.width);
      const dy = (ev.clientY - startY) / Math.max(1, rect.height);
      if (mode === 'move') {
        store.updateOverlay(
          ov.id,
          {
            x: Math.max(0, Math.min(1 - init.width, Math.round((init.x + dx) * 1000) / 1000)),
            y: Math.max(0, Math.min(1 - init.height, Math.round((init.y + dy) * 1000) / 1000)),
          },
          true
        );
      } else {
        store.updateOverlay(
          ov.id,
          {
            width: Math.max(0.06, Math.min(1 - init.x, Math.round((init.width + dx) * 1000) / 1000)),
            height: Math.max(0.04, Math.min(1 - init.y, Math.round((init.height + dy) * 1000) / 1000)),
          },
          true
        );
      }
    };
    const onUp = () => {
      store.commitTransaction();
      el.removeEventListener('pointermove', onMove);
      el.removeEventListener('pointerup', onUp);
      el.removeEventListener('pointercancel', onUp);
    };
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', onUp);
    el.addEventListener('pointercancel', onUp);
  }

  const outColor = $derived(outgoingClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
  const inColor = $derived(incomingClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
</script>

<div class="preview-root">
  <!-- Declarative SVG filters matching FFmpeg `eq` exact additive brightness + contrast + gamma + saturation (`3A`) -->
  <svg class="svg-defs" width="0" height="0" aria-hidden="true">
    <defs>
      <filter id="clip-eq-deckA" color-interpolation-filters="sRGB">
        <feComponentTransfer>
          <feFuncR type="linear" slope={outColor.contrast} intercept={0.5 * (1 - outColor.contrast) + outColor.brightness} />
          <feFuncG type="linear" slope={outColor.contrast} intercept={0.5 * (1 - outColor.contrast) + outColor.brightness} />
          <feFuncB type="linear" slope={outColor.contrast} intercept={0.5 * (1 - outColor.contrast) + outColor.brightness} />
        </feComponentTransfer>
        <feComponentTransfer>
          <feFuncR type="gamma" amplitude="1" exponent={1 / Math.max(0.1, outColor.gamma)} offset="0" />
          <feFuncG type="gamma" amplitude="1" exponent={1 / Math.max(0.1, outColor.gamma)} offset="0" />
          <feFuncB type="gamma" amplitude="1" exponent={1 / Math.max(0.1, outColor.gamma)} offset="0" />
        </feComponentTransfer>
        <feColorMatrix type="saturate" values={String(outColor.saturation)} />
      </filter>

      <filter id="clip-eq-deckB" color-interpolation-filters="sRGB">
        <feComponentTransfer>
          <feFuncR type="linear" slope={inColor.contrast} intercept={0.5 * (1 - inColor.contrast) + inColor.brightness} />
          <feFuncG type="linear" slope={inColor.contrast} intercept={0.5 * (1 - inColor.contrast) + inColor.brightness} />
          <feFuncB type="linear" slope={inColor.contrast} intercept={0.5 * (1 - inColor.contrast) + inColor.brightness} />
        </feComponentTransfer>
        <feComponentTransfer>
          <feFuncR type="gamma" amplitude="1" exponent={1 / Math.max(0.1, inColor.gamma)} offset="0" />
          <feFuncG type="gamma" amplitude="1" exponent={1 / Math.max(0.1, inColor.gamma)} offset="0" />
          <feFuncB type="gamma" amplitude="1" exponent={1 / Math.max(0.1, inColor.gamma)} offset="0" />
        </feComponentTransfer>
        <feColorMatrix type="saturate" values={String(inColor.saturation)} />
      </filter>
    </defs>
  </svg>

  <!-- Hidden synchronized external audio elements (A1 / A2) -->
  {#if store}
    {#each store.audioClips as a (a.uid)}
      {#if !a.audio.missing && a.audio.stream_url}
        <audio
          bind:this={audioEls[a.uid]}
          src={a.audio.stream_url}
          crossorigin="anonymous"
          preload="auto"
        ></audio>
      {/if}
    {/each}
  {/if}

  <div class="stage-outer">
    <div
      bind:this={stageFrameEl}
      class="stage-frame"
      style="--stage-aspect: {stageAspectRatio}; background: {stageBackdropColor};"
    >
      {#if !store || store.clips.length === 0}
        <div class="stage-empty">
          <p class="empty-title">No clips in timeline</p>
          <p class="empty-hint">Click <strong>+ Video</strong> on the timeline to build your highlight edit.</p>
        </div>
      {:else if outgoingClip?.clip.missing}
        <div class="stage-empty missing">
          <p class="empty-title">Missing Clip File</p>
          <p class="empty-hint">{outgoingClip.clip.file_name} was moved or deleted from disk.</p>
        </div>
      {:else}
        {#if store.framingMode === 'blur_fill' && bgSrc}
          <video
            bind:this={bgVideo}
            src={bgSrc}
            crossorigin="anonymous"
            muted
            playsinline
            tabindex="-1"
            aria-hidden="true"
            class="video-bg"
          >
            <track kind="captions" />
          </video>
        {/if}

        <!-- Outgoing Deck A -->
        <div class="deck-layer" style={deckTransitionStyles.outStyle}>
          <video
            bind:this={deckA}
            src={deckASrc}
            crossorigin="anonymous"
            playsinline
            preload="auto"
            class="video-fg"
            class:cover={store.framingMode === 'center_crop'}
            style={clipVideoStyle(outgoingClip, 'clip-eq-deckA')}
            onerror={() => { playbackError = 'Unable to decode clip preview.'; }}
            onloadedmetadata={() => { playbackError = null; }}
          >
            <track kind="captions" />
          </video>
        </div>

        <!-- Incoming Deck B (dual-deck overlapping transition) -->
        <div class="deck-layer incoming" style={deckTransitionStyles.inStyle}>
          {#if deckBSrc}
            <video
              bind:this={deckB}
              src={deckBSrc}
              crossorigin="anonymous"
              playsinline
              preload="auto"
              class="video-fg"
              class:cover={store.framingMode === 'center_crop'}
              style={clipVideoStyle(incomingClip, 'clip-eq-deckB')}
            >
              <track kind="captions" />
            </video>
          {/if}
        </div>

        <!-- Live WYSIWYG Canvas Overlay Layer -->
        <canvas bind:this={overlayCanvas} class="overlay-canvas"></canvas>

        <!-- Interactive Drag/Resize Handle for Selected Active Overlay -->
        {#if store.selectedOverlay && store.reelTime >= store.selectedOverlay.start_time && store.reelTime <= store.selectedOverlay.end_time}
          {@const ov = store.selectedOverlay}
          <div
            class="overlay-box-handle"
            style="left: {ov.x * 100}%; top: {ov.y * 100}%; width: {ov.width * 100}%; height: {ov.height * 100}%;"
            role="presentation"
            onpointerdown={(e) => startStageOverlayDrag('move', e)}
          >
            <div
              class="overlay-resize-corner"
              role="presentation"
              title="Drag to resize overlay"
              onpointerdown={(e) => startStageOverlayDrag('resize', e)}
            ></div>
          </div>
        {/if}

        {#if playbackError}
          <div class="preview-error" role="alert"><p>{playbackError}</p></div>
        {/if}
      {/if}
    </div>
  </div>

  <div class="transport-bar">
    <div class="transport-buttons">
      <button
        type="button"
        class="transport-btn"
        onclick={() => stepClip(-1)}
        disabled={!store || (resolved.primarySegment?.index ?? 0) <= 0}
        aria-label="Previous clip"
        title="Previous clip"
      >⏮</button>
      <button
        type="button"
        class="transport-btn primary"
        onclick={togglePlay}
        disabled={!store || store.clips.length === 0 || Boolean(outgoingClip?.clip.missing)}
        aria-label={store?.isPlaying ? 'Pause' : 'Play'}
      >
        {store?.isPlaying ? 'Pause' : 'Play'}
      </button>
      <button
        type="button"
        class="transport-btn"
        onclick={() => stepClip(1)}
        disabled={!store || (resolved.primarySegment?.index ?? 0) >= store.clips.length - 1}
        aria-label="Next clip"
        title="Next clip"
      >⏭</button>
      {#if store && store.isPlaying && store.shuttleRate !== 1}
        <span class="shuttle-badge">{store.shuttleRate}×</span>
      {/if}
    </div>

    <div class="scrubber-group">
      <input
        type="range"
        class="scrubber"
        min="0"
        max={Math.max(0.1, store?.totalDuration ?? 0.1)}
        step="0.02"
        value={store?.reelTime ?? 0}
        oninput={(e) => {
          if (!store) return;
          store.isPlaying = false;
          store.reelTime = e.currentTarget.valueAsNumber;
        }}
        disabled={!store || store.totalDuration <= 0}
        aria-label="Global reel playhead"
      />
      <div class="time-readout">
        <span>
          {#if store && resolved.primarySegment}
            Clip {resolved.primarySegment.index + 1}/{store.clips.length} · Src {formatTimecode(resolved.primaryClipTime)}
          {:else}
            Ready
          {/if}
        </span>
        <span>Reel: {formatTimecode(store?.reelTime ?? 0)} / {formatTimecode(store?.totalDuration ?? 0)}</span>
      </div>
    </div>
  </div>
</div>

<style>
  .svg-defs {
    position: absolute;
    width: 0;
    height: 0;
    pointer-events: none;
  }

  .preview-root {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
    min-height: 0;
    height: 100%;
  }

  .stage-outer {
    flex: 1;
    min-height: 11rem;
    background: #080706;
    border: 1px solid var(--border);
    border-radius: 8px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0.4rem;
    overflow: hidden;
    position: relative;
    container-type: size;
  }

  .stage-frame {
    position: relative;
    width: min(100%, calc(100cqh * var(--stage-aspect)));
    aspect-ratio: var(--stage-aspect);
    border-radius: 6px;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    box-shadow: 0 4px 20px rgba(0, 0, 0, 0.45);
  }

  .video-bg {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    filter: blur(18px) brightness(0.65);
    transform: scale(1.12);
    pointer-events: none;
  }

  .deck-layer {
    position: absolute;
    inset: 0;
    z-index: 1;
    overflow: hidden;
  }

  .deck-layer.incoming {
    z-index: 2;
  }

  .video-fg {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: contain;
    transform-origin: center center;
  }

  .video-fg.cover {
    object-fit: cover;
  }

  .overlay-canvas {
    position: absolute;
    inset: 0;
    z-index: 4;
    width: 100%;
    height: 100%;
    pointer-events: none;
  }

  .overlay-box-handle {
    position: absolute;
    z-index: 5;
    border: 1.5px dashed var(--ring);
    background: rgba(255, 209, 102, 0.08);
    cursor: move;
    box-sizing: border-box;
  }

  .overlay-resize-corner {
    position: absolute;
    right: -5px;
    bottom: -5px;
    width: 10px;
    height: 10px;
    background: var(--ring);
    border: 1px solid #000;
    border-radius: 2px;
    cursor: nwse-resize;
  }

  .stage-empty {
    text-align: center;
    padding: 1.25rem;
    color: var(--text-secondary);
    max-width: 24rem;
    z-index: 3;
  }

  .stage-empty.missing,
  .stage-empty.missing .empty-title {
    color: var(--danger-text);
  }

  .empty-title {
    margin: 0 0 0.35rem;
    font-weight: 700;
    color: var(--text-primary);
  }

  .empty-hint {
    margin: 0;
    font-size: 0.82rem;
    line-height: 1.4;
  }

  .preview-error {
    position: absolute;
    inset: 0;
    z-index: 8;
    background: rgba(0, 0, 0, 0.85);
    color: #fecaca;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1rem;
    text-align: center;
    font-size: 0.88rem;
  }

  .transport-bar {
    display: flex;
    align-items: center;
    gap: 0.65rem;
    padding: 0.4rem 0.65rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    flex-shrink: 0;
  }

  .transport-buttons {
    display: flex;
    align-items: center;
    gap: 0.35rem;
    flex-shrink: 0;
  }

  .transport-btn {
    padding: 0.32rem 0.65rem;
    min-height: 2rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    cursor: pointer;
    font-size: 0.82rem;
    font-weight: 700;
  }

  .transport-btn.primary {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
    font-weight: 800;
  }

  .transport-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .shuttle-badge {
    font-size: 0.72rem;
    font-weight: 800;
    color: var(--accent-text);
    background: var(--bg-tertiary);
    padding: 0.15rem 0.4rem;
    border-radius: 4px;
    font-variant-numeric: tabular-nums;
  }

  .scrubber-group {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 0.15rem;
    min-width: 0;
  }

  .scrubber {
    width: 100%;
    accent-color: var(--accent);
    cursor: pointer;
    margin: 0;
  }

  .time-readout {
    display: flex;
    justify-content: space-between;
    font-size: 0.74rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    gap: 0.5rem;
  }
</style>
