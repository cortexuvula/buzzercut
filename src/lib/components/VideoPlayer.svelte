<script lang="ts">
  import { onMount, tick, untrack, type Snippet } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { api } from '$lib/api';

  interface Props {
    videoPath?: string;
    streamUrl?: string;
    loadId?: number;
    isOpening?: boolean;
    probedDuration?: number;
    initialSeekTime?: number;
    seekRequest?: { time: number; seq: number } | null;
    onPositionChange?: (position: number, duration: number, loadId: number) => void;
    onPauseOrSeek?: (position: number, duration: number, loadId: number) => void;
    emptyState?: Snippet;
    settingsOpen?: boolean;
    shortcutsEnabled?: boolean;
  }

  let {
    videoPath = '',
    streamUrl = '',
    loadId = 0,
    isOpening = false,
    probedDuration = 0,
    initialSeekTime = 0,
    seekRequest = null,
    onPositionChange,
    onPauseOrSeek,
    emptyState,
    settingsOpen = false,
    shortcutsEnabled = true,
  }: Props = $props();

  let videoElement = $state<HTMLVideoElement | undefined>(undefined);
  let duration = $state(0);
  let currentTime = $state(0);
  let paused = $state(true);
  let metadataLoaded = $state(false);
  let initialSeekApplied = $state(false);
  let metadataLoadId = $state(-1);
  let pendingSeekTime = 0;
  let lastAppliedSeekSeq = 0;
  let activeStreamUrl = $state('');
  let playbackError = $state<string | null>(null);
  let isRetrying = $state(false);
  let retryCount = $state(0);

  // Conversion progress state
  let isConverting = $state(false);
  let conversionProgress = $state(0);
  let isTranscoding = $state(false);
  let resumeOnReturn = false;

  function withCacheBuster(url: string, key: string): string {
    if (!url) return '';
    const sep = url.includes('?') ? '&' : '?';
    return `${url}${sep}cb=${encodeURIComponent(key)}`;
  }

  // Reset playback state whenever a new video is loaded (including reopening the same file).
  $effect(() => {
    const currentLoadId = loadId;
    const currentStreamUrl = streamUrl;
    const currentPath = videoPath;

    const initialPosition = untrack(() => initialSeekTime > 0 ? initialSeekTime : 0);
    currentTime = initialPosition;
    pendingSeekTime = initialPosition;
    duration = 0;
    paused = true;
    metadataLoaded = false;
    initialSeekApplied = false;
    metadataLoadId = -1;
    playbackError = null;
    isRetrying = false;
    retryCount = 0;

    if (currentPath && currentStreamUrl) {
      activeStreamUrl = withCacheBuster(currentStreamUrl, `${currentLoadId}-0`);
    } else if (currentPath) {
      activeStreamUrl = '';
      playbackError = 'No stream URL available for this video.';
    } else {
      activeStreamUrl = '';
      const el = untrack(() => videoElement);
      if (el) {
        el.pause();
        el.removeAttribute('src');
        el.load();
      }
    }
  });

  // Tie conversion overlay cleanup to openVideo() settling so timeouts never leave
  // the overlay stuck and Phase 3 ffprobe never flashes the previous video.
  $effect(() => {
    if (!isOpening) {
      isConverting = false;
      conversionProgress = 0;
      isTranscoding = false;
    }
  });

  // Pause playback when switching away to Editor mode so audio does not bleed.
  $effect(() => {
    const el = untrack(() => videoElement);
    if (!shortcutsEnabled) {
      resumeOnReturn = Boolean(el && !el.paused);
      if (resumeOnReturn) el?.pause();
    } else if (resumeOnReturn) {
      resumeOnReturn = false;
      el?.play().catch(() => {});
    }
  });

  // Never report the pre-metadata zero or overwrite the saved initial resume point.
  $effect(() => {
    if (videoPath && metadataLoaded && initialSeekApplied && metadataLoadId === loadId && !isOpening && !isConverting) {
      const effectiveDuration = Number.isFinite(duration) && duration > 0 ? duration : probedDuration;
      const time = currentTime;
      const eventLoadId = loadId;
      untrack(() => onPositionChange?.(time, effectiveDuration, eventLoadId));
    }
  });

  $effect(() => {
    if (
      seekRequest && seekRequest.seq !== lastAppliedSeekSeq && videoElement &&
      metadataLoaded && initialSeekApplied && metadataLoadId === loadId &&
      activeStreamUrl && !isConverting && !isOpening
    ) {
      lastAppliedSeekSeq = seekRequest.seq;
      const effectiveDuration = Number.isFinite(duration) && duration > 0 ? duration : probedDuration;
      const target = Math.max(0, Math.min(effectiveDuration, seekRequest.time));
      if (!Number.isFinite(target)) return;
      videoElement.currentTime = target;
      currentTime = target;
      const eventLoadId = loadId;
      untrack(() => onPauseOrSeek?.(target, effectiveDuration, eventLoadId));
    }
  });

  // Listen for conversion events and keyboard shortcuts
  onMount(() => {
    let mounted = true;
    const unlisteners: UnlistenFn[] = [];

    const registerListener = <T>(eventName: string, handler: (payload: T) => void) => {
      listen<T>(eventName, (event) => handler(event.payload))
        .then((unlisten) => {
          if (!mounted) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch((err) => {
          console.error(`Failed to register ${eventName} listener:`, err);
        });
    };

    registerListener<number>('conversion-started', () => {
      if (!isOpening) return;
      if (videoElement && !videoElement.paused) {
        videoElement.pause();
      }
      isConverting = true;
      conversionProgress = 0;
      isTranscoding = false;
    });

    registerListener<number>('conversion-progress', (payload) => {
      if (!isOpening) return;
      const pct = Number.isFinite(payload) ? payload : 0;
      conversionProgress = Math.max(0, Math.min(100, pct));
    });

    registerListener<string>('conversion-completed', () => {
      if (!isOpening) return;
      conversionProgress = 100;
      isTranscoding = false;
    });

    registerListener<string>('conversion-failed', (payload) => {
      isConverting = false;
      conversionProgress = 0;
      isTranscoding = false;
      console.error('Conversion failed:', payload);
    });

    registerListener<void>('conversion-fallback', () => {
      if (!isOpening) return;
      isTranscoding = true;
    });

    const handleKeydown = (e: KeyboardEvent) => {
      if (
        !shortcutsEnabled ||
        settingsOpen ||
        isConverting ||
        isOpening ||
        playbackError ||
        !videoPath ||
        !activeStreamUrl ||
        !videoElement
      ) {
        return;
      }

      if (e.ctrlKey || e.metaKey || e.altKey) {
        return;
      }

      const target = e.target;
      if (target instanceof HTMLElement) {
        if (
          target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement ||
          target instanceof HTMLSelectElement ||
          target.isContentEditable ||
          target.closest('[contenteditable="true"], [contenteditable=""]') ||
          target instanceof HTMLVideoElement ||
          target instanceof HTMLButtonElement ||
          target instanceof HTMLAnchorElement ||
          target.closest('button, a, video')
        ) {
          return;
        }
      }

      if (e.code === 'Space') {
        if (e.repeat) return;
        e.preventDefault();
        togglePlayPause();
      } else if (e.code === 'ArrowLeft') {
        e.preventDefault();
        seek(e.shiftKey ? -1 : -5);
      } else if (e.code === 'ArrowRight') {
        e.preventDefault();
        seek(e.shiftKey ? 1 : 5);
      }
    };

    window.addEventListener('keydown', handleKeydown);

    return () => {
      mounted = false;
      for (const unlisten of unlisteners) {
        unlisten();
      }
      window.removeEventListener('keydown', handleKeydown);
    };
  });

  function onLoadedMetadata() {
    if (!videoElement) return;
    const elDuration = videoElement.duration;
    const effectiveDuration = Number.isFinite(elDuration) && elDuration > 0 ? elDuration : probedDuration;
    duration = effectiveDuration;
    metadataLoaded = true;
    metadataLoadId = loadId;
    playbackError = null;
    paused = videoElement.paused;
    if (!initialSeekApplied && pendingSeekTime > 0 && effectiveDuration > 0.5) {
      const target = Math.min(pendingSeekTime, Math.max(0, effectiveDuration - 0.5));
      videoElement.currentTime = target;
      currentTime = target;
      initialSeekApplied = true;
    } else {
      currentTime = Number.isFinite(videoElement.currentTime) ? videoElement.currentTime : 0;
      initialSeekApplied = true;
    }
  }

  function reportPauseOrSeek() {
    if (!metadataLoaded || !initialSeekApplied || metadataLoadId !== loadId || isOpening || isConverting) return;
    const effectiveDuration = Number.isFinite(duration) && duration > 0 ? duration : probedDuration;
    if (videoElement && Number.isFinite(videoElement.currentTime)) currentTime = videoElement.currentTime;
    onPauseOrSeek?.(currentTime, effectiveDuration, loadId);
  }

  function onTimeUpdate() {
    if (!videoElement || !metadataLoaded || !initialSeekApplied || metadataLoadId !== loadId) return;
    if (Number.isFinite(videoElement.currentTime)) {
      currentTime = videoElement.currentTime;
    }
  }

  function onVideoError() {
    if (!videoElement) return;
    const mediaErr = videoElement.error;
    const codeMessages: Record<number, string> = {
      1: 'Video loading was aborted.',
      2: 'A network error interrupted video playback.',
      3: 'Failed to decode video stream.',
      4: 'Video format or source is not supported.',
    };
    const detail = mediaErr
      ? (mediaErr.message || codeMessages[mediaErr.code] || `Media error (code ${mediaErr.code})`)
      : 'Failed to load video.';
    playbackError = detail;
    paused = true;
  }

  async function retryPlayback() {
    if (isRetrying || isOpening || isConverting || !videoPath) return;
    const expectedLoadId = loadId;
    const retryPosition =
      metadataLoaded && initialSeekApplied && metadataLoadId === loadId
        ? currentTime
        : pendingSeekTime;
    isRetrying = true;
    playbackError = null;
    try {
      const freshUrl = await api.startVideoServer();
      if (loadId !== expectedLoadId) return;
      metadataLoaded = false;
      initialSeekApplied = false;
      metadataLoadId = -1;
      pendingSeekTime = retryPosition;
      retryCount += 1;
      activeStreamUrl = withCacheBuster(freshUrl, `${loadId}-${retryCount}`);
      await tick();
      if (loadId !== expectedLoadId) return;
      videoElement?.load();
    } catch (err) {
      if (loadId !== expectedLoadId) return;
      console.error('Failed to restart video server:', err);
      playbackError = err instanceof Error ? err.message : String(err);
    } finally {
      if (loadId === expectedLoadId) {
        isRetrying = false;
      }
    }
  }

  function togglePlayPause() {
    if (!videoElement || isConverting || isOpening || !activeStreamUrl) return;
    if (videoElement.paused) {
      videoElement.play().catch((err) => {
        if (
          (err instanceof DOMException && err.name === 'AbortError') ||
          (err as { name?: string } | null | undefined)?.name === 'AbortError'
        ) {
          return;
        }
        console.error('Failed to play video:', err);
        paused = true;
        playbackError = err instanceof Error ? err.message : 'Unable to play video.';
      });
    } else {
      videoElement.pause();
    }
  }

  function seek(seconds: number) {
    if (!videoElement || isConverting || isOpening || !activeStreamUrl || !metadataLoaded || !initialSeekApplied) return;
    const elDuration = Number.isFinite(duration) && duration > 0 ? duration : probedDuration;
    if (!Number.isFinite(elDuration) || elDuration <= 0) return;
    const baseTime = Number.isFinite(videoElement.currentTime) ? videoElement.currentTime : 0;
    const newTime = Math.max(0, Math.min(elDuration, baseTime + seconds));
    videoElement.currentTime = newTime;
    currentTime = newTime;
    onPauseOrSeek?.(currentTime, elDuration, loadId);
  }
</script>

<div class="video-container" class:is-empty={!videoPath}>
  {#if isConverting}
    <div class="conversion-overlay" role="status" aria-live="polite">
      <div class="conversion-info">
        <svg width="48" height="48" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
          <circle cx="12" cy="12" r="10"></circle>
          <polyline points="12 6 12 12 16 14"></polyline>
        </svg>
        <p class="conversion-title">Converting video for playback...</p>
        <p class="conversion-subtitle">{isTranscoding ? 'Re-encoding required — this may take several minutes' : 'This may take a few minutes'}</p>
        <div class="progress-bar">
          <div class="progress-fill" style="width: {conversionProgress}%"></div>
        </div>
        <p class="progress-text">{conversionProgress.toFixed(0)}%</p>
      </div>
    </div>
  {/if}
  <!-- Keep the current player mounted so a failed conversion preserves its position. -->
  {#if videoPath}
    {#if activeStreamUrl}
      <video
        bind:this={videoElement}
        src={activeStreamUrl}
        controls
        inert={isConverting || isOpening}
        onloadedmetadata={onLoadedMetadata}
        ontimeupdate={onTimeUpdate}
        onplay={() => { paused = false; playbackError = null; }}
        onpause={() => { paused = true; reportPauseOrSeek(); }}
        onseeked={reportPauseOrSeek}
        onended={() => { paused = true; reportPauseOrSeek(); }}
        onerror={onVideoError}
        class="video-element"
      >
        <track kind="captions" />
      </video>
    {/if}
    {#if playbackError && !isConverting}
      <div class="playback-error-overlay" role="alert">
        <p class="playback-error-title">Playback Error</p>
        <p class="playback-error-message">{playbackError}</p>
        <button type="button" class="retry-button" onclick={retryPlayback} disabled={isRetrying || isOpening}>
          {isRetrying ? 'Retrying...' : 'Retry'}
        </button>
      </div>
    {:else if paused && activeStreamUrl && !isConverting}
      <button type="button" class="play-button" onclick={togglePlayPause} aria-label="Play" disabled={isOpening}>
        <svg width="48" height="48" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
          <polygon points="5 3 19 12 5 21 5 3"></polygon>
        </svg>
      </button>
    {/if}
  {:else if emptyState}
    {@render emptyState()}
  {:else}
    <div class="placeholder">
      <img
        class="brand-logo"
        src="/logo.svg"
        alt=""
        aria-hidden="true"
        width="112"
        height="112"
      />
      <p class="brand-name">BuzzerCut</p>
      <p class="brand-tagline">Watch the game. Keep the moments.</p>
      <p class="empty-status">No video loaded</p>
      <div class="empty-cue">
        <span class="keycap" aria-hidden="true">O</span>
        <p class="hint">Press O to open a video file</p>
      </div>
    </div>
  {/if}
</div>

<style>
  .video-container {
    width: 100%;
    height: 100%;
    max-height: 100%;
    background: #000;
    border-radius: 8px;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    flex: 1;
    min-height: 0;
    position: relative;
  }

  .video-container.is-empty {
    background: var(--empty-bg, radial-gradient(circle at 50% 38%, #1c1612 0%, #0e0c0a 68%));
  }

  .video-element {
    width: 100%;
    height: 100%;
    object-fit: contain;
  }

  .conversion-overlay {
    position: absolute;
    inset: 0;
    background: var(--bg-primary);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 10;
    padding: 1rem;
    overflow-y: auto;
    box-sizing: border-box;
  }

  .conversion-info {
    text-align: center;
    color: var(--text-primary);
    width: 100%;
    max-width: 25rem;
    flex-shrink: 0;
    margin: auto;
  }

  .conversion-info svg {
    width: 2rem;
    height: 2rem;
    margin-bottom: 0.5rem;
    opacity: 0.7;
  }

  .conversion-title {
    font-size: 1.25rem;
    font-weight: 600;
    margin: 0 0 0.5rem;
  }

  .conversion-subtitle {
    font-size: 0.875rem;
    color: var(--text-secondary);
    margin: 0 0 1rem;
  }

  .progress-bar {
    width: 100%;
    height: 8px;
    background: var(--bg-tertiary);
    border-radius: 4px;
    overflow: hidden;
    margin-bottom: 0.5rem;
  }

  .progress-fill {
    height: 100%;
    background: linear-gradient(90deg, var(--accent, #ff6b1a) 0%, var(--amber, #f5a623) 100%);
    transition: width 0.3s ease;
  }

  .progress-text {
    font-size: 0.875rem;
    color: var(--text-secondary);
    margin: 0.5rem 0 0;
  }

  .playback-error-overlay {
    position: absolute;
    inset: 0;
    background: rgba(0, 0, 0, 0.85);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-start;
    text-align: center;
    padding: clamp(1rem, 3vw, 2rem);
    color: #e0e0e0;
    z-index: 8;
    overflow-y: auto;
  }

  .playback-error-title {
    font-size: 1.2rem;
    font-weight: 600;
    color: var(--accent-text, #ff6b1a);
    margin: auto 0 0.5rem;
    flex-shrink: 0;
  }

  .playback-error-message {
    font-size: 0.9rem;
    color: #ccc;
    margin: 0 0 1.5rem;
    max-width: 420px;
    word-break: break-word;
    flex-shrink: 0;
  }

  .retry-button {
    padding: 0.5rem 1.5rem;
    background: var(--accent, #ff6b1a);
    color: var(--accent-ink, #120b06);
    border: none;
    border-radius: 4px;
    font-family: inherit;
    font-size: 0.95rem;
    font-weight: 700;
    cursor: pointer;
    flex-shrink: 0;
    margin-bottom: auto;
  }

  .retry-button:hover:not(:disabled) {
    background: var(--accent-hover, #ff8138);
  }

  .retry-button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .placeholder {
    text-align: center;
    color: var(--text-secondary, #cbbfb0);
    max-height: 100%;
    max-width: 34rem;
    padding: clamp(1rem, 4vw, 2rem);
    overflow-y: auto;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
  }

  .brand-logo {
    width: clamp(72px, 14vh, 112px);
    height: auto;
    margin-bottom: 1.1rem;
    flex-shrink: 0;
  }

  .brand-name {
    margin: 0;
    font-family: 'Arial Narrow', 'Roboto Condensed', 'Helvetica Neue', Arial, sans-serif;
    font-size: clamp(2rem, 5vw, 2.75rem);
    font-weight: 800;
    line-height: 0.95;
    letter-spacing: -0.02em;
    color: var(--text-primary, #f5efe6);
  }

  .brand-tagline {
    margin: 0.6rem 0 0;
    max-width: 22rem;
    font-size: clamp(0.95rem, 1.4vw, 1.0625rem);
    line-height: 1.5;
    color: var(--text-secondary, #cbbfb0);
  }

  .empty-status {
    margin: 1rem 0 0;
    font-size: 0.75rem;
    font-weight: 700;
    letter-spacing: 0.12em;
    text-transform: uppercase;
    color: var(--text-secondary, #cbbfb0);
  }

  .empty-cue {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    margin-top: 1.25rem;
    padding: 0.6rem 1rem;
    background: var(--bg-secondary, #171411);
    border: 1px solid var(--border-control, #756352);
    border-radius: 0.75rem;
  }

  .keycap {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 2.5rem;
    height: 2.5rem;
    padding: 0 0.5rem;
    box-sizing: border-box;
    background: var(--bg-tertiary, #211c17);
    color: var(--text-primary, #f5efe6);
    border: 1px solid var(--border-control, #756352);
    border-bottom-width: 3px;
    border-radius: 0.375rem;
    font-family: inherit;
    font-size: 1.25rem;
    font-weight: 800;
    line-height: 1;
    font-variant-numeric: normal;
  }

  .hint {
    margin: 0;
    font-size: 0.9375rem;
    line-height: 1.35;
    color: var(--text-secondary, #cbbfb0);
    text-align: left;
  }

  @media (max-height: 620px) {
    .placeholder {
      padding: 0.75rem 1.25rem;
    }

    .brand-logo {
      width: 72px;
      margin-bottom: 0.75rem;
    }

    .brand-name {
      font-size: 2.125rem;
    }

    .empty-status {
      margin-top: 0.75rem;
    }

    .empty-cue {
      margin-top: 1rem;
    }
  }

  .play-button {
    position: absolute;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    background: rgba(0, 0, 0, 0.6);
    border: none;
    border-radius: 50%;
    width: 80px;
    height: 80px;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    color: #fff;
    transition: background 0.2s ease;
    z-index: 5;
  }

  .play-button:hover {
    background: rgba(0, 0, 0, 0.8);
  }

  button:focus-visible {
    outline: 2px solid var(--ring, #ffd166);
    outline-offset: 2px;
  }

  .play-button svg {
    margin-left: 4px;
  }
</style>
