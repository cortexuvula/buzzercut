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
  let bgA = $state<HTMLVideoElement | undefined>(undefined);
  let bgB = $state<HTMLVideoElement | undefined>(undefined);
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
  const retainedAudioEls = new Map<string, HTMLAudioElement>();
  let duckEnvelope = 1.0;

  // Cached HTMLImageElements for image overlays
  const loadedImages = new Map<string, HTMLImageElement>();

  let deckASrc = $state('');
  let deckBSrc = $state('');
  let primaryDeckIsB = $state(false);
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
  function clipGeometry(item: NleTimelineItem, cover: boolean) {
    const rotation = ((item.rotation % 360) + 360) % 360;
    const quarterTurn = rotation === 90 || rotation === 270;
    const sourceWidth = Math.max(2, item.clip.width);
    const sourceHeight = Math.max(2, item.clip.height);
    const rw = quarterTurn ? sourceHeight : sourceWidth;
    const rh = quarterTurn ? sourceWidth : sourceHeight;
    const crop = item.crop ?? { x: 0, y: 0, width: 1, height: 1 };
    const cw = item.crop ? Math.max(2, 2 * Math.floor(rw * crop.width / 2)) : rw;
    const ch = item.crop ? Math.max(2, 2 * Math.floor(rh * crop.height / 2)) : rh;
    const x = Math.min(rw - cw, Math.floor(rw * crop.x));
    const y = Math.min(rh - ch, Math.floor(rh * crop.y));
    const target = store?.getEstimatedExportDimensions() ?? { width: 1920, height: 1080 };
    const dar = cw / ch;
    const wider = dar >= target.width / target.height;
    const fw = cover
      ? wider ? 2 * Math.ceil(target.height * dar / 2) : target.width
      : wider ? target.width : Math.max(2, 2 * Math.floor(target.height * dar / 2));
    const fh = cover
      ? wider ? target.height : 2 * Math.ceil(target.width / dar / 2)
      : wider ? Math.max(2, 2 * Math.floor(target.width / dar / 2)) : target.height;
    return { sourceWidth, sourceHeight, rw, rh, cw, ch, x, y, fw, fh, target, rotation, quarterTurn };
  }

  function cropFrameStyle(item: NleTimelineItem | null, cover: boolean): string {
    if (!item) return '';
    const { fw, fh, target } = clipGeometry(item, cover);
    return `left: ${(target.width - fw) / target.width * 50}%; top: ${(target.height - fh) / target.height * 50}%; width: ${fw / target.width * 100}%; height: ${fh / target.height * 100}%;`;
  }

  function clipVideoStyle(item: NleTimelineItem | null, cover: boolean): string {
    if (!item) return '';
    const g = clipGeometry(item, cover);
    const scaleX = g.fw / g.cw;
    const scaleY = g.fh / g.ch;
    const width = g.sourceWidth * (g.quarterTurn ? scaleY : scaleX) / g.fw * 100;
    const height = g.sourceHeight * (g.quarterTurn ? scaleX : scaleY) / g.fh * 100;
    return `width: ${width}%; height: ${height}%; left: ${(g.rw / 2 - g.x) / g.cw * 100}%; top: ${(g.rh / 2 - g.y) / g.ch * 100}%; transform: translate(-50%, -50%) scale(${item.flip_h ? -1 : 1}, ${item.flip_v ? -1 : 1}) rotate(${g.rotation}deg);`;
  }

  function colorStyle(item: NleTimelineItem | null, filterId: string): string {
    return item && !isColorIdentity(item.color) ? `filter: url(#${filterId});` : '';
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
          outStyle: 'opacity: 1;',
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
    const [fi, fo] = audioFades(item.audio_fade_in, item.audio_fade_out, segDur);
    if (fi > 1e-4 && localSec < fi) {
      g *= Math.max(0, localSec / fi);
    }
    if (fo > 1e-4 && localSec > segDur - fo) {
      g *= Math.max(0, (segDur - localSec) / fo);
    }
    return Math.max(0, Math.min(2, g));
  }

  function audioFades(fadeIn: number, fadeOut: number, duration: number): [number, number] {
    const fi = Math.max(0, Math.min(fadeIn, duration));
    const fo = Math.max(0, Math.min(fadeOut, duration));
    const scale = fi + fo > duration ? duration / (fi + fo) : 1;
    return [fi * scale, fo * scale];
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

  function playbackReadyAt(time: number): boolean {
    if (!store) return false;
    const state = resolveReelTime(store.layout, time);
    const needed = state.activeTransition
      ? [
          [state.activeTransition.outgoingSegment, state.activeTransition.outgoingClipTime] as const,
          [state.activeTransition.incomingSegment, state.activeTransition.incomingClipTime] as const,
        ]
      : state.primarySegment ? [[state.primarySegment, state.primaryClipTime] as const] : [];
    const decks = [deckA, deckB];
    for (const [segment, clipTime] of needed) {
      const clip = store.clips[segment.index];
      if (!clip || clip.clip.missing) continue;
      const index = decks.findIndex((el) =>
        el && el.currentSrc === clip.clip.stream_url && el.readyState >= 2 && !el.seeking &&
        Math.abs(el.currentTime - clipTime) <= 0.25
      );
      if (index < 0) return false;
      decks.splice(index, 1);
    }
    for (const a of store.audioClips) {
      const local = time - a.timeline_offset;
      if (a.muted || a.audio.missing || a.volume <= 1e-4 || local < 0 || local >= a.trim_end - a.trim_start) continue;
      const el = audioEls[a.uid];
      if (!el || el.readyState < 2 || el.seeking ||
          Math.abs(el.currentTime - (a.trim_start + local)) > 0.25) return false;
    }
    return needed.length > 0;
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

  // Removing a playing audio item must also retire its Web Audio source. A
  // connected MediaElementAudioSourceNode can keep a detached element playing.
  $effect(() => {
    const activeIds = new Set(store?.audioClips.map((a) => a.uid) ?? []);
    for (const [uid, el] of retainedAudioEls) {
      if (!activeIds.has(uid) || audioEls[uid] !== el) {
        el.pause();
        mediaGainNodes.get(el)?.disconnect();
        mediaGainNodes.delete(el);
        retainedAudioEls.delete(uid);
      }
    }
    for (const uid of activeIds) {
      const el = audioEls[uid];
      if (el) retainedAudioEls.set(uid, el);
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
    let primaryUid: string | null = null;

    const tick = (now: number) => {
      const dt = Math.min(0.1, Math.max(0.001, (now - lastTs) / 1000));
      lastTs = now;

      if (store) {
        const playing = store.isPlaying;
        const candidateTime = Math.max(0, Math.min(store.totalDuration, store.reelTime + dt * store.shuttleRate));
        const playbackReady = store.shuttleRate < 0 || playbackReadyAt(candidateTime);
        if (playing && playbackReady && store.totalDuration > 0) {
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
          const nextSegment = store.layout.segments[outSeg.index + 1];
          if (!candidate.clip.missing && nextSegment && nextSegment.startTime - store.reelTime <= 0.6) {
            nextPreloadItem = candidate;
            nextPreloadTime = candidate.trim_start;
          }
        }

        const targetASrc = outItem && !outItem.clip.missing ? outItem.clip.stream_url : '';
        const standbySrc = primaryDeckIsB ? deckASrc : deckBSrc;
        if (outSeg && primaryUid !== outSeg.uid) {
          if (primaryUid !== null && targetASrc && standbySrc === targetASrc) {
            primaryDeckIsB = !primaryDeckIsB;
          }
          primaryUid = outSeg.uid;
        }
        const primaryDeck = primaryDeckIsB ? deckB : deckA;
        const incomingDeck = primaryDeckIsB ? deckA : deckB;
        const primaryBackground = primaryDeckIsB ? bgB : bgA;
        const incomingBackground = primaryDeckIsB ? bgA : bgB;

        const targetBSrc = inItem && !inItem.clip.missing
          ? inItem.clip.stream_url
          : nextPreloadItem
            ? nextPreloadItem.clip.stream_url
            : '';
        if (primaryDeckIsB) {
          if (deckBSrc !== targetASrc) deckBSrc = targetASrc;
          if (deckASrc !== targetBSrc) deckASrc = targetBSrc;
        } else {
          if (deckASrc !== targetASrc) deckASrc = targetASrc;
          if (deckBSrc !== targetBSrc) deckBSrc = targetBSrc;
        }

        const forwardPlay = playing && playbackReady && store.shuttleRate > 0;
        const absShuttle = Math.max(0.25, Math.abs(store.shuttleRate));

        if (outItem && outSeg && !outItem.clip.missing) {
          syncVideoElement(
            primaryDeck,
            targetASrc,
            state.primaryClipTime,
            outItem.speed * absShuttle,
            forwardPlay,
            forwardPlay ? 0.16 : 0.03
          );
          if (primaryBackground && store.framingMode === 'blur_fill') {
            syncVideoElement(
              primaryBackground,
              targetASrc,
              state.primaryClipTime,
              outItem.speed * absShuttle,
              forwardPlay,
              0.2
            );
          }
          if (primaryDeck) {
            const localOut = Math.max(0, store.reelTime - outSeg.startTime);
            const baseGain = clipGainAtLocalTime(outItem, localOut, outSeg.duration);
            const xfadeMul = tr ? 1 - tr.progress : 1;
            setMediaVolume(primaryDeck, baseGain * xfadeMul, true);
          }
        } else if (primaryDeck && !primaryDeck.paused) {
          primaryDeck.pause();
        }

        if (inItem && inSeg && tr && !inItem.clip.missing) {
          syncVideoElement(
            incomingDeck,
            targetBSrc,
            tr.incomingClipTime,
            inItem.speed * absShuttle,
            forwardPlay,
            forwardPlay ? 0.16 : 0.03
          );
          if (incomingBackground && store.framingMode === 'blur_fill') {
            syncVideoElement(incomingBackground, targetBSrc, tr.incomingClipTime, inItem.speed * absShuttle, forwardPlay, 0.2);
          }
          if (incomingDeck) {
            const localIn = Math.max(0, store.reelTime - inSeg.startTime);
            const baseGain = clipGainAtLocalTime(inItem, localIn, inSeg.duration);
            setMediaVolume(incomingDeck, baseGain * tr.progress, true);
          }
        } else if (nextPreloadItem && incomingDeck) {
          syncVideoElement(incomingDeck, targetBSrc, nextPreloadTime, nextPreloadItem.speed, false, 0.05);
          setMediaVolume(incomingDeck, 0, true);
          if (incomingBackground) syncVideoElement(incomingBackground, targetBSrc, nextPreloadTime, nextPreloadItem.speed, false, 0.05);
        } else {
          incomingDeck?.pause();
          incomingBackground?.pause();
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
          const approachingWindow = store.reelTime < a.timeline_offset && a.timeline_offset - store.reelTime <= 0.6;
          if (!inWindow || !forwardPlay || a.muted || a.volume <= 1e-4) {
            if (!el.paused) el.pause();
            if ((inWindow || approachingWindow) && el.readyState >= 1) {
              const target = a.trim_start + Math.max(0, store.reelTime - a.timeline_offset);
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
          const [fi, fo] = audioFades(a.fade_in, a.fade_out, segDur);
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
      for (const el of [deckA, deckB, bgA, bgB, ...Object.values(audioEls)]) el?.pause();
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

  const deckAClip = $derived(primaryDeckIsB ? incomingClip : outgoingClip);
  const deckBClip = $derived(primaryDeckIsB ? outgoingClip : incomingClip);
  const outColor = $derived(deckAClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
  const inColor = $derived(deckBClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
  const coverForeground = $derived(store?.framingMode === 'center_crop');
  const blurStyle = $derived.by(() => {
    const dims = store?.getEstimatedExportDimensions() ?? { width: 1920, height: 1080 };
    const sigma = Math.max(4, Math.min(24, Math.min(dims.width, dims.height) * 0.025));
    return `filter: blur(${sigma / dims.width * 100}cqw);`;
  });

  // Keyboard transport starts the same Web Audio graph as the Play button.
  $effect(() => { if (store?.isPlaying) ensureAudioGraph(); });
</script>

<div class="preview-root">
  <!--
    Declarative 4-stage Full-Range BT.709 YUV SVG equalizer matching FFmpeg `eq`
    (`scale=out_color_matrix=bt709:out_range=full,format=yuvj444p,eq=...` in `filter_graph.rs`):
      1. sRGB [R,G,B] -> Full-Range BT.709 [Y,Cb,Cr] (all channels remain inside [0, 1])
      2. Linear contrast+brightness on Y (R), linear saturation on Cb/Cr (G/B)
      3. Gamma (Y^(1/gamma)) on Y (R) only; chroma (G/B) identity
      4. Full-Range BT.709 [Y',Cb',Cr'] -> sRGB [R',G',B']
  -->
  <svg class="svg-defs" width="0" height="0" aria-hidden="true">
    <defs>
      <filter id="clip-eq-deckA" color-interpolation-filters="sRGB" x="0%" y="0%" width="100%" height="100%">
        <feColorMatrix
          type="matrix"
          values="0.212600 0.715200 0.072200 0 0  -0.114572 -0.385428 0.500000 0 0.5  0.500000 -0.454153 -0.045847 0 0.5  0 0 0 1 0"
        />
        <feComponentTransfer>
          <feFuncR type="linear" slope={outColor.contrast} intercept={0.5 * (1 - outColor.contrast) + outColor.brightness} />
          <feFuncG type="linear" slope={outColor.saturation} intercept={0.5 * (1 - outColor.saturation)} />
          <feFuncB type="linear" slope={outColor.saturation} intercept={0.5 * (1 - outColor.saturation)} />
        </feComponentTransfer>
        <feComponentTransfer>
          <feFuncR type="gamma" amplitude="1" exponent={1 / Math.max(0.1, outColor.gamma)} offset="0" />
          <feFuncG type="identity" />
          <feFuncB type="identity" />
        </feComponentTransfer>
        <feColorMatrix
          type="matrix"
          values="1 0 1.574800 0 -0.787400  1 -0.187324 -0.468124 0 0.327724  1 1.855600 0 0 -0.927800  0 0 0 1 0"
        />
      </filter>

      <filter id="clip-eq-deckB" color-interpolation-filters="sRGB" x="0%" y="0%" width="100%" height="100%">
        <feColorMatrix
          type="matrix"
          values="0.212600 0.715200 0.072200 0 0  -0.114572 -0.385428 0.500000 0 0.5  0.500000 -0.454153 -0.045847 0 0.5  0 0 0 1 0"
        />
        <feComponentTransfer>
          <feFuncR type="linear" slope={inColor.contrast} intercept={0.5 * (1 - inColor.contrast) + inColor.brightness} />
          <feFuncG type="linear" slope={inColor.saturation} intercept={0.5 * (1 - inColor.saturation)} />
          <feFuncB type="linear" slope={inColor.saturation} intercept={0.5 * (1 - inColor.saturation)} />
        </feComponentTransfer>
        <feComponentTransfer>
          <feFuncR type="gamma" amplitude="1" exponent={1 / Math.max(0.1, inColor.gamma)} offset="0" />
          <feFuncG type="identity" />
          <feFuncB type="identity" />
        </feComponentTransfer>
        <feColorMatrix
          type="matrix"
          values="1 0 1.574800 0 -0.787400  1 -0.187324 -0.468124 0 0.327724  1 1.855600 0 0 -0.927800  0 0 0 1 0"
        />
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
        <!-- Physical decks exchange roles at boundaries, retaining decoded incoming media. -->
        <div class="deck-layer" class:incoming={primaryDeckIsB} style="{primaryDeckIsB ? deckTransitionStyles.inStyle : deckTransitionStyles.outStyle} {colorStyle(deckAClip, 'clip-eq-deckA')}">
          {#if store.framingMode === 'blur_fill' && deckASrc}
            <div class="blurred-layer" style={blurStyle}>
              <div class="crop-frame" style={cropFrameStyle(deckAClip, true)}>
                <video bind:this={bgA} src={deckASrc} crossorigin="anonymous" muted playsinline tabindex="-1" aria-hidden="true" class="video-fg" style={clipVideoStyle(deckAClip, true)}><track kind="captions" /></video>
              </div>
            </div>
          {/if}
          <div class="crop-frame" style={cropFrameStyle(deckAClip, coverForeground)}>
            <video
              bind:this={deckA}
              src={deckASrc || undefined}
              crossorigin="anonymous"
              playsinline
              preload="auto"
              class="video-fg"
              style={clipVideoStyle(deckAClip, coverForeground)}
              onerror={() => { if (!primaryDeckIsB && deckASrc) playbackError = 'Unable to decode clip preview.'; }}
              onloadedmetadata={() => { playbackError = null; }}
            >
              <track kind="captions" />
            </video>
          </div>
        </div>

        <div class="deck-layer" class:incoming={!primaryDeckIsB} style="{primaryDeckIsB ? deckTransitionStyles.outStyle : deckTransitionStyles.inStyle} {colorStyle(deckBClip, 'clip-eq-deckB')}">
          {#if deckBSrc}
            {#if store.framingMode === 'blur_fill'}
              <div class="blurred-layer" style={blurStyle}>
                <div class="crop-frame" style={cropFrameStyle(deckBClip, true)}>
                  <video bind:this={bgB} src={deckBSrc} crossorigin="anonymous" muted playsinline tabindex="-1" aria-hidden="true" class="video-fg" style={clipVideoStyle(deckBClip, true)}><track kind="captions" /></video>
                </div>
              </div>
            {/if}
            <div class="crop-frame" style={cropFrameStyle(deckBClip, coverForeground)}>
              <video
                bind:this={deckB}
                src={deckBSrc}
                crossorigin="anonymous"
                playsinline
                preload="auto"
                class="video-fg"
                style={clipVideoStyle(deckBClip, coverForeground)}
                onerror={() => { if (primaryDeckIsB) playbackError = 'Unable to decode clip preview.'; }}
                onloadedmetadata={() => { playbackError = null; }}
              >
                <track kind="captions" />
              </video>
            </div>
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
    container-type: size;
  }

  .blurred-layer {
    position: absolute;
    inset: 0;
    pointer-events: none;
  }

  .deck-layer {
    position: absolute;
    inset: 0;
    z-index: 1;
    overflow: hidden;
    background: #000;
  }

  .deck-layer.incoming {
    z-index: 2;
  }

  .video-fg {
    position: absolute;
    object-fit: fill;
    transform-origin: center center;
  }

  .crop-frame {
    position: absolute;
    overflow: hidden;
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
