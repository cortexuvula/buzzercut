<script lang="ts">
  import { untrack } from 'svelte';
  import type { ExportPresetInfo, FramingMode, TimelineItem } from '$lib/types';

  interface Props {
    items: TimelineItem[];
    selectedIndex: number;
    onSelectIndex: (index: number) => void;
    preset: ExportPresetInfo | null;
    framingMode: FramingMode;
    transitionSecs: number;
    onPlayheadChange?: (clipTime: number) => void;
  }

  let {
    items,
    selectedIndex,
    onSelectIndex,
    preset,
    framingMode,
    transitionSecs,
    onPlayheadChange,
  }: Props = $props();

  let fgVideo = $state<HTMLVideoElement | undefined>(undefined);
  let bgVideo = $state<HTMLVideoElement | undefined>(undefined);
  let isPlaying = $state(false);
  let isFading = $state(false);
  let clipTime = $state(0);
  let playbackError = $state<string | null>(null);
  let pendingAutoplay = $state(false);

  const activeItem = $derived(
    selectedIndex >= 0 && selectedIndex < items.length ? items[selectedIndex] : null
  );

  const stageAspectRatio = $derived.by(() => {
    if (preset?.width && preset?.height) {
      return preset.width / preset.height;
    }
    const firstClip = items.find((item) => !item.clip.missing)?.clip;
    if (firstClip && firstClip.width > 0 && firstClip.height > 0) {
      return Math.ceil(firstClip.width / 2) / Math.ceil(firstClip.height / 2);
    }
    return 16 / 9;
  });

  const activeUid = $derived(activeItem?.uid ?? '');

  const reelTotalDuration = $derived.by(() => {
    let total = 0;
    for (const item of items) {
      if (!item.clip.missing) {
        total += Math.max(0, item.trim_end - item.trim_start);
      }
    }
    return total;
  });

  const reelElapsed = $derived.by(() => {
    let elapsed = 0;
    for (let i = 0; i < selectedIndex && i < items.length; i++) {
      if (!items[i].clip.missing) {
        elapsed += Math.max(0, items[i].trim_end - items[i].trim_start);
      }
    }
    if (activeItem && !activeItem.clip.missing) {
      elapsed += Math.max(0, Math.min(activeItem.trim_end - activeItem.trim_start, clipTime - activeItem.trim_start));
    }
    return elapsed;
  });

  function formatTime(secs: number): string {
    const safe = Number.isFinite(secs) && secs >= 0 ? secs : 0;
    const m = Math.floor(safe / 60);
    const s = safe % 60;
    return `${m}:${s.toFixed(1).padStart(4, '0')}`;
  }

  function syncBgVideo(time: number, play: boolean) {
    const bg = bgVideo;
    if (!bg) return;
    if (Math.abs((bg.currentTime || 0) - time) > 0.15) {
      try {
        bg.currentTime = time;
      } catch {
        // Ignore seek before metadata ready
      }
    }
    if (play && bg.paused) {
      bg.play().catch(() => {});
    } else if (!play && !bg.paused) {
      bg.pause();
    }
  }

  // Reset playhead when switching clips
  $effect(() => {
    const uid = activeUid;
    const item = untrack(() => activeItem);
    const start = item?.trim_start ?? 0;

    playbackError = null;
    clipTime = start;
    isPlaying = false;

    if (!uid || !item || item.clip.missing) {
      isPlaying = false;
      pendingAutoplay = false;
      const fg = untrack(() => fgVideo);
      if (fg) fg.pause();
      const bg = untrack(() => bgVideo);
      if (bg) bg.pause();
    }
  });

  // Keep playhead within updated trim bounds
  $effect(() => {
    const item = activeItem;
    if (!item || item.clip.missing) return;
    if (clipTime < item.trim_start) {
      clipTime = item.trim_start;
      const fg = untrack(() => fgVideo);
      if (fg && fg.readyState >= 1) {
        fg.currentTime = item.trim_start;
      }
    } else if (clipTime > item.trim_end) {
      clipTime = item.trim_end;
      const fg = untrack(() => fgVideo);
      if (fg && fg.readyState >= 1) {
        fg.currentTime = item.trim_end;
      }
    }
  });

  $effect(() => {
    onPlayheadChange?.(clipTime);
  });

  function findNextPlayableIndex(fromIndex: number, direction: 1 | -1): number {
    let idx = fromIndex + direction;
    while (idx >= 0 && idx < items.length) {
      if (!items[idx].clip.missing) return idx;
      idx += direction;
    }
    return -1;
  }

  function handleLoadedMetadata() {
    if (!fgVideo || !activeItem || activeItem.clip.missing) return;
    playbackError = null;
    const target = Math.max(0, Math.min(activeItem.trim_start, fgVideo.duration || activeItem.clip.duration));
    fgVideo.currentTime = target;
    clipTime = target;
    syncBgVideo(target, false);

    if (pendingAutoplay) {
      pendingAutoplay = false;
      fgVideo.play().then(() => {
        isPlaying = true;
        syncBgVideo(target, true);
      }).catch(() => {
        isPlaying = false;
      });
    }
  }

  function advanceToNextClip() {
    const nextIdx = findNextPlayableIndex(selectedIndex, 1);
    if (nextIdx !== -1) {
      if (transitionSecs > 0) {
        isFading = true;
        setTimeout(() => { isFading = false; }, Math.min(350, transitionSecs * 500));
      }
      pendingAutoplay = true;
      onSelectIndex(nextIdx);
    } else {
      isPlaying = false;
      fgVideo?.pause();
      bgVideo?.pause();
      if (activeItem) {
        clipTime = activeItem.trim_start;
        if (fgVideo) fgVideo.currentTime = activeItem.trim_start;
      }
    }
  }

  function handleTimeUpdate() {
    if (!fgVideo || !activeItem || activeItem.clip.missing) return;
    const t = fgVideo.currentTime;
    if (!Number.isFinite(t)) return;
    clipTime = t;
    syncBgVideo(t, !fgVideo.paused);

    if (!fgVideo.paused && t >= activeItem.trim_end - 0.04) {
      fgVideo.pause();
      bgVideo?.pause();
      advanceToNextClip();
    }
  }

  function handleSeeked() {
    if (!fgVideo || !activeItem || activeItem.clip.missing) return;
    if (Number.isFinite(fgVideo.currentTime)) {
      const time = fgVideo.currentTime;
      clipTime = Math.max(activeItem.trim_start, Math.min(activeItem.trim_end, time));
      if (time !== clipTime) fgVideo.currentTime = clipTime;
      syncBgVideo(clipTime, !fgVideo.paused);
    }
  }

  function togglePlay() {
    if (!fgVideo || !activeItem || activeItem.clip.missing) return;
    if (fgVideo.paused) {
      if (fgVideo.currentTime >= activeItem.trim_end - 0.05 || fgVideo.currentTime < activeItem.trim_start) {
        fgVideo.currentTime = activeItem.trim_start;
        clipTime = activeItem.trim_start;
      }
      fgVideo.play().then(() => {
        isPlaying = true;
        syncBgVideo(fgVideo!.currentTime, true);
      }).catch((err) => {
        isPlaying = false;
        playbackError = err instanceof Error ? err.message : 'Unable to play clip preview.';
      });
    } else {
      fgVideo.pause();
      bgVideo?.pause();
      isPlaying = false;
    }
  }

  function stepClip(direction: 1 | -1) {
    const next = findNextPlayableIndex(selectedIndex, direction);
    if (next !== -1) {
      pendingAutoplay = isPlaying;
      onSelectIndex(next);
    }
  }

  function handleScrub(e: Event) {
    if (!activeItem || activeItem.clip.missing || !fgVideo) return;
    const val = parseFloat((e.currentTarget as HTMLInputElement).value);
    if (!Number.isFinite(val)) return;
    const clamped = Math.max(activeItem.trim_start, Math.min(activeItem.trim_end, val));
    fgVideo.currentTime = clamped;
    clipTime = clamped;
    syncBgVideo(clamped, !fgVideo.paused);
  }
</script>

<div class="preview-root">
  <div class="stage-outer">
    <div
      class="stage-frame"
      class:fading={isFading}
      style="--stage-aspect: {stageAspectRatio};"
    >
      {#if !activeItem}
        <div class="stage-empty">
          <p class="empty-title">No clips in timeline</p>
          <p class="empty-hint">Add clips from your game or import video files to build a highlight reel.</p>
        </div>
      {:else if activeItem.clip.missing}
        <div class="stage-empty missing">
          <p class="empty-title">Missing Clip File</p>
          <p class="empty-hint">{activeItem.clip.file_name} was moved or deleted from disk. Remove it from the timeline to continue.</p>
        </div>
      {:else}
        {#key activeUid}
        {#if framingMode === 'blur_fill'}
          <video
            bind:this={bgVideo}
            src={activeItem.clip.stream_url}
            muted
            playsinline
            tabindex="-1"
            aria-hidden="true"
            class="video-bg"
            onloadedmetadata={() => {
              if (fgVideo) syncBgVideo(fgVideo.currentTime, !fgVideo.paused);
            }}
          >
            <track kind="captions" />
          </video>
        {/if}

        <video
          bind:this={fgVideo}
          src={activeItem.clip.stream_url}
          playsinline
          onloadedmetadata={handleLoadedMetadata}
          ontimeupdate={handleTimeUpdate}
          onseeked={handleSeeked}
          onplay={() => { isPlaying = true; playbackError = null; }}
          onpause={() => { isPlaying = false; }}
          onended={advanceToNextClip}
          onerror={() => {
            isPlaying = false;
            playbackError = 'Unable to decode clip preview.';
          }}
          class="video-fg"
          class:cover={framingMode === 'center_crop'}
        >
          <track kind="captions" />
        </video>
        {/key}

        {#if playbackError}
          <div class="preview-error" role="alert">
            <p>{playbackError}</p>
          </div>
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
        disabled={findNextPlayableIndex(selectedIndex, -1) === -1}
        aria-label="Previous clip"
        title="Previous clip"
      >
        ⏮
      </button>
      <button
        type="button"
        class="transport-btn primary"
        onclick={togglePlay}
        disabled={!activeItem || activeItem.clip.missing}
        aria-label={isPlaying ? 'Pause reel preview' : 'Play reel preview'}
      >
        {isPlaying ? 'Pause' : 'Play Reel'}
      </button>
      <button
        type="button"
        class="transport-btn"
        onclick={() => stepClip(1)}
        disabled={findNextPlayableIndex(selectedIndex, 1) === -1}
        aria-label="Next clip"
        title="Next clip"
      >
        ⏭
      </button>
    </div>

    <div class="scrubber-group">
      <input
        type="range"
        class="scrubber"
        min={activeItem?.trim_start ?? 0}
        max={activeItem && !activeItem.clip.missing ? Math.max(activeItem.trim_start + 0.1, activeItem.trim_end) : 1}
        step="0.05"
        value={clipTime}
        oninput={handleScrub}
        disabled={!activeItem || activeItem.clip.missing}
        aria-label="Clip playhead"
      />
      <div class="time-readout">
        <span>
          {#if activeItem && !activeItem.clip.missing}
            Clip {selectedIndex + 1}/{items.length}: {formatTime(clipTime)} / {formatTime(activeItem.trim_end)}
          {:else}
            Clip —
          {/if}
        </span>
        <span>Reel: {formatTime(reelElapsed)} / {formatTime(reelTotalDuration)}</span>
      </div>
    </div>
  </div>
</div>

<style>
  .preview-root {
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
    min-height: 0;
    height: 100%;
  }

  .stage-outer {
    flex: 1;
    min-height: 12rem;
    background: #080706;
    border: 1px solid var(--border);
    border-radius: 8px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0.5rem;
    overflow: hidden;
    position: relative;
    container-type: size;
  }

  .stage-frame {
    position: relative;
    width: min(100%, calc(100cqh * var(--stage-aspect)));
    aspect-ratio: var(--stage-aspect);
    background: #000;
    border-radius: 6px;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    box-shadow: 0 4px 20px rgba(0, 0, 0, 0.45);
    transition: opacity 0.2s ease;
  }

  .stage-frame.fading {
    opacity: 0.35;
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

  .video-fg {
    position: absolute;
    inset: 0;
    z-index: 1;
    width: 100%;
    height: 100%;
    object-fit: contain;
  }

  .video-fg.cover {
    object-fit: cover;
  }

  .stage-empty {
    text-align: center;
    padding: 1.5rem;
    color: var(--text-secondary);
    max-width: 24rem;
  }

  .stage-empty.missing {
    color: var(--danger-text);
  }

  .empty-title {
    margin: 0 0 0.4rem;
    font-weight: 700;
    color: var(--text-primary);
  }

  .stage-empty.missing .empty-title {
    color: var(--danger-text);
  }

  .empty-hint {
    margin: 0;
    font-size: 0.85rem;
    line-height: 1.4;
  }

  .preview-error {
    position: absolute;
    inset: 0;
    z-index: 5;
    background: rgba(0, 0, 0, 0.85);
    color: #fecaca;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1rem;
    text-align: center;
    font-size: 0.9rem;
  }

  .transport-bar {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    padding: 0.5rem 0.75rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    flex-shrink: 0;
  }

  .transport-buttons {
    display: flex;
    gap: 0.4rem;
    flex-shrink: 0;
  }

  .transport-btn {
    padding: 0.4rem 0.75rem;
    min-height: 2.15rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    cursor: pointer;
    font-size: 0.85rem;
    font-weight: 600;
  }

  .transport-btn.primary {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
    font-weight: 800;
  }

  .transport-btn:hover:not(:disabled) {
    background: var(--bg-hover);
  }

  .transport-btn.primary:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  .transport-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .scrubber-group {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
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
    font-size: 0.78rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    gap: 0.5rem;
  }
</style>
