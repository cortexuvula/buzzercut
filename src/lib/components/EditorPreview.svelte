<script lang="ts">
  import { onMount } from 'svelte';
  import type { EditorStore } from '$lib/stores/editorStore.svelte';
  import {
    formatTimecode,
    resolveReelTime,
    type ResolvedReelState,
  } from '$lib/editor/timelineMath';
  import { transitionPreviewStyles } from '$lib/editor/transitionPreview';
  import { renderOverlayToContext } from '$lib/editor/overlayRenderer';
  import type {
    ColorAdjustments,
    ExportPresetInfo,
    FramingMode,
    NleTimelineItem,
    TimelineItem,
  } from '$lib/types';

  interface Props {
    store?: EditorStore;
    disabled?: boolean;
    // Legacy v1 props retained for compile-safe staging before U8 rewires VideoEditor.svelte
    items?: TimelineItem[];
    selectedIndex?: number;
    onSelectIndex?: (index: number) => void;
    preset?: ExportPresetInfo | null;
    framingMode?: FramingMode;
    transitionSecs?: number;
    onPlayheadChange?: (clipTime: number) => void;
  }

  let { store, disabled = false }: Props = $props();

  // Pinned compressor constants matching FFmpeg `sidechaincompress=threshold=0.063:ratio=4:attack=20:release=250` (`2A` / `GE4`)
  const DUCK_THRESHOLD = 0.063;
  const DUCK_RATIO = 4;
  const DUCK_ATTACK_SECS = 0.02;
  const DUCK_RELEASE_SECS = 0.25;

  // Sync tolerances & cooldowns tuned to avoid play/pause/seek thrashing on WebKitGTK/GStreamer
  const VIDEO_HARD_SEEK_TOLERANCE = 0.6;
  const VIDEO_RECORDING_HARD_SEEK_TOLERANCE = 0.75;
  const VIDEO_SEEK_COOLDOWN_MS = 1500;
  const VIDEO_RECORDING_SEEK_COOLDOWN_MS = 1500;
  const VIDEO_PLAY_GRACE_MS = 400;
  const VIDEO_RECORDING_PLAY_GRACE_MS = 500;
  const VIDEO_PAUSED_TOLERANCE = 0.03;
  const DECK_STALL_TIMEOUT_MS = 400;

  const AUDIO_INITIAL_SEEK_TOLERANCE = 0.06;
  const AUDIO_HARD_SEEK_TOLERANCE = 0.6;
  const AUDIO_SEEK_COOLDOWN_MS = 1500;
  const AUDIO_PLAY_GRACE_MS = 400;
  const AUDIO_PAUSED_TOLERANCE = 0.02;
  const PREROLL_MAX_WAIT_MS = 1200;

  const IDLE_TRANSITION_STYLES = Object.freeze({
    outStyle: 'opacity: 1;',
    inStyle: 'opacity: 0; visibility: hidden; pointer-events: none; z-index: 0;',
    backgroundOffset: 0,
  });

  interface MediaSyncState {
    playStartedAtMs: number;
    lastSeekAtMs: number;
    lastSeekTarget: number | null;
    playPending: boolean;
    lastGain: number | null;
  }

  let deckA = $state<HTMLVideoElement | undefined>(undefined);
  let deckB = $state<HTMLVideoElement | undefined>(undefined);
  let bgA = $state<HTMLVideoElement | undefined>(undefined);
  let bgB = $state<HTMLVideoElement | undefined>(undefined);
  let overlayCanvas = $state<HTMLCanvasElement | undefined>(undefined);
  let stageFrameEl = $state<HTMLDivElement | undefined>(undefined);

  // Audio elements map for A1/A2 external audio clips
  let audioEls: Record<string, HTMLAudioElement | undefined> = $state({});

  // Web Audio graph state for >100% gain and AnalyserNode ducking (`2A`)
  interface MediaAudioChain {
    source: MediaElementAudioSourceNode;
    gain: GainNode;
  }
  let audioCtx: AudioContext | null = null;
  let mainBusGain: GainNode | null = null;
  let mainAnalyser: AnalyserNode | null = null;
  let analyserBuf: Float32Array<ArrayBuffer> | null = null;
  const mediaAudioNodes = new WeakMap<HTMLMediaElement, MediaAudioChain>();
  const mediaSyncStates = new WeakMap<HTMLMediaElement, MediaSyncState>();
  const normalMediaGains = new WeakMap<HTMLMediaElement, { gain: number; mainBus: boolean }>();
  const muteForVoiceover = $derived(
    (store?.voiceoverState === 'recording' || store?.voiceoverState === 'saving') &&
      store.voiceoverMuteTimeline
  );
  const hasActiveDucking = $derived(
    Boolean(store?.audioClips.some((a) => !a.muted && !a.audio.missing && a.volume > 1e-4 && a.duck_under_video))
  );
  const needsWebAudioGraph = $derived.by(() => {
    if (!store) return false;
    if (hasActiveDucking) return true;
    return (
      store.clips.some((c) => !c.muted && !c.clip.missing && c.volume > 1 + 1e-4) ||
      store.audioClips.some((a) => !a.muted && !a.audio.missing && a.volume > 1 + 1e-4)
    );
  });
  const retainedAudioEls = new Map<string, HTMLAudioElement>();
  const lastAudioParams = new Map<string, { trimStart: number; timelineOffset: number }>();
  const pendingAudioReseek = new Set<string>();
  let retainedDeckA: HTMLVideoElement | null = null;
  let retainedDeckB: HTMLVideoElement | null = null;
  let duckEnvelope = 1.0;

  // Cached HTMLImageElements for image overlays
  const loadedImages = new Map<string, HTMLImageElement>();
  let imageLoadVersion = $state(0);
  let canvasHasContent = false;
  let lastOverlayRenderKey = '';

  function getSyncState(el: HTMLMediaElement): MediaSyncState {
    let state = mediaSyncStates.get(el);
    if (!state) {
      state = {
        playStartedAtMs: 0,
        lastSeekAtMs: -Infinity,
        lastSeekTarget: null,
        playPending: false,
        lastGain: null,
      };
      mediaSyncStates.set(el, state);
    }
    return state;
  }

  let deckASrc = $state('');
  let deckBSrc = $state('');
  let primaryDeckIsB = $state(false);
  let playbackError = $state<string | null>(null);
  let stageCssWidth = $state(0);
  let stageCssHeight = $state(0);
  let scrubberValue = $state(0);
  let lastScrubberValue = 0;
  let lastScrubberSyncMs = 0;

  function resolveActiveTrimPreview(): { index: number; item: NleTimelineItem; sourceTime: number } | null {
    const preview = store?.activeTrimPreview;
    if (!store || !preview) return null;
    const index = store.clips.findIndex((c) => c.uid === preview.uid);
    if (index < 0) return null;
    const item = store.clips[index];
    if (!item || item.clip.missing) return null;
    const maxDur = Number.isFinite(item.clip.duration) && item.clip.duration > 0 ? item.clip.duration : 0;
    const sourceTime = Math.max(0, Math.min(maxDur, Number.isFinite(preview.sourceTime) ? preview.sourceTime : 0));
    return { index, item, sourceTime };
  }

  const trimPreviewState = $derived.by(() => resolveActiveTrimPreview());

  const resolved: ResolvedReelState = $derived(
    store
      ? resolveReelTime(store.layout, store.reelTime)
      : { primarySegment: null, primaryClipTime: 0, activeTransition: null }
  );

  const outgoingClip = $derived<NleTimelineItem | null>(
    trimPreviewState
      ? trimPreviewState.item
      : store && resolved.primarySegment
        ? store.clips[resolved.primarySegment.index] ?? null
        : null
  );

  const incomingClip = $derived<NleTimelineItem | null>(
    trimPreviewState
      ? null
      : store && resolved.activeTransition
        ? store.clips[resolved.activeTransition.incomingSegment.index] ?? null
        : null
  );

  const hasActiveTransition = $derived(!trimPreviewState && Boolean(resolved.activeTransition));

  const activeOverlays = $derived.by(() => {
    if (!store) return [];
    const t = store.reelTime;
    return store.overlays.filter((ov) => t >= ov.start_time && t <= ov.end_time);
  });

  const hasActiveOverlays = $derived(activeOverlays.length > 0);

  const stageAspectRatio = $derived.by(() => {
    if (!store) return 16 / 9;
    const dims = store.getEstimatedExportDimensions();
    if (dims.width > 0 && dims.height > 0) {
      return dims.width / dims.height;
    }
    return 16 / 9;
  });

  const stageBackdropColor = $derived.by(() => {
    if (trimPreviewState) return '#000000';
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
    const sar = item.clip.sample_aspect_ratio;
    const pixelAspect = sar && sar[0] > 0 && sar[1] > 0
      ? quarterTurn ? sar[1] / sar[0] : sar[0] / sar[1]
      : 1;
    const dar = cw / ch * pixelAspect;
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
    const left = (g.rw / 2 - g.x) / g.cw * 100;
    const top = (g.rh / 2 - g.y) / g.ch * 100;
    const isIdentity =
      g.rotation === 0 &&
      !item.flip_h &&
      !item.flip_v &&
      !item.crop &&
      Math.abs(width - 100) < 0.01 &&
      Math.abs(height - 100) < 0.01 &&
      Math.abs(left - 50) < 0.01 &&
      Math.abs(top - 50) < 0.01;
    if (isIdentity) {
      return 'inset: 0; width: 100%; height: 100%;';
    }
    return `width: ${width}%; height: ${height}%; left: ${left}%; top: ${top}%; transform: translate3d(-50%, -50%, 0) scale(${item.flip_h ? -1 : 1}, ${item.flip_v ? -1 : 1}) rotate(${g.rotation}deg);`;
  }

  function colorStyle(item: NleTimelineItem | null, filterId: string): string {
    return item && !isColorIdentity(item.color) ? `filter: url(#${filterId});` : '';
  }

  const deckTransitionStyles = $derived.by(() => {
    if (trimPreviewState) return IDLE_TRANSITION_STYLES;
    const active = resolved.activeTransition;
    if (!active) return IDLE_TRANSITION_STYLES;
    const dims = store?.getEstimatedExportDimensions() ?? { width: 1920, height: 1080 };
    return transitionPreviewStyles(active.transition.kind, active.progress, dims.width, dims.height);
  });

  export function unlockAudio() {
    if (audioCtx || needsWebAudioGraph) {
      ensureAudioGraph();
    }
  }

  function ensureAudioGraph() {
    if (audioCtx) {
      if (audioCtx.state === 'suspended') {
        audioCtx.resume().catch(() => {});
      }
      return;
    }
    const Ctor = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return;
    try {
      audioCtx = new Ctor({ latencyHint: 'playback' });
    } catch {
      audioCtx = new Ctor();
    }
    mainBusGain = audioCtx.createGain();
    mainAnalyser = audioCtx.createAnalyser();
    mainAnalyser.fftSize = 1024;
    analyserBuf = new Float32Array(new ArrayBuffer(mainAnalyser.fftSize * 4));
    mainBusGain.connect(mainAnalyser);
    mainAnalyser.connect(audioCtx.destination);
  }

  function disconnectMediaAudio(el: HTMLMediaElement) {
    const chain = mediaAudioNodes.get(el);
    if (!chain) return;
    try {
      chain.source.disconnect();
    } catch {}
    try {
      chain.gain.disconnect();
    } catch {}
    mediaAudioNodes.delete(el);
    const st = mediaSyncStates.get(el);
    if (st) st.lastGain = null;
  }

  function getOrAttachGain(el: HTMLMediaElement, routeToMainBus: boolean, required: boolean): GainNode | null {
    const existing = mediaAudioNodes.get(el);
    if (existing) return existing.gain;
    if (!required) return null;
    if (!audioCtx || !mainBusGain) {
      ensureAudioGraph();
    }
    if (!audioCtx || !mainBusGain) return null;
    try {
      const source = audioCtx.createMediaElementSource(el);
      const gain = audioCtx.createGain();
      source.connect(gain);
      gain.connect(routeToMainBus ? mainBusGain : audioCtx.destination);
      mediaAudioNodes.set(el, { source, gain });
      getSyncState(el).lastGain = null;
      if (el.muted) el.muted = false;
      if (Math.abs(el.volume - 1) > 1e-4) el.volume = 1;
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
    normalMediaGains.set(el, { gain, mainBus: routeToMainBus });
    applyMediaVolume(el, gain, routeToMainBus);
  }

  function applyMediaVolume(el: HTMLMediaElement, gain: number, routeToMainBus: boolean) {
    const safe = muteForVoiceover ? 0 : Math.max(0, Math.min(2, Number.isFinite(gain) ? gain : 0));
    const needsNode = !muteForVoiceover && (safe > 1 + 1e-4 || (routeToMainBus && hasActiveDucking));
    const node = getOrAttachGain(el, routeToMainBus, needsNode);
    const st = getSyncState(el);
    if (node) {
      if (el.muted) el.muted = false;
      if (Math.abs(el.volume - 1) > 1e-4) el.volume = 1;
      if (st.lastGain === null) {
        if (audioCtx) {
          node.gain.setValueAtTime(safe, audioCtx.currentTime);
        } else {
          node.gain.value = safe;
        }
        st.lastGain = safe;
      } else if (Math.abs(st.lastGain - safe) > 1e-4) {
        if (audioCtx) {
          const tau = muteForVoiceover ? 0.005 : 0.01;
          node.gain.setTargetAtTime(safe, audioCtx.currentTime, tau);
        } else {
          node.gain.value = safe;
        }
        st.lastGain = safe;
      }
    } else {
      const shouldMute = safe <= 1e-4;
      const targetVol = Math.min(1, safe);
      if (el.muted !== shouldMute) el.muted = shouldMute;
      if (!shouldMute && Math.abs(el.volume - targetVol) > 1e-4) el.volume = targetVol;
      st.lastGain = null;
    }
  }

  // Apply monitor changes immediately, pausing inactive tracks before restoring
  // gain/mute so Stop/Discard never leaks an unmuted frame before the next rAF.
  $effect(() => {
    const muted = muteForVoiceover;
    const playing = Boolean(store?.isPlaying);
    const needGraph = needsWebAudioGraph;
    if (!muted && playing && (audioCtx || needGraph)) ensureAudioGraph();
    for (const el of [deckA, deckB, ...Object.values(audioEls)]) {
      if (!el) continue;
      if (!playing && !el.paused) safePause(el, 1);
      const normal = normalMediaGains.get(el);
      if (muted) {
        applyMediaVolume(el, 0, normal?.mainBus ?? el instanceof HTMLVideoElement);
        if (el instanceof HTMLAudioElement) safePause(el, 1);
      } else if (normal) {
        applyMediaVolume(el, normal.gain, normal.mainBus);
      }
    }
  });

  function clampMediaSeekTarget(el: HTMLMediaElement, targetTime: number): number {
    const safe = Number.isFinite(targetTime) ? Math.max(0, targetTime) : 0;
    return Number.isFinite(el.duration) && el.duration > 0 ? Math.min(el.duration, safe) : safe;
  }

  function safeSeek(
    el: HTMLMediaElement,
    targetTime: number,
    nowMs: number,
    dedupTolerance = 0.02,
    force = false
  ): boolean {
    const clamped = clampMediaSeekTarget(el, targetTime);
    const st = getSyncState(el);
    if (!force && st.lastSeekTarget !== null && Math.abs(st.lastSeekTarget - clamped) <= dedupTolerance) {
      if (el.seeking || el.paused) return false;
    }
    try {
      el.currentTime = clamped;
      st.lastSeekAtMs = nowMs;
      st.lastSeekTarget = clamped;
      return true;
    } catch {
      return false;
    }
  }

  function safePlay(el: HTMLMediaElement, nowMs: number) {
    const st = getSyncState(el);
    if (!el.paused) {
      st.playPending = false;
      if (st.playStartedAtMs === 0) st.playStartedAtMs = nowMs;
      return;
    }
    if (st.playPending) return;
    st.playPending = true;
    st.playStartedAtMs = nowMs;
    st.lastSeekTarget = null;
    const p = el.play();
    if (p && typeof p.then === 'function') {
      p.then(() => {
        st.playPending = false;
      }).catch(() => {
        st.playPending = false;
      });
    } else {
      st.playPending = false;
    }
  }

  function safePause(el: HTMLMediaElement, resetRate = 1) {
    const st = getSyncState(el);
    st.playPending = false;
    st.playStartedAtMs = 0;
    if (!el.paused) {
      el.pause();
    }
    const clampedRate = Math.max(0.25, Math.min(4, Number.isFinite(resetRate) ? resetRate : 1));
    if (Math.abs(el.playbackRate - clampedRate) > 0.005) {
      el.playbackRate = clampedRate;
    }
  }

  function syncVideoElement(
    el: HTMLVideoElement | undefined,
    src: string,
    targetTime: number,
    speed: number,
    shouldPlay: boolean,
    nowMs: number,
    options?: {
      pausedTolerance?: number;
      hardSeekTolerance?: number;
      seekCooldownMs?: number;
      playGraceMs?: number;
      recording?: boolean;
      skipDriftCorrection?: boolean;
    }
  ) {
    if (!el || !src) return;
    const baseRate = Math.max(0.25, Math.min(4, Number.isFinite(speed) ? speed : 1));
    const st = getSyncState(el);
    if (el.currentSrc !== src) {
      st.lastSeekTarget = null;
      safePause(el, baseRate);
      return;
    }
    const pausedTol = options?.pausedTolerance ?? VIDEO_PAUSED_TOLERANCE;
    const hardSeekTol = (options?.hardSeekTolerance ?? VIDEO_HARD_SEEK_TOLERANCE) * Math.max(1, baseRate);
    const seekCooldown = options?.seekCooldownMs ?? VIDEO_SEEK_COOLDOWN_MS;
    const playGrace = options?.playGraceMs ?? VIDEO_PLAY_GRACE_MS;

    if (!shouldPlay) {
      safePause(el, baseRate);
      if (el.readyState >= 1) {
        const clampedTarget = clampMediaSeekTarget(el, targetTime);
        if (Math.abs((el.currentTime || 0) - clampedTarget) > pausedTol) {
          safeSeek(el, clampedTarget, nowMs, pausedTol);
        }
      }
      return;
    }

    safePlay(el, nowMs);
    if (el.readyState < 1) return;

    // Keep playbackRate pinned to baseRate: mutating playbackRate on WebKitGTK/GStreamer
    // triggers a flushing seek (GST_SEEK_FLAG_FLUSH) that drops/flashes frames.
    if (Math.abs(el.playbackRate - baseRate) > 0.005) {
      el.playbackRate = baseRate;
    }

    if (options?.skipDriftCorrection) {
      return;
    }

    const clampedTarget = clampMediaSeekTarget(el, targetTime);
    const drift = clampedTarget - (el.currentTime || 0);
    const absDrift = Math.abs(drift);
    const inGrace = st.playStartedAtMs > 0 && nowMs - st.playStartedAtMs < playGrace;
    const cooldownOk = nowMs - st.lastSeekAtMs >= seekCooldown;

    if (!el.seeking && !inGrace && cooldownOk && absDrift > hardSeekTol) {
      safeSeek(el, clampedTarget, nowMs, 0.02, true);
    }
  }

  function resolveCandidateStepTime(currentTime: number, dt: number, shuttleRate: number): number {
    if (!store) return currentTime;
    const raw = Math.max(0, Math.min(store.totalDuration, currentTime + dt * shuttleRate));
    if (shuttleRate <= 0) return raw;
    let clamped = raw;
    for (const seg of store.layout.segments) {
      if (seg.missing) continue;
      if (seg.startTime > currentTime + 1e-6 && seg.startTime < clamped) {
        clamped = seg.startTime;
      }
    }
    for (const tr of store.layout.transitions) {
      if (tr.kind === 'cut' || tr.duration <= 0) continue;
      if (tr.startTime > currentTime + 1e-6 && tr.startTime < clamped) {
        clamped = tr.startTime;
      }
      if (tr.endTime > currentTime + 1e-6 && tr.endTime < clamped) {
        clamped = tr.endTime;
      }
    }
    return clamped;
  }

  function playbackReadyAt(time: number, dt: number): boolean {
    if (!store) return false;
    const state = resolveReelTime(store.layout, time);
    const needed = state.activeTransition
      ? [
          [state.activeTransition.outgoingSegment, state.activeTransition.outgoingClipTime] as const,
          [state.activeTransition.incomingSegment, state.activeTransition.incomingClipTime] as const,
        ]
      : state.primarySegment ? [[state.primarySegment, state.primaryClipTime] as const] : [];
    const absShuttle = Math.max(0.25, Math.abs(store.shuttleRate));
    const candidateDecks: Array<{ el: HTMLVideoElement | undefined; assignedSrc: string }> =
      primaryDeckIsB
        ? [
            { el: deckB, assignedSrc: deckBSrc },
            { el: deckA, assignedSrc: deckASrc },
          ]
        : [
            { el: deckA, assignedSrc: deckASrc },
            { el: deckB, assignedSrc: deckBSrc },
          ];
    // Gate initial preroll on active video decks only; secondary audio tracks
    // synchronize smoothly without ever pausing or blocking video playback.
    for (const [segment, clipTime] of needed) {
      const clip = store.clips[segment.index];
      if (!clip || clip.clip.missing) continue;
      const effRate = Math.max(1, segment.speed * absShuttle);
      const videoTol = Math.max(0.25, 0.25 * effRate, dt * effRate + 0.15);
      const index = candidateDecks.findIndex(({ el, assignedSrc }) =>
        Boolean(assignedSrc) &&
        assignedSrc === clip.clip.stream_url &&
        Boolean(el) &&
        el!.currentSrc === clip.clip.stream_url &&
        el!.readyState >= 2 &&
        !el!.seeking &&
        Math.abs(el!.currentTime - clipTime) <= videoTol
      );
      if (index < 0) return false;
      candidateDecks.splice(index, 1);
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
          img.onload = () => {
            imageLoadVersion += 1;
          };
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
        disconnectMediaAudio(el);
        retainedAudioEls.delete(uid);
      }
    }
    for (const uid of [...lastAudioParams.keys()]) {
      if (!activeIds.has(uid)) {
        lastAudioParams.delete(uid);
        pendingAudioReseek.delete(uid);
      }
    }
    for (const uid of activeIds) {
      const el = audioEls[uid];
      if (el) retainedAudioEls.set(uid, el);
    }
  });

  // Disconnect deckA/deckB Web Audio chains whenever their `<video>` elements unmount or swap.
  $effect(() => {
    const current = deckA ?? null;
    if (retainedDeckA && retainedDeckA !== current) {
      retainedDeckA.pause();
      disconnectMediaAudio(retainedDeckA);
    }
    retainedDeckA = current;
  });

  $effect(() => {
    const current = deckB ?? null;
    if (retainedDeckB && retainedDeckB !== current) {
      retainedDeckB.pause();
      disconnectMediaAudio(retainedDeckB);
    }
    retainedDeckB = current;
  });

  // Clearing deckA's `src` attribute alone leaves `currentSrc`/`readyState` stale;
  // call `removeAttribute('src'); load()` to fully reset the standby element.
  $effect(() => {
    const el = deckA;
    if (!el || deckASrc) return;
    if (el.hasAttribute('src') || el.currentSrc) {
      el.pause();
      el.removeAttribute('src');
      el.load();
    }
  });

  // Track stage CSS dimensions so the overlay canvas renders at display resolution
  // (instead of allocating a 1920x1080 backing store over a smaller preview) and
  // `blurStyle` stays pixel-accurate without `container-type: size` on `.stage-frame`.
  $effect(() => {
    const el = stageFrameEl;
    if (!el) return;
    const update = () => {
      const w = Math.round(el.clientWidth);
      const h = Math.round(el.clientHeight);
      if (w !== stageCssWidth) stageCssWidth = w;
      if (h !== stageCssHeight) stageCssHeight = h;
    };
    update();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  });

  // Throttle scrubber range-input updates during playback (~15–20 Hz) to avoid 60 Hz
  // native range repaints inside `.workspace-col`; always stay immediate when paused/scrubbing.
  $effect(() => {
    const t = store?.reelTime ?? 0;
    const playing = Boolean(store?.isPlaying);
    const total = store?.totalDuration ?? 0;
    const now = performance.now();
    const delta = Math.abs(t - lastScrubberValue);
    const elapsed = now - lastScrubberSyncMs;
    if (
      !playing ||
      t <= 0.001 ||
      (total > 0 && t >= total - 0.01) ||
      delta >= 0.35 ||
      (delta >= 0.05 && elapsed >= 55)
    ) {
      lastScrubberValue = t;
      scrubberValue = t;
      lastScrubberSyncMs = now;
    }
  });

  function drawOverlaysCanvas() {
    if (!store || !overlayCanvas) {
      canvasHasContent = false;
      lastOverlayRenderKey = '';
      return;
    }
    const visibleOverlays = activeOverlays;
    if (visibleOverlays.length === 0) {
      if (canvasHasContent) {
        const ctx = overlayCanvas.getContext('2d');
        if (ctx) {
          ctx.setTransform(1, 0, 0, 1, 0, 0);
          ctx.clearRect(0, 0, overlayCanvas.width, overlayCanvas.height);
        }
        canvasHasContent = false;
        lastOverlayRenderKey = '';
      }
      return;
    }

    const dims = store.getEstimatedExportDimensions();
    const targetW = Math.max(16, Math.round(dims.width));
    const targetH = Math.max(16, Math.round(dims.height));
    const dpr =
      typeof window !== 'undefined' && Number.isFinite(window.devicePixelRatio)
        ? Math.max(1, Math.min(2, window.devicePixelRatio))
        : 1;
    const cssW = stageCssWidth || stageFrameEl?.clientWidth || 0;
    const cssH = stageCssHeight || stageFrameEl?.clientHeight || 0;

    let w: number;
    let h: number;
    if (cssW > 0 && cssH > 0) {
      const desiredW = Math.max(16, Math.round(cssW * dpr));
      const previewScale = Math.min(1, desiredW / targetW, 1920 / Math.max(targetW, targetH));
      w = Math.max(16, Math.round(targetW * previewScale));
      h = Math.max(16, Math.round(targetH * previewScale));
    } else {
      const maxPreviewEdge = 1280;
      const maxDim = Math.max(targetW, targetH);
      const previewScale = maxDim > maxPreviewEdge ? maxPreviewEdge / maxDim : 1;
      w = Math.max(16, Math.round(targetW * previewScale));
      h = Math.max(16, Math.round(targetH * previewScale));
    }

    // Skip redundant canvas redraws while visible overlays and backing size are unchanged
    const renderKey = `${w}x${h}|${targetW}x${targetH}|${imageLoadVersion}|` + visibleOverlays.map((ov) => {
      const imgReady = ov.kind === 'image' && ov.image_asset?.stream_url
        ? Boolean(loadedImages.get(ov.image_asset.stream_url)?.complete)
        : false;
      return `${ov.id}:${ov.kind}:${ov.x}:${ov.y}:${ov.width}:${ov.height}:${ov.opacity}:${ov.text}:${ov.subtitle}:${ov.font_family}:${ov.font_size}:${ov.color}:${ov.background_color}:${ov.accent_color}:${ov.text_align}:${ov.home_team}:${ov.away_team}:${ov.home_score}:${ov.away_score}:${ov.period_label}:${ov.image_path ?? ''}:${ov.image_asset?.missing ? 1 : 0}:${imgReady ? 1 : 0}`;
    }).join(';');
    if (canvasHasContent && renderKey === lastOverlayRenderKey) {
      return;
    }

    if (overlayCanvas.width !== w || overlayCanvas.height !== h) {
      overlayCanvas.width = w;
      overlayCanvas.height = h;
    }
    const ctx = overlayCanvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, w, h);
    // Draw in logical export dimensions scaled onto the display-sized backing store so
    // wrapping, font clamps, and opacity scratch compositing stay parity-locked with exports.
    ctx.setTransform(w / targetW, 0, 0, h / targetH, 0, 0);

    for (const ov of visibleOverlays) {
      const img =
        ov.kind === 'image' && ov.image_asset?.stream_url
          ? loadedImages.get(ov.image_asset.stream_url) ?? null
          : null;
      renderOverlayToContext(ctx, ov, targetW, targetH, { applyOpacity: true, loadedImage: img });
    }
    canvasHasContent = true;
    lastOverlayRenderKey = renderKey;
  }

  // Single reactive canvas draw path (only redraws when visible overlays or stage size change)
  $effect(() => {
    if (!store) return;
    void overlayCanvas;
    void activeOverlays;
    void stageAspectRatio;
    void stageCssWidth;
    void stageCssHeight;
    void imageLoadVersion;
    drawOverlaysCanvas();
  });

  // Main unified rAF playback & sync loop
  onMount(() => {
    let rafId = 0;
    let lastTs = performance.now();
    let primaryUid: string | null = null;
    let playbackEngaged = false;
    let prerollStartedAtMs = 0;
    let lastTickReelTime = -1;
    let lastDeckClockKey: string | null = null;
    let lastDeckClockTime = -1;
    let lastDeckAdvanceAtMs = 0;

    const resetDeckClockTracker = () => {
      lastDeckClockKey = null;
      lastDeckClockTime = -1;
      lastDeckAdvanceAtMs = 0;
    };

    const tick = (now: number) => {
      const dt = Math.min(0.1, Math.max(0.001, (now - lastTs) / 1000));
      lastTs = now;

      if (store) {
        const trimPreview = resolveActiveTrimPreview();
        if (trimPreview) {
          playbackEngaged = false;
          prerollStartedAtMs = 0;
          resetDeckClockTracker();
          const targetASrc = trimPreview.item.clip.stream_url;
          const standbySrc = primaryDeckIsB ? deckASrc : deckBSrc;
          if (primaryUid !== trimPreview.item.uid) {
            if (primaryUid !== null && targetASrc && standbySrc === targetASrc) {
              primaryDeckIsB = !primaryDeckIsB;
            }
            primaryUid = trimPreview.item.uid;
          }
          const primaryDeck = primaryDeckIsB ? deckB : deckA;
          const incomingDeck = primaryDeckIsB ? deckA : deckB;
          const primaryBackground = primaryDeckIsB ? bgB : bgA;
          const incomingBackground = primaryDeckIsB ? bgA : bgB;

          if (primaryDeckIsB) {
            if (deckBSrc !== targetASrc) deckBSrc = targetASrc;
            if (deckASrc !== '') deckASrc = '';
          } else {
            if (deckASrc !== targetASrc) deckASrc = targetASrc;
            if (deckBSrc !== '') deckBSrc = '';
          }

          syncVideoElement(
            primaryDeck,
            targetASrc,
            trimPreview.sourceTime,
            trimPreview.item.speed,
            false,
            now,
            { pausedTolerance: 0.008 }
          );
          if (primaryBackground && store.framingMode === 'blur_fill') {
            syncVideoElement(
              primaryBackground,
              targetASrc,
              trimPreview.sourceTime,
              trimPreview.item.speed,
              false,
              now,
              { pausedTolerance: 0.008 }
            );
          }
          if (incomingDeck) safePause(incomingDeck, 1);
          if (incomingBackground) safePause(incomingBackground, 1);
          duckEnvelope = 1.0;
          for (const a of store.audioClips) {
            const el = audioEls[a.uid];
            if (el) safePause(el, 1);
          }
        } else {
          const recording = store.voiceoverState === 'recording';
          const externalJump =
            lastTickReelTime >= 0 && Math.abs(store.reelTime - lastTickReelTime) > 0.25;

          if (!store.isPlaying || recording || store.shuttleRate <= 0 || externalJump) {
            playbackEngaged = false;
            prerollStartedAtMs = 0;
            resetDeckClockTracker();
          }

          const rawNextTime = store.reelTime + dt * store.shuttleRate;
          const candidateTime = resolveCandidateStepTime(store.reelTime, dt, store.shuttleRate);

          let playbackReady = true;
          let playbackJustEngaged = false;
          if (!recording && store.isPlaying && store.shuttleRate > 0) {
            if (!playbackEngaged) {
              if (prerollStartedAtMs === 0) prerollStartedAtMs = now;
              const readyNow =
                playbackReadyAt(store.reelTime, dt) ||
                now - prerollStartedAtMs >= PREROLL_MAX_WAIT_MS;
              if (readyNow) {
                playbackEngaged = true;
                playbackJustEngaged = true;
                prerollStartedAtMs = 0;
                resetDeckClockTracker();
              } else {
                playbackReady = false;
              }
            }
          }

          let usedPrimaryDeckClock = false;

          if (recording) {
            const targetTime = store.voiceoverStartTime + store.getVoiceoverCaptureElapsed(now);
            store.shuttleRate = 1;
            store.reelTime = Math.min(store.totalDuration, targetTime);
            store.isPlaying = store.clips.length > 0 && targetTime < store.totalDuration;
          } else if (store.isPlaying && playbackReady && store.totalDuration > 0) {
            if (store.shuttleRate > 0) {
              const prevState = resolveReelTime(store.layout, store.reelTime);
              const prevSeg = prevState.primarySegment;
              const prevItem = prevSeg ? store.clips[prevSeg.index] ?? null : null;
              const activeDeck = primaryDeckIsB ? deckB : deckA;
              const desiredRate = prevItem ? prevItem.speed * store.shuttleRate : 1;
              const rateInRange = desiredRate >= 0.25 && desiredRate <= 4;

              // Master-clock reelTime from primaryDeck.currentTime during steady single-segment playback
              // so WebKitGTK/GStreamer preroll & hardware audio clock never fight wall-clock dt.
              if (
                prevSeg &&
                prevItem &&
                !prevItem.clip.missing &&
                !prevState.activeTransition &&
                rateInRange &&
                activeDeck &&
                activeDeck.currentSrc === prevItem.clip.stream_url &&
                activeDeck.readyState >= 2 &&
                !activeDeck.seeking &&
                !activeDeck.ended
              ) {
                const st = getSyncState(activeDeck);
                const deckTime = activeDeck.currentTime;
                const deckReelTime =
                  prevSeg.startTime + (deckTime - prevSeg.trimStart) / prevSeg.speed;
                const inGrace =
                  st.playStartedAtMs > 0 && now - st.playStartedAtMs < VIDEO_PLAY_GRACE_MS;

                if (!activeDeck.paused && Math.abs(deckReelTime - store.reelTime) <= 0.5) {
                  const clockKey = `${prevSeg.uid}|${primaryDeckIsB ? 'B' : 'A'}`;
                  if (lastDeckClockKey !== clockKey || lastDeckAdvanceAtMs === 0) {
                    lastDeckClockKey = clockKey;
                    lastDeckClockTime = deckTime;
                    lastDeckAdvanceAtMs = now;
                  } else if (deckTime > lastDeckClockTime + 1e-4) {
                    lastDeckClockTime = deckTime;
                    lastDeckAdvanceAtMs = now;
                  }

                  const deckStalled = !inGrace && now - lastDeckAdvanceAtMs > DECK_STALL_TIMEOUT_MS;

                  if (deckReelTime >= prevSeg.endTime - 0.002) {
                    if (prevSeg.endTime >= store.totalDuration - 0.002) {
                      store.reelTime = store.totalDuration;
                      store.isPlaying = false;
                      store.shuttleRate = 1;
                    } else {
                      store.reelTime = Math.min(store.totalDuration, prevSeg.endTime);
                    }
                    usedPrimaryDeckClock = true;
                  } else if (!deckStalled) {
                    // Hold reelTime monotonically against primaryDeck between video frames
                    // (e.g. 30fps video on 60Hz/120Hz displays) unless the deck genuinely stalls.
                    const monotonic = Math.min(store.totalDuration, Math.max(store.reelTime, deckReelTime));
                    if (monotonic > store.reelTime + 1e-5) {
                      store.reelTime = monotonic;
                    }
                    usedPrimaryDeckClock = true;
                  }
                } else {
                  resetDeckClockTracker();
                  if (inGrace || st.playPending || playbackJustEngaged) {
                    usedPrimaryDeckClock = true;
                  }
                }
              } else {
                resetDeckClockTracker();
              }

              if (!usedPrimaryDeckClock) {
                if (candidateTime >= store.totalDuration) {
                  store.reelTime = store.totalDuration;
                  store.isPlaying = false;
                  store.shuttleRate = 1;
                } else {
                  store.reelTime = candidateTime;
                }
              }
            } else if (rawNextTime <= 0 && store.shuttleRate < 0) {
              store.reelTime = 0;
              store.isPlaying = false;
              store.shuttleRate = 1;
            } else {
              store.reelTime = rawNextTime;
            }
          }

          lastTickReelTime = store.reelTime;

          const state = resolveReelTime(store.layout, store.reelTime);
          const outSeg = state.primarySegment;
          const outItem = outSeg ? store.clips[outSeg.index] ?? null : null;
          const tr = state.activeTransition;
          const inSeg = tr ? tr.incomingSegment : null;
          const inItem = inSeg ? store.clips[inSeg.index] ?? null : null;

          // Preload next non-missing clip on standby deck within 0.6s of boundary so transitions are glitch-free
          let nextPreloadItem: NleTimelineItem | null = null;
          let nextPreloadTime = 0;
          if (!inItem && outSeg) {
            for (let idx = outSeg.index + 1; idx < store.clips.length; idx++) {
              const candidate = store.clips[idx];
              const nextSegment = store.layout.segments[idx];
              if (!candidate || candidate.clip.missing || !nextSegment) continue;
              if (nextSegment.startTime - store.reelTime <= 0.6) {
                nextPreloadItem = candidate;
                nextPreloadTime = candidate.trim_start;
              }
              break;
            }
          }

          const targetASrc = outItem && !outItem.clip.missing ? outItem.clip.stream_url : '';
          const standbySrc = primaryDeckIsB ? deckASrc : deckBSrc;
          if (outSeg && primaryUid !== outSeg.uid) {
            resetDeckClockTracker();
            if (primaryUid !== null && targetASrc && standbySrc === targetASrc) {
              primaryDeckIsB = !primaryDeckIsB;
            } else if (!recording && store.isPlaying) {
              // Switched to an unpreloaded clip — briefly wait for initial ready frame
              playbackEngaged = false;
              prerollStartedAtMs = now;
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

          const forwardPlay = store.isPlaying && playbackReady && store.shuttleRate > 0;
          const absShuttle = Math.max(0.25, Math.abs(store.shuttleRate));

          if (outItem && outSeg && !outItem.clip.missing) {
            syncVideoElement(
              primaryDeck,
              targetASrc,
              state.primaryClipTime,
              outItem.speed * absShuttle,
              forwardPlay,
              now,
              {
                pausedTolerance: VIDEO_PAUSED_TOLERANCE,
                hardSeekTolerance: recording
                  ? VIDEO_RECORDING_HARD_SEEK_TOLERANCE
                  : VIDEO_HARD_SEEK_TOLERANCE,
                seekCooldownMs: recording ? VIDEO_RECORDING_SEEK_COOLDOWN_MS : VIDEO_SEEK_COOLDOWN_MS,
                playGraceMs: recording ? VIDEO_RECORDING_PLAY_GRACE_MS : VIDEO_PLAY_GRACE_MS,
                recording,
                skipDriftCorrection: usedPrimaryDeckClock && !recording && !tr,
              }
            );
            if (primaryBackground && store.framingMode === 'blur_fill') {
              syncVideoElement(
                primaryBackground,
                targetASrc,
                state.primaryClipTime,
                outItem.speed * absShuttle,
                forwardPlay,
                now,
                {
                  pausedTolerance: VIDEO_PAUSED_TOLERANCE,
                  hardSeekTolerance: recording
                    ? VIDEO_RECORDING_HARD_SEEK_TOLERANCE
                    : VIDEO_HARD_SEEK_TOLERANCE + 0.1,
                  seekCooldownMs: recording ? VIDEO_RECORDING_SEEK_COOLDOWN_MS : VIDEO_SEEK_COOLDOWN_MS,
                  playGraceMs: recording ? VIDEO_RECORDING_PLAY_GRACE_MS : VIDEO_PLAY_GRACE_MS,
                  recording,
                }
              );
            }
            if (primaryDeck) {
              const localOut = Math.max(0, store.reelTime - outSeg.startTime);
              const baseGain = clipGainAtLocalTime(outItem, localOut, outSeg.duration);
              const xfadeMul = tr ? 1 - tr.progress : 1;
              setMediaVolume(primaryDeck, baseGain * xfadeMul, true);
            }
          } else if (primaryDeck) {
            safePause(primaryDeck, 1);
          }

          if (inItem && inSeg && tr && !inItem.clip.missing) {
            syncVideoElement(
              incomingDeck,
              targetBSrc,
              tr.incomingClipTime,
              inItem.speed * absShuttle,
              forwardPlay,
              now,
              {
                pausedTolerance: VIDEO_PAUSED_TOLERANCE,
                hardSeekTolerance: recording
                  ? VIDEO_RECORDING_HARD_SEEK_TOLERANCE
                  : VIDEO_HARD_SEEK_TOLERANCE,
                seekCooldownMs: recording ? VIDEO_RECORDING_SEEK_COOLDOWN_MS : VIDEO_SEEK_COOLDOWN_MS,
                playGraceMs: recording ? VIDEO_RECORDING_PLAY_GRACE_MS : VIDEO_PLAY_GRACE_MS,
                recording,
              }
            );
            if (incomingBackground && store.framingMode === 'blur_fill') {
              syncVideoElement(
                incomingBackground,
                targetBSrc,
                tr.incomingClipTime,
                inItem.speed * absShuttle,
                forwardPlay,
                now,
                {
                  pausedTolerance: VIDEO_PAUSED_TOLERANCE,
                  hardSeekTolerance: recording
                    ? VIDEO_RECORDING_HARD_SEEK_TOLERANCE
                    : VIDEO_HARD_SEEK_TOLERANCE + 0.1,
                  seekCooldownMs: recording ? VIDEO_RECORDING_SEEK_COOLDOWN_MS : VIDEO_SEEK_COOLDOWN_MS,
                  playGraceMs: recording ? VIDEO_RECORDING_PLAY_GRACE_MS : VIDEO_PLAY_GRACE_MS,
                  recording,
                }
              );
            }
            if (incomingDeck) {
              const localIn = Math.max(0, store.reelTime - inSeg.startTime);
              const baseGain = clipGainAtLocalTime(inItem, localIn, inSeg.duration);
              setMediaVolume(incomingDeck, baseGain * tr.progress, true);
            }
          } else if (nextPreloadItem && incomingDeck) {
            syncVideoElement(incomingDeck, targetBSrc, nextPreloadTime, nextPreloadItem.speed, false, now, {
              pausedTolerance: 0.05,
            });
            setMediaVolume(incomingDeck, 0, true);
            if (incomingBackground) {
              syncVideoElement(
                incomingBackground,
                targetBSrc,
                nextPreloadTime,
                nextPreloadItem.speed,
                false,
                now,
                { pausedTolerance: 0.05 }
              );
            }
          } else {
            if (incomingDeck) safePause(incomingDeck, 1);
            if (incomingBackground) safePause(incomingBackground, 1);
          }

          // Compute signal-dependent RMS envelope on main-video bus matching FFmpeg `sidechaincompress` (`2A`)
          if (mainAnalyser && analyserBuf && forwardPlay && hasActiveDucking) {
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

          // Synchronize external A1/A2 `<audio>` tracks with fades, ducking, and smooth rate/drift catch-up (`GE8`)
          const audioHardSeekTol =
            (recording ? VIDEO_RECORDING_HARD_SEEK_TOLERANCE : AUDIO_HARD_SEEK_TOLERANCE) *
            Math.max(1, absShuttle);
          const audioSeekCooldown = recording ? VIDEO_RECORDING_SEEK_COOLDOWN_MS : AUDIO_SEEK_COOLDOWN_MS;
          const audioPlayGrace = recording ? VIDEO_RECORDING_PLAY_GRACE_MS : AUDIO_PLAY_GRACE_MS;

          for (const a of store.audioClips) {
            const el = audioEls[a.uid];
            const prevParams = lastAudioParams.get(a.uid);
            if (
              prevParams &&
              (prevParams.trimStart !== a.trim_start || prevParams.timelineOffset !== a.timeline_offset)
            ) {
              pendingAudioReseek.add(a.uid);
            }
            lastAudioParams.set(a.uid, { trimStart: a.trim_start, timelineOffset: a.timeline_offset });
            if (!el || a.audio.missing) continue;
            if (muteForVoiceover) {
              setMediaVolume(el, a.muted ? 0 : a.volume, false);
              safePause(el, 1);
              continue;
            }
            const segDur = Math.max(0, a.trim_end - a.trim_start);
            const segEnd = a.timeline_offset + segDur;
            const inWindow = store.reelTime >= a.timeline_offset && store.reelTime < segEnd;
            const approachingWindow =
              store.reelTime < a.timeline_offset && a.timeline_offset - store.reelTime <= 0.6;
            const baseAudioRate = Math.max(0.25, Math.min(4, absShuttle));

            if (!inWindow || !forwardPlay || a.muted || a.volume <= 1e-4) {
              safePause(el, 1);
              if ((inWindow || approachingWindow) && el.readyState >= 1) {
                const target = clampMediaSeekTarget(
                  el,
                  a.trim_start + Math.max(0, store.reelTime - a.timeline_offset)
                );
                const forceReseek = pendingAudioReseek.has(a.uid);
                if (forceReseek || Math.abs((el.currentTime || 0) - target) > AUDIO_PAUSED_TOLERANCE) {
                  if (safeSeek(el, target, now, AUDIO_PAUSED_TOLERANCE, forceReseek)) {
                    pendingAudioReseek.delete(a.uid);
                  }
                }
              }
              continue;
            }

            const local = store.reelTime - a.timeline_offset;
            const targetTime = clampMediaSeekTarget(el, a.trim_start + local);
            const forceReseek = pendingAudioReseek.has(a.uid);
            const st = getSyncState(el);

            let gain = a.volume;
            const [fi, fo] = audioFades(a.fade_in, a.fade_out, segDur);
            if (fi > 1e-4 && local < fi) gain *= local / fi;
            if (fo > 1e-4 && local > segDur - fo) gain *= Math.max(0, (segDur - local) / fo);
            if (a.duck_under_video) gain *= duckEnvelope;
            setMediaVolume(el, gain, false);

            if (el.readyState >= 1) {
              const needsInitialSeek =
                el.paused &&
                !el.seeking &&
                Math.abs((el.currentTime || 0) - targetTime) > AUDIO_INITIAL_SEEK_TOLERANCE;
              if (forceReseek || needsInitialSeek) {
                if (safeSeek(el, targetTime, now, AUDIO_PAUSED_TOLERANCE, true)) {
                  if (forceReseek) pendingAudioReseek.delete(a.uid);
                }
              }
              if (Math.abs(el.playbackRate - baseAudioRate) > 0.005) {
                el.playbackRate = baseAudioRate;
              }
              safePlay(el, now);
            } else if (targetTime <= AUDIO_INITIAL_SEEK_TOLERANCE) {
              if (Math.abs(el.playbackRate - baseAudioRate) > 0.005) {
                el.playbackRate = baseAudioRate;
              }
              safePlay(el, now);
            }

            if (el.readyState >= 1 && !el.seeking) {
              const drift = targetTime - (el.currentTime || 0);
              const absDrift = Math.abs(drift);
              const inGrace = st.playStartedAtMs > 0 && now - st.playStartedAtMs < audioPlayGrace;
              const cooldownOk = now - st.lastSeekAtMs >= audioSeekCooldown;

              if (!inGrace && cooldownOk && absDrift > audioHardSeekTol) {
                safeSeek(el, targetTime, now, 0.02, true);
              }
            }
          }
        }
      }

      rafId = requestAnimationFrame(tick);
    };

    rafId = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(rafId);
      activeStageDragCleanup?.();
      for (const el of [deckA, deckB, bgA, bgB, ...Object.values(audioEls)]) {
        if (el) {
          el.pause();
          disconnectMediaAudio(el);
        }
      }
      if (retainedDeckA) {
        retainedDeckA.pause();
        disconnectMediaAudio(retainedDeckA);
        retainedDeckA = null;
      }
      if (retainedDeckB) {
        retainedDeckB.pause();
        disconnectMediaAudio(retainedDeckB);
        retainedDeckB = null;
      }
      if (audioCtx) {
        audioCtx.close().catch(() => {});
        audioCtx = null;
      }
    };
  });

  function togglePlay() {
    if (disabled || !store || store.clips.length === 0) return;
    if (!muteForVoiceover && (audioCtx || needsWebAudioGraph)) {
      ensureAudioGraph();
    }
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
    if (disabled || !store || store.layout.segments.length === 0) return;
    const curIdx = resolved.primarySegment?.index ?? 0;
    const target = store.layout.segments[curIdx + dir];
    if (target) {
      store.reelTime = target.startTime;
      store.selection = { kind: 'clip', uid: target.uid };
    }
  }

  let activeStageDragCleanup: (() => void) | null = null;

  $effect(() => {
    if (disabled) {
      activeStageDragCleanup?.();
    }
  });

  // Interactive drag / resize for selected overlay on the stage
  function startStageOverlayDrag(mode: 'move' | 'resize', e: PointerEvent) {
    if (disabled || !store || !store.selectedOverlay || !stageFrameEl || e.button !== 0 || store.isPointerDragging) return;
    e.preventDefault();
    e.stopPropagation();
    const ov = store.selectedOverlay;
    const el = e.currentTarget as HTMLElement;
    const pointerId = e.pointerId;
    try {
      el.setPointerCapture(pointerId);
    } catch {}
    store.setPointerDragging(true);

    const rect = stageFrameEl.getBoundingClientRect();
    const startX = e.clientX;
    const startY = e.clientY;
    const init = { x: ov.x, y: ov.y, width: ov.width, height: ov.height };
    let began = false;
    let finished = false;

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      const dx = (ev.clientX - startX) / Math.max(1, rect.width);
      const dy = (ev.clientY - startY) / Math.max(1, rect.height);
      if (mode === 'move') {
        const nextX = Math.max(0, Math.min(1 - init.width, Math.round((init.x + dx) * 1000) / 1000));
        const nextY = Math.max(0, Math.min(1 - init.height, Math.round((init.y + dy) * 1000) / 1000));
        if (!began && nextX === init.x && nextY === init.y) return;
        if (!began) {
          store.beginTransaction();
          began = true;
        }
        store.updateOverlay(ov.id, { x: nextX, y: nextY }, true);
      } else {
        const nextW = Math.max(0.06, Math.min(1 - init.x, Math.round((init.width + dx) * 1000) / 1000));
        const nextH = Math.max(0.04, Math.min(1 - init.y, Math.round((init.height + dy) * 1000) / 1000));
        if (!began && nextW === init.width && nextH === init.height) return;
        if (!began) {
          store.beginTransaction();
          began = true;
        }
        store.updateOverlay(ov.id, { width: nextW, height: nextH }, true);
      }
    };
    const cleanup = () => finish();
    const finish = (ev?: PointerEvent) => {
      if (ev && ev.pointerId !== pointerId) return;
      if (finished) return;
      finished = true;
      if (activeStageDragCleanup === cleanup) {
        activeStageDragCleanup = null;
      }
      if (began) {
        store.commitTransaction();
      }
      store.setPointerDragging(false);
      if (el.hasPointerCapture(pointerId)) {
        try {
          el.releasePointerCapture(pointerId);
        } catch {}
      }
      el.removeEventListener('pointermove', onMove);
      el.removeEventListener('pointerup', finish);
      el.removeEventListener('pointercancel', finish);
      el.removeEventListener('lostpointercapture', finish);
    };
    activeStageDragCleanup = cleanup;
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', finish);
    el.addEventListener('pointercancel', finish);
    el.addEventListener('lostpointercapture', finish);
  }

  const deckAClip = $derived(primaryDeckIsB ? incomingClip : outgoingClip);
  const deckBClip = $derived(primaryDeckIsB ? outgoingClip : incomingClip);
  const outColor = $derived(deckAClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
  const inColor = $derived(deckBClip?.color ?? { brightness: 0, contrast: 1, saturation: 1, gamma: 1 });
  const coverForeground = $derived(store?.framingMode === 'center_crop');
  const blurStyle = $derived.by(() => {
    const dims = store?.getEstimatedExportDimensions() ?? { width: 1920, height: 1080 };
    const sigma = Math.max(4, Math.min(24, Math.min(dims.width, dims.height) * 0.025));
    const refWidth = stageCssWidth > 0 ? stageCssWidth : 640;
    const blurPx = (sigma / Math.max(1, dims.width)) * refWidth;
    return `filter: blur(${blurPx.toFixed(2)}px);`;
  });

  // Keyboard transport starts the same Web Audio graph as the Play button when needed.
  $effect(() => {
    if (store?.isPlaying && !muteForVoiceover && (audioCtx || needsWebAudioGraph)) {
      ensureAudioGraph();
    }
  });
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
      <filter id="xfade-range" color-interpolation-filters="sRGB" x="0%" y="0%" width="100%" height="100%">
        <feComponentTransfer>
          <feFuncR type="linear" slope="1" intercept={deckTransitionStyles.backgroundOffset} />
          <feFuncG type="linear" slope="1" intercept={deckTransitionStyles.backgroundOffset} />
          <feFuncB type="linear" slope="1" intercept={deckTransitionStyles.backgroundOffset} />
        </feComponentTransfer>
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
        <div class="transition-scene" style="background: {stageBackdropColor}; {deckTransitionStyles.backgroundOffset !== 0 ? 'filter: url(#xfade-range);' : ''}">
          <!-- Physical decks exchange roles at boundaries, retaining decoded incoming media. -->
          <div
            class="deck-layer"
            class:incoming={primaryDeckIsB && hasActiveTransition}
            class:standby={primaryDeckIsB && !hasActiveTransition}
            style={primaryDeckIsB ? deckTransitionStyles.inStyle : deckTransitionStyles.outStyle}
          >
            <div class="media-layer" style={colorStyle(deckAClip, 'clip-eq-deckA')}>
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
          </div>

          <div
            class="deck-layer"
            class:incoming={!primaryDeckIsB && hasActiveTransition}
            class:standby={!primaryDeckIsB && !hasActiveTransition}
            style={primaryDeckIsB ? deckTransitionStyles.outStyle : deckTransitionStyles.inStyle}
          >
            <div class="media-layer" style={colorStyle(deckBClip, 'clip-eq-deckB')}>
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
          </div>
        </div>

        <!-- Live WYSIWYG Canvas Overlay Layer (mounted only while an overlay is active) -->
        {#if hasActiveOverlays}
          <canvas bind:this={overlayCanvas} class="overlay-canvas"></canvas>
        {/if}

        <!-- Interactive Drag/Resize Handle for Selected Active Overlay (hidden during playback) -->
        {#if !disabled && !trimPreviewState && !store.isPlaying && store.selectedOverlay && store.reelTime >= store.selectedOverlay.start_time && store.reelTime <= store.selectedOverlay.end_time}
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
        disabled={disabled || !store || (resolved.primarySegment?.index ?? 0) <= 0}
        aria-label="Previous clip"
        title="Previous clip"
      >⏮</button>
      <button
        type="button"
        class="transport-btn primary"
        onclick={togglePlay}
        disabled={disabled || !store || store.clips.length === 0 || Boolean(outgoingClip?.clip.missing)}
        aria-label={store?.isPlaying ? 'Pause' : 'Play'}
      >
        {store?.isPlaying ? 'Pause' : 'Play'}
      </button>
      <button
        type="button"
        class="transport-btn"
        onclick={() => stepClip(1)}
        disabled={disabled || !store || (resolved.primarySegment?.index ?? 0) >= store.clips.length - 1}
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
        value={scrubberValue}
        oninput={(e) => {
          if (disabled || !store) return;
          store.isPlaying = false;
          const next = e.currentTarget.valueAsNumber;
          lastScrubberValue = next;
          scrubberValue = next;
          store.reelTime = next;
        }}
        disabled={disabled || !store || store.totalDuration <= 0}
        aria-label="Global reel playhead"
      />
      <div class="time-readout">
        <span>
          {#if store && trimPreviewState}
            Trim Clip {trimPreviewState.index + 1}/{store.clips.length} · Src {formatTimecode(trimPreviewState.sourceTime)}
          {:else if store && resolved.primarySegment}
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
    min-width: 0;
    flex: 1 0 auto;
  }

  .stage-outer {
    flex: 1 0 11rem;
    min-height: 11rem;
    box-sizing: border-box;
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
    isolation: isolate;
    contain: layout paint;
  }

  .stage-frame {
    position: relative;
    width: min(100%, calc(100cqh * var(--stage-aspect)));
    aspect-ratio: var(--stage-aspect);
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    isolation: isolate;
    contain: layout paint;
    transform: translateZ(0);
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

  .transition-scene {
    position: absolute;
    inset: 0;
    overflow: hidden;
    isolation: isolate;
  }

  .media-layer {
    position: absolute;
    inset: 0;
  }

  .deck-layer.incoming {
    z-index: 2;
    visibility: visible;
  }

  .deck-layer.standby {
    z-index: 0;
    visibility: hidden;
    background: transparent;
    pointer-events: none;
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
    transform: translateZ(0);
    backface-visibility: hidden;
  }

  .overlay-box-handle {
    position: absolute;
    z-index: 5;
    border: 1.5px dashed var(--ring);
    background: rgba(255, 209, 102, 0.08);
    cursor: move;
    box-sizing: border-box;
    touch-action: none;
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
    contain: layout paint;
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
