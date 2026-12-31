<script lang="ts">
  import type { EditorStore } from '$lib/stores/editorStore.svelte';
  import {
    formatTimecode,
    MIN_CLIP_DURATION,
    snapTime,
  } from '$lib/editor/timelineMath';
  import type {
    AudioTrackItem,
    EditorOverlayItem,
    NleTimelineItem,
    TransitionKind,
  } from '$lib/types';

  interface Props {
    store: EditorStore;
    disabled?: boolean;
    onOpenAddClips: (opener: HTMLButtonElement) => void;
    onAddAudio: (trackIndex: 0 | 1) => void;
    onAddImageOverlay: () => void;
  }

  let {
    store,
    disabled = false,
    onOpenAddClips,
    onAddAudio,
    onAddImageOverlay,
  }: Props = $props();

  const BASE_PX_PER_SEC = 72;
  const pxPerSec = $derived(BASE_PX_PER_SEC * store.zoom);
  const timelineDuration = $derived(Math.max(10, store.totalDuration + 4));
  const trackWidthPx = $derived(Math.max(640, Math.ceil(timelineDuration * pxPerSec)));

  let tracksScrollEl = $state<HTMLDivElement | undefined>(undefined);
  let draggedClipIndex = $state<number | null>(null);
  let dragOverClipIndex = $state<number | null>(null);

  const TRANSITION_LABELS: Record<TransitionKind, string> = {
    cut: 'Cut',
    fade: 'Fade',
    fade_black: 'Black',
    fade_white: 'White',
    wipe_left: 'Wipe L',
    wipe_right: 'Wipe R',
    slide_left: 'Slide L',
    slide_right: 'Slide R',
    zoom_in: 'Zoom',
  };

  const rulerTicks = $derived.by(() => {
    const step = store.zoom >= 2 ? 0.5 : store.zoom >= 0.9 ? 1 : store.zoom >= 0.45 ? 2 : 5;
    const ticks: { time: number; major: boolean; label: string }[] = [];
    for (let t = 0; t <= timelineDuration + 1e-6; t += step) {
      const rounded = Math.round(t * 10) / 10;
      const major = Math.abs(rounded % (step * 2)) < 1e-4 || step >= 2;
      ticks.push({
        time: rounded,
        major,
        label: formatTimecode(rounded),
      });
    }
    return ticks;
  });

  function snapCandidates(excludedOverlayId?: string, excludePlayhead = false): number[] {
    const pts = [0, store.totalDuration];
    if (!excludePlayhead) pts.push(store.reelTime);
    for (const seg of store.layout.segments) {
      pts.push(seg.startTime, seg.endTime);
    }
    for (const ov of store.overlays) {
      if (ov.id === excludedOverlayId) continue;
      pts.push(ov.start_time, ov.end_time);
    }
    return pts;
  }

  function maybeSnap(t: number, excludedOverlayId?: string, excludePlayhead = false): number {
    if (!store.snapEnabled) return Math.max(0, t);
    const threshold = 10 / pxPerSec;
    return snapTime(t, snapCandidates(excludedOverlayId, excludePlayhead), threshold);
  }

  function timeFromClientX(clientX: number, container: HTMLElement): number {
    const rect = container.getBoundingClientRect();
    const x = clientX - rect.left;
    return Math.max(0, Math.min(timelineDuration, x / pxPerSec));
  }

  function startScrubbing(e: PointerEvent) {
    if (disabled) return;
    const target = e.currentTarget as HTMLElement;
    target.setPointerCapture(e.pointerId);
    store.isPlaying = false;
    store.reelTime = Math.min(store.totalDuration, maybeSnap(timeFromClientX(e.clientX, target), undefined, true));

    const onMove = (ev: PointerEvent) => {
      store.reelTime = Math.min(
        store.totalDuration,
        maybeSnap(timeFromClientX(ev.clientX, target), undefined, true)
      );
    };
    const onUp = () => {
      target.removeEventListener('pointermove', onMove);
      target.removeEventListener('pointerup', onUp);
      target.removeEventListener('pointercancel', onUp);
    };
    target.addEventListener('pointermove', onMove);
    target.addEventListener('pointerup', onUp);
    target.addEventListener('pointercancel', onUp);
  }

  // --- Edge-trim drag for V1 clips ---
  function startClipTrim(item: NleTimelineItem, edge: 'left' | 'right', e: PointerEvent) {
    if (disabled || item.clip.missing) return;
    e.stopPropagation();
    const handle = e.currentTarget as HTMLElement;
    handle.setPointerCapture(e.pointerId);
    store.selection = { kind: 'clip', uid: item.uid };
    store.beginTransaction();

    const startX = e.clientX;
    const initStart = item.trim_start;
    const initEnd = item.trim_end;
    const speed = item.speed;

    const onMove = (ev: PointerEvent) => {
      const deltaTimeline = (ev.clientX - startX) / pxPerSec;
      const deltaSource = deltaTimeline * speed;
      if (edge === 'left') {
        const nextStart = Math.max(
          0,
          Math.min(initEnd - MIN_CLIP_DURATION, initStart + deltaSource)
        );
        store.updateClip(item.uid, { trim_start: Math.round(nextStart * 100) / 100 }, true);
      } else {
        const nextEnd = Math.min(
          item.clip.duration,
          Math.max(initStart + MIN_CLIP_DURATION, initEnd + deltaSource)
        );
        store.updateClip(item.uid, { trim_end: Math.round(nextEnd * 100) / 100 }, true);
      }
    };
    const onUp = () => {
      store.commitTransaction();
      handle.removeEventListener('pointermove', onMove);
      handle.removeEventListener('pointerup', onUp);
      handle.removeEventListener('pointercancel', onUp);
    };
    handle.addEventListener('pointermove', onMove);
    handle.addEventListener('pointerup', onUp);
    handle.addEventListener('pointercancel', onUp);
  }

  // --- Overlay bar move / resize ---
  function startOverlayDrag(
    ov: EditorOverlayItem,
    mode: 'move' | 'left' | 'right',
    e: PointerEvent
  ) {
    if (disabled) return;
    e.stopPropagation();
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    store.selection = { kind: 'overlay', id: ov.id };
    store.beginTransaction();

    const startX = e.clientX;
    const initStart = ov.start_time;
    const initEnd = ov.end_time;
    const dur = Math.max(0.2, initEnd - initStart);

    const onMove = (ev: PointerEvent) => {
      const delta = (ev.clientX - startX) / pxPerSec;
      if (mode === 'move') {
        const nextStart = maybeSnap(Math.max(0, initStart + delta), ov.id);
        store.updateOverlay(
          ov.id,
          {
            start_time: Math.round(nextStart * 100) / 100,
            end_time: Math.round((nextStart + dur) * 100) / 100,
          },
          true
        );
      } else if (mode === 'left') {
        const nextStart = Math.max(0, Math.min(initEnd - 0.2, maybeSnap(initStart + delta, ov.id)));
        store.updateOverlay(ov.id, { start_time: Math.round(nextStart * 100) / 100 }, true);
      } else {
        const nextEnd = Math.max(initStart + 0.2, maybeSnap(initEnd + delta, ov.id));
        store.updateOverlay(ov.id, { end_time: Math.round(nextEnd * 100) / 100 }, true);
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

  // --- Audio bar move / trim ---
  function startAudioDrag(
    audio: AudioTrackItem,
    mode: 'move' | 'left' | 'right',
    e: PointerEvent
  ) {
    if (disabled || audio.audio.missing) return;
    e.stopPropagation();
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    store.selection = { kind: 'audio', uid: audio.uid };
    store.beginTransaction();

    const startX = e.clientX;
    const initOffset = audio.timeline_offset;
    const initStart = audio.trim_start;
    const initEnd = audio.trim_end;

    const onMove = (ev: PointerEvent) => {
      const delta = (ev.clientX - startX) / pxPerSec;
      if (mode === 'move') {
        const nextOffset = maybeSnap(Math.max(0, initOffset + delta));
        store.updateAudioClip(
          audio.uid,
          { timeline_offset: Math.round(nextOffset * 100) / 100 },
          true
        );
      } else if (mode === 'left') {
        const nextStart = Math.max(0, Math.min(initEnd - MIN_CLIP_DURATION, initStart + delta));
        const shift = nextStart - initStart;
        store.updateAudioClip(
          audio.uid,
          {
            trim_start: Math.round(nextStart * 100) / 100,
            timeline_offset: Math.max(0, Math.round((initOffset + shift) * 100) / 100),
          },
          true
        );
      } else {
        const nextEnd = Math.min(
          audio.audio.duration,
          Math.max(initStart + MIN_CLIP_DURATION, initEnd + delta)
        );
        store.updateAudioClip(audio.uid, { trim_end: Math.round(nextEnd * 100) / 100 }, true);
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

  // --- Waveform SVG path helper ---
  function waveformPath(
    assetId: string,
    trimStart: number,
    trimEnd: number,
    fullDuration: number
  ): string {
    const wave = store.waveforms[assetId];
    if (!wave || wave.peaks.length === 0 || fullDuration <= 0) return '';
    const n = wave.peaks.length;
    const i0 = Math.max(0, Math.floor((trimStart / fullDuration) * n));
    const i1 = Math.min(n, Math.max(i0 + 1, Math.ceil((trimEnd / fullDuration) * n)));
    const slice = wave.peaks.slice(i0, i1);
    if (slice.length === 0) return '';

    const pts: string[] = [];
    const denom = Math.max(1, slice.length - 1);
    for (let i = 0; i < slice.length; i++) {
      const x = (i / denom) * 100;
      const h = Math.max(2, slice[i] * 92);
      pts.push(`M${x.toFixed(1)},${(100 - h).toFixed(1)} L${x.toFixed(1)},100`);
    }
    return pts.join(' ');
  }

  // --- Drag-to-reorder on V1 ---
  function handleClipDragStart(idx: number, e: DragEvent) {
    if (disabled) return;
    draggedClipIndex = idx;
    if (e.dataTransfer) {
      e.dataTransfer.effectAllowed = 'move';
      e.dataTransfer.setData('text/plain', String(idx));
    }
  }

  function handleClipDragOver(idx: number, e: DragEvent) {
    if (disabled || draggedClipIndex === null) return;
    e.preventDefault();
    dragOverClipIndex = idx;
  }

  function handleClipDrop(idx: number, e: DragEvent) {
    if (disabled || draggedClipIndex === null) return;
    e.preventDefault();
    if (draggedClipIndex !== idx) {
      store.moveClip(draggedClipIndex, idx);
    }
    draggedClipIndex = null;
    dragOverClipIndex = null;
  }

  function handleClipDragEnd() {
    draggedClipIndex = null;
    dragOverClipIndex = null;
  }

  const audioTrack0 = $derived(store.audioClips.filter((a) => a.track_index === 0));
  const audioTrack1 = $derived(store.audioClips.filter((a) => a.track_index === 1));
</script>

<section class="nle-timeline" aria-label="Multi-track video timeline">
  <div class="timeline-toolbar">
    <div class="tool-group">
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.undo()}
        disabled={disabled || !store.canUndo}
        title="Undo (Cmd/Ctrl+Z)"
      >
        ↶ Undo
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.redo()}
        disabled={disabled || !store.canRedo}
        title="Redo (Cmd/Ctrl+Shift+Z)"
      >
        ↷ Redo
      </button>
      <span class="divider"></span>
      <button
        type="button"
        class="tool-btn accent-outline"
        onclick={() => store.splitAtPlayhead()}
        disabled={disabled || !store.canSplitAtPlayhead}
        title="Split clip at playhead (S)"
      >
        ✂ Split
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.selectedClip && store.duplicateClip(store.selectedClip.uid)}
        disabled={disabled || !store.selectedClip}
        title="Duplicate selected clip"
      >
        ⧉ Dup
      </button>
      <button
        type="button"
        class="tool-btn danger-btn"
        onclick={() => store.deleteSelection()}
        disabled={disabled || !store.selection}
        title="Delete selected item (Delete)"
      >
        ✕ Del
      </button>
    </div>

    <div class="tool-group">
      <button
        type="button"
        class="tool-btn primary-soft"
        onclick={(e) => onOpenAddClips(e.currentTarget)}
        {disabled}
      >
        + Video
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => onAddAudio(0)}
        {disabled}
        title="Import music or audio to track A1"
      >
        + Music (A1)
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => onAddAudio(1)}
        {disabled}
        title="Import voiceover or SFX to track A2"
      >
        + SFX (A2)
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.addOverlay('text')}
        {disabled}
      >
        + Text
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.addOverlay('lower_third')}
        {disabled}
      >
        + Lower 3rd
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={() => store.addOverlay('scoreboard')}
        {disabled}
      >
        + Score
      </button>
      <button
        type="button"
        class="tool-btn"
        onclick={onAddImageOverlay}
        {disabled}
      >
        + Logo
      </button>
    </div>

    <div class="tool-group zoom-group">
      <label class="snap-toggle">
        <input type="checkbox" bind:checked={store.snapEnabled} {disabled} />
        <span>Snap</span>
      </label>
      <span class="zoom-label">{Math.round(store.zoom * 100)}%</span>
      <input
        type="range"
        class="zoom-slider"
        min="0.25"
        max="4"
        step="0.05"
        bind:value={store.zoom}
        aria-label="Timeline zoom"
        {disabled}
      />
    </div>
  </div>

  <div class="tracks-frame">
    <div class="track-headers">
      <div class="ruler-corner">{formatTimecode(store.reelTime)}</div>
      <div class="track-header overlay-hdr">O1 Overlays</div>
      <div class="track-header video-hdr">V1 Video</div>
      <div class="track-header audio-hdr">A1 Music</div>
      <div class="track-header audio-hdr">A2 SFX / VO</div>
    </div>

    <div class="tracks-scroll" bind:this={tracksScrollEl}>
      <div class="tracks-canvas" style="width: {trackWidthPx}px;">
        <!-- Time Ruler -->
        <div
          class="time-ruler"
          role="slider"
          tabindex="0"
          aria-label="Timeline playhead ruler"
          aria-valuemin={0}
          aria-valuemax={store.totalDuration}
          aria-valuenow={store.reelTime}
          onpointerdown={startScrubbing}
        >
          {#each rulerTicks as tick (tick.time)}
            <div
              class="ruler-tick"
              class:major={tick.major}
              style="left: {tick.time * pxPerSec}px;"
            >
              {#if tick.major}
                <span class="tick-label">{tick.label}</span>
              {/if}
            </div>
          {/each}
        </div>

        <!-- O1 Overlays Track -->
        <div class="track-lane overlay-lane">
          {#if store.overlays.length === 0}
            <span class="lane-hint">Add titles, lower-thirds, scoreboards, or logos</span>
          {/if}
          {#each store.overlays as ov (ov.id)}
            {@const leftPx = ov.start_time * pxPerSec}
            {@const widthPx = Math.max(1, (ov.end_time - ov.start_time) * pxPerSec)}
            {@const selected = store.selection?.kind === 'overlay' && store.selection.id === ov.id}
            <div
              class="track-block overlay-block"
              class:selected
              class:missing={ov.kind === 'image' && Boolean(ov.image_asset?.missing)}
              style="left: {leftPx}px; width: {widthPx}px;"
              role="button"
              tabindex="0"
              onpointerdown={(e) => startOverlayDrag(ov, 'move', e)}
              onclick={() => { store.selection = { kind: 'overlay', id: ov.id }; }}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  store.selection = { kind: 'overlay', id: ov.id };
                }
              }}
            >
              <div
                class="trim-handle left"
                role="presentation"
                onpointerdown={(e) => startOverlayDrag(ov, 'left', e)}
              ></div>
              <span class="block-label">
                {#if ov.kind === 'scoreboard'}
                  {ov.home_team || 'HOME'} {ov.home_score}–{ov.away_score} {ov.away_team || 'AWAY'}
                {:else if ov.kind === 'image'}
                  {ov.image_asset?.missing ? 'Missing Logo' : ov.image_asset?.file_name ?? 'Logo'}
                {:else}
                  {ov.text || ov.kind}
                {/if}
              </span>
              <div
                class="trim-handle right"
                role="presentation"
                onpointerdown={(e) => startOverlayDrag(ov, 'right', e)}
              ></div>
            </div>
          {/each}
        </div>

        <!-- V1 Main Video Track -->
        <div class="track-lane video-lane">
          {#if store.clips.length === 0}
            <span class="lane-hint">Click + Video to add clips from your game or computer</span>
          {/if}
          {#each store.clips as item, idx (item.uid)}
            {@const seg = store.layout.segments[idx]}
            {@const leftPx = (seg?.startTime ?? 0) * pxPerSec}
            {@const widthPx = Math.max(1, (seg?.duration ?? 1) * pxPerSec)}
            {@const selected = store.selection?.kind === 'clip' && store.selection.uid === item.uid}
            {@const thumb = store.thumbnails[item.clip.asset_id]}
            {@const waveD = waveformPath(
              item.clip.asset_id,
              item.trim_start,
              item.trim_end,
              item.clip.duration
            )}
            <div
              class="track-block video-block"
              class:selected
              class:missing={item.clip.missing}
              class:drag-over={dragOverClipIndex === idx && draggedClipIndex !== idx}
              style="left: {leftPx}px; width: {widthPx}px;"
              draggable={!disabled}
              ondragstart={(e) => handleClipDragStart(idx, e)}
              ondragover={(e) => handleClipDragOver(idx, e)}
              ondrop={(e) => handleClipDrop(idx, e)}
              ondragend={handleClipDragEnd}
              role="button"
              tabindex="0"
              onclick={() => {
                store.selection = { kind: 'clip', uid: item.uid };
              }}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  store.selection = { kind: 'clip', uid: item.uid };
                }
              }}
            >
              {#if thumb && !item.clip.missing}
                <div
                  class="thumb-strip"
                  style="background-image: url('{thumb.stream_url}'); background-size: {item.clip.duration / Math.max(0.1, item.trim_end - item.trim_start) * 100}% 100%; background-position: {item.trim_start / Math.max(0.0001, item.clip.duration - (item.trim_end - item.trim_start)) * 100}% 0;"
                ></div>
              {/if}

              {#if waveD && !item.clip.missing && item.clip.has_audio}
                <svg class="wave-svg" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
                  <path d={waveD} stroke="currentColor" stroke-width="1.2" fill="none" />
                </svg>
              {/if}

              <div
                class="trim-handle left"
                role="presentation"
                title="Drag to trim clip start"
                onpointerdown={(e) => startClipTrim(item, 'left', e)}
              ></div>

              <div class="video-block-meta">
                <span class="clip-idx">{idx + 1}</span>
                <span class="block-label">{item.clip.file_name}</span>
                {#if item.clip.missing}
                  <span class="pill danger">Missing</span>
                {:else}
                  {#if Math.abs(item.speed - 1) > 0.01}
                    <span class="pill">{item.speed.toFixed(2)}×</span>
                  {/if}
                  {#if item.muted || item.volume === 0}
                    <span class="pill">Mute</span>
                  {/if}
                  {#if item.rotation !== 0 || item.flip_h || item.flip_v || item.crop}
                    <span class="pill">FX</span>
                  {/if}
                {/if}
              </div>

              <div
                class="trim-handle right"
                role="presentation"
                title="Drag to trim clip end"
                onpointerdown={(e) => startClipTrim(item, 'right', e)}
              ></div>
            </div>
          {/each}

          <!-- Per-boundary transition pills -->
          {#each store.layout.transitions as tr (tr.boundaryIndex)}
            {@const centerPx = ((tr.startTime + tr.endTime) / 2) * pxPerSec}
            {@const trSelected =
              store.selection?.kind === 'transition' &&
              store.selection.index === tr.boundaryIndex}
            <button
              type="button"
              class="transition-pill"
              class:active={tr.kind !== 'cut' && tr.duration > 0}
              class:selected={trSelected}
              style="left: {centerPx}px;"
              onclick={(e) => {
                e.stopPropagation();
                store.selection = { kind: 'transition', index: tr.boundaryIndex };
              }}
              title="Edit transition between clip {tr.outgoingIndex + 1} and {tr.incomingIndex + 1}"
            >
              {tr.kind === 'cut' ? 'Cut' : `${TRANSITION_LABELS[tr.kind]} ${tr.duration.toFixed(1)}s`}
            </button>
          {/each}
        </div>

        <!-- A1 Music Track -->
        <div class="track-lane audio-lane">
          {#if audioTrack0.length === 0}
            <span class="lane-hint">Drop background music here (+ Music A1)</span>
          {/if}
          {#each audioTrack0 as a (a.uid)}
            {@const dur = Math.max(0.1, a.trim_end - a.trim_start)}
            {@const leftPx = a.timeline_offset * pxPerSec}
            {@const widthPx = Math.max(1, dur * pxPerSec)}
            {@const selected = store.selection?.kind === 'audio' && store.selection.uid === a.uid}
            {@const waveD = waveformPath(a.audio.asset_id, a.trim_start, a.trim_end, a.audio.duration)}
            <div
              class="track-block audio-block"
              class:selected
              class:missing={a.audio.missing}
              style="left: {leftPx}px; width: {widthPx}px;"
              role="button"
              tabindex="0"
              onpointerdown={(e) => startAudioDrag(a, 'move', e)}
              onclick={() => { store.selection = { kind: 'audio', uid: a.uid }; }}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  store.selection = { kind: 'audio', uid: a.uid };
                }
              }}
            >
              {#if waveD && !a.audio.missing}
                <svg class="wave-svg audio-wave" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
                  <path d={waveD} stroke="currentColor" stroke-width="1.2" fill="none" />
                </svg>
              {/if}
              <div class="trim-handle left" role="presentation" onpointerdown={(e) => startAudioDrag(a, 'left', e)}></div>
              <div class="audio-block-meta">
                <span class="block-label">{a.audio.file_name}</span>
                {#if a.audio.missing}
                  <span class="pill danger">Missing</span>
                {:else}
                  {#if a.duck_under_video}<span class="pill">Duck</span>{/if}
                  {#if a.muted}<span class="pill">Mute</span>{/if}
                {/if}
              </div>
              <div class="trim-handle right" role="presentation" onpointerdown={(e) => startAudioDrag(a, 'right', e)}></div>
            </div>
          {/each}
        </div>

        <!-- A2 SFX / Commentary Track -->
        <div class="track-lane audio-lane">
          {#if audioTrack1.length === 0}
            <span class="lane-hint">Voiceover or SFX track (+ SFX A2)</span>
          {/if}
          {#each audioTrack1 as a (a.uid)}
            {@const dur = Math.max(0.1, a.trim_end - a.trim_start)}
            {@const leftPx = a.timeline_offset * pxPerSec}
            {@const widthPx = Math.max(1, dur * pxPerSec)}
            {@const selected = store.selection?.kind === 'audio' && store.selection.uid === a.uid}
            {@const waveD = waveformPath(a.audio.asset_id, a.trim_start, a.trim_end, a.audio.duration)}
            <div
              class="track-block audio-block alt"
              class:selected
              class:missing={a.audio.missing}
              style="left: {leftPx}px; width: {widthPx}px;"
              role="button"
              tabindex="0"
              onpointerdown={(e) => startAudioDrag(a, 'move', e)}
              onclick={() => { store.selection = { kind: 'audio', uid: a.uid }; }}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  store.selection = { kind: 'audio', uid: a.uid };
                }
              }}
            >
              {#if waveD && !a.audio.missing}
                <svg class="wave-svg audio-wave" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
                  <path d={waveD} stroke="currentColor" stroke-width="1.2" fill="none" />
                </svg>
              {/if}
              <div class="trim-handle left" role="presentation" onpointerdown={(e) => startAudioDrag(a, 'left', e)}></div>
              <div class="audio-block-meta">
                <span class="block-label">{a.audio.file_name}</span>
                {#if a.audio.missing}
                  <span class="pill danger">Missing</span>
                {:else}
                  {#if a.duck_under_video}<span class="pill">Duck</span>{/if}
                  {#if a.muted}<span class="pill">Mute</span>{/if}
                {/if}
              </div>
              <div class="trim-handle right" role="presentation" onpointerdown={(e) => startAudioDrag(a, 'right', e)}></div>
            </div>
          {/each}
        </div>

        <!-- Global Playhead Needle -->
        <div
          class="playhead-line"
          style="left: {store.reelTime * pxPerSec}px;"
          aria-hidden="true"
        >
          <div class="playhead-cap"></div>
        </div>
      </div>
    </div>
  </div>
</section>

<style>
  .nle-timeline {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.5rem 0.6rem;
    min-height: 14.5rem;
    max-height: 17.5rem;
    flex-shrink: 0;
  }

  .timeline-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.45rem;
    flex-wrap: wrap;
  }

  .tool-group {
    display: flex;
    align-items: center;
    gap: 0.3rem;
    flex-wrap: wrap;
  }

  .divider {
    width: 1px;
    height: 1.2rem;
    background: var(--border);
    margin: 0 0.15rem;
  }

  .tool-btn {
    padding: 0.24rem 0.52rem;
    min-height: 1.75rem;
    font-size: 0.76rem;
    font-weight: 700;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 5px;
    cursor: pointer;
    white-space: nowrap;
  }

  .tool-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .tool-btn.primary-soft {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .tool-btn.accent-outline {
    border-color: var(--accent-border);
    color: var(--accent-text);
  }

  .tool-btn.danger-btn:hover:not(:disabled) {
    background: var(--danger);
    color: var(--danger-text);
    border-color: var(--danger-text);
  }

  .tool-btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .zoom-group {
    margin-left: auto;
  }

  .snap-toggle {
    display: inline-flex;
    align-items: center;
    gap: 0.25rem;
    font-size: 0.75rem;
    color: var(--text-secondary);
    cursor: pointer;
    user-select: none;
  }

  .zoom-label {
    font-size: 0.74rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    min-width: 2.6rem;
    text-align: right;
  }

  .zoom-slider {
    width: 5.5rem;
    accent-color: var(--accent);
    margin: 0;
  }

  .tracks-frame {
    display: grid;
    grid-template-columns: 6.4rem minmax(0, 1fr);
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--bg-primary);
    overflow: hidden;
    flex: 1;
    min-height: 0;
  }

  .track-headers {
    display: flex;
    flex-direction: column;
    border-right: 1px solid var(--border);
    background: var(--bg-secondary);
    user-select: none;
  }

  .ruler-corner {
    height: 1.5rem;
    display: flex;
    align-items: center;
    justify-content: center;
    font-size: 0.72rem;
    font-weight: 700;
    color: var(--accent-text);
    font-variant-numeric: tabular-nums;
    border-bottom: 1px solid var(--border);
  }

  .track-header {
    display: flex;
    align-items: center;
    padding: 0 0.45rem;
    font-size: 0.72rem;
    font-weight: 700;
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border);
    box-sizing: border-box;
  }

  .overlay-hdr { height: 2rem; border-left: 3px solid #eab308; }
  .video-hdr { height: 4.1rem; border-left: 3px solid var(--accent); }
  .audio-hdr { height: 2.2rem; border-left: 3px solid #22c55e; }
  .track-header:last-child { border-bottom: none; }

  .tracks-scroll {
    overflow-x: auto;
    overflow-y: hidden;
    position: relative;
  }

  .tracks-canvas {
    position: relative;
    display: flex;
    flex-direction: column;
    min-height: 100%;
  }

  .time-ruler {
    position: relative;
    height: 1.5rem;
    border-bottom: 1px solid var(--border);
    background: var(--bg-secondary);
    cursor: ew-resize;
    user-select: none;
  }

  .ruler-tick {
    position: absolute;
    bottom: 0;
    width: 1px;
    height: 5px;
    background: var(--border-control);
    pointer-events: none;
  }

  .ruler-tick.major {
    height: 10px;
    background: var(--text-secondary);
  }

  .tick-label {
    position: absolute;
    top: -0.75rem;
    left: 3px;
    font-size: 0.65rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .track-lane {
    position: relative;
    border-bottom: 1px solid var(--border);
    box-sizing: border-box;
  }

  .track-lane:last-of-type {
    border-bottom: none;
  }

  .overlay-lane { height: 2rem; }
  .video-lane { height: 4.1rem; }
  .audio-lane { height: 2.2rem; }

  .lane-hint {
    position: absolute;
    left: 0.65rem;
    top: 50%;
    transform: translateY(-50%);
    font-size: 0.72rem;
    color: var(--text-secondary);
    opacity: 0.65;
    pointer-events: none;
    white-space: nowrap;
  }

  .track-block {
    position: absolute;
    top: 2px;
    bottom: 2px;
    border-radius: 5px;
    border: 1px solid var(--border-control);
    overflow: hidden;
    display: flex;
    align-items: center;
    cursor: pointer;
    box-sizing: border-box;
    user-select: none;
  }

  .track-block.selected {
    border-color: var(--ring);
    box-shadow: 0 0 0 1px var(--ring);
    z-index: 3;
  }

  .track-block.missing {
    background: var(--danger) !important;
    border-color: var(--danger-text) !important;
  }

  .track-block.drag-over {
    outline: 2px dashed var(--accent);
  }

  .overlay-block {
    background: rgba(234, 179, 8, 0.24);
    border-color: rgba(234, 179, 8, 0.75);
    padding: 0 0.5rem;
    cursor: grab;
  }

  .video-block {
    background: var(--bg-tertiary);
    flex-direction: column;
    justify-content: flex-start;
    align-items: stretch;
  }

  .audio-block {
    background: rgba(34, 197, 94, 0.2);
    border-color: rgba(34, 197, 94, 0.7);
    cursor: grab;
  }

  .audio-block.alt {
    background: rgba(56, 189, 248, 0.2);
    border-color: rgba(56, 189, 248, 0.7);
  }

  .thumb-strip {
    position: absolute;
    inset: 0;
    background-size: 100% 100%;
    background-repeat: no-repeat;
    opacity: 0.48;
    pointer-events: none;
  }

  .wave-svg {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    width: 100%;
    height: 36%;
    color: rgba(255, 190, 118, 0.72);
    pointer-events: none;
  }

  .audio-wave {
    height: 70%;
    color: rgba(134, 239, 172, 0.78);
  }

  .video-block-meta,
  .audio-block-meta {
    position: relative;
    z-index: 1;
    display: flex;
    align-items: center;
    gap: 0.25rem;
    padding: 0.2rem 0.55rem;
    min-width: 0;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.85);
  }

  .clip-idx {
    font-size: 0.68rem;
    font-weight: 800;
    padding: 0.05rem 0.3rem;
    border-radius: 3px;
    background: rgba(0, 0, 0, 0.65);
    color: var(--accent);
    flex-shrink: 0;
  }

  .block-label {
    font-size: 0.72rem;
    font-weight: 700;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .pill {
    font-size: 0.62rem;
    font-weight: 800;
    padding: 0.04rem 0.28rem;
    border-radius: 3px;
    background: rgba(0, 0, 0, 0.65);
    color: #fef3c7;
    flex-shrink: 0;
  }

  .pill.danger {
    background: var(--danger);
    color: var(--danger-text);
  }

  .trim-handle {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 7px;
    cursor: ew-resize;
    z-index: 4;
    background: transparent;
  }

  .trim-handle.left { left: 0; }
  .trim-handle.right { right: 0; }
  .trim-handle:hover {
    background: rgba(255, 209, 102, 0.65);
  }

  .transition-pill {
    position: absolute;
    top: 50%;
    transform: translate(-50%, -50%);
    z-index: 6;
    padding: 0.12rem 0.38rem;
    min-height: 1.25rem;
    font-size: 0.64rem;
    font-weight: 800;
    border-radius: 999px;
    background: var(--bg-secondary);
    color: var(--text-secondary);
    border: 1px solid var(--border-control);
    cursor: pointer;
    white-space: nowrap;
  }

  .transition-pill.active {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .transition-pill.selected {
    outline: 2px solid var(--ring);
    outline-offset: 1px;
  }

  .playhead-line {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    background: var(--accent);
    z-index: 10;
    pointer-events: none;
  }

  .playhead-cap {
    position: absolute;
    top: 0;
    left: -5px;
    width: 0;
    height: 0;
    border-left: 6px solid transparent;
    border-right: 6px solid transparent;
    border-top: 8px solid var(--accent);
  }
</style>
