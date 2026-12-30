<script lang="ts">
  import type { TimelineItem } from '$lib/types';

  interface Props {
    items: TimelineItem[];
    selectedIndex: number;
    activeClipTime: number;
    disabled?: boolean;
    onSelect: (index: number) => void;
    onMove: (fromIndex: number, toIndex: number) => void;
    onRemove: (uid: string) => void;
    onUpdateTrim: (uid: string, trimStart: number, trimEnd: number) => void;
    onOpenAddClips: () => void;
  }

  let {
    items,
    selectedIndex,
    activeClipTime,
    disabled = false,
    onSelect,
    onMove,
    onRemove,
    onUpdateTrim,
    onOpenAddClips,
  }: Props = $props();

  let draggedIndex = $state<number | null>(null);
  let dragOverIndex = $state<number | null>(null);

  const selectedItem = $derived(
    selectedIndex >= 0 && selectedIndex < items.length ? items[selectedIndex] : null
  );

  const totalTrimmedSecs = $derived(
    items.reduce(
      (acc, item) => acc + (item.clip.missing ? 0 : Math.max(0, item.trim_end - item.trim_start)),
      0
    )
  );

  function clampTrim(start: number, end: number, duration: number): [number, number] {
    const safeDur = Math.max(0.1, duration);
    let s = Number.isFinite(start) ? Math.max(0, Math.min(safeDur - 0.1, start)) : 0;
    let e = Number.isFinite(end) ? Math.max(s + 0.1, Math.min(safeDur, end)) : safeDur;
    s = Math.round(s * 10) / 10;
    e = Math.round(e * 10) / 10;
    if (e - s < 0.1) {
      e = Math.min(safeDur, Math.round((s + 0.1) * 10) / 10);
      if (e - s < 0.1) {
        s = Math.max(0, Math.round((e - 0.1) * 10) / 10);
      }
    }
    return [s, e];
  }

  function handleTrimStartInput(item: TimelineItem, raw: string) {
    const val = parseFloat(raw);
    if (!Number.isFinite(val)) return;
    const [s, e] = clampTrim(val, item.trim_end, item.clip.duration);
    onUpdateTrim(item.uid, s, e);
  }

  function handleTrimEndInput(item: TimelineItem, raw: string) {
    const val = parseFloat(raw);
    if (!Number.isFinite(val)) return;
    const [s, e] = clampTrim(item.trim_start, val, item.clip.duration);
    onUpdateTrim(item.uid, s, e);
  }

  function setInFromPlayhead(item: TimelineItem) {
    const [s, e] = clampTrim(activeClipTime, item.trim_end, item.clip.duration);
    onUpdateTrim(item.uid, s, e);
  }

  function setOutFromPlayhead(item: TimelineItem) {
    const [s, e] = clampTrim(item.trim_start, activeClipTime, item.clip.duration);
    onUpdateTrim(item.uid, s, e);
  }

  function resetTrim(item: TimelineItem) {
    onUpdateTrim(item.uid, 0, Math.round(item.clip.duration * 10) / 10);
  }

  function handleDragStart(index: number, e: DragEvent) {
    if (disabled) return;
    draggedIndex = index;
    if (e.dataTransfer) {
      e.dataTransfer.effectAllowed = 'move';
      e.dataTransfer.setData('text/plain', String(index));
    }
  }

  function handleDragOver(index: number, e: DragEvent) {
    if (disabled || draggedIndex === null) return;
    e.preventDefault();
    dragOverIndex = index;
  }

  function handleDrop(index: number, e: DragEvent) {
    if (disabled || draggedIndex === null) return;
    e.preventDefault();
    if (draggedIndex !== index) {
      onMove(draggedIndex, index);
    }
    draggedIndex = null;
    dragOverIndex = null;
  }

  function handleDragEnd() {
    draggedIndex = null;
    dragOverIndex = null;
  }
</script>

<section class="timeline-section" aria-label="Highlight reel timeline">
  <div class="timeline-header">
    <div class="header-meta">
      <h3>Timeline ({items.length} {items.length === 1 ? 'clip' : 'clips'})</h3>
      <span class="total-badge">{totalTrimmedSecs.toFixed(1)}s raw</span>
    </div>
    <button
      type="button"
      class="add-btn"
      onclick={onOpenAddClips}
      disabled={disabled}
    >
      + Add Clips
    </button>
  </div>

  {#if items.length === 0}
    <div class="empty-timeline">
      <p>No clips added yet. Click <strong>+ Add Clips</strong> to pull from saved clips or import external videos.</p>
    </div>
  {:else}
    <ul class="timeline-list">
      {#each items as item, idx (item.uid)}
        {@const dur = Math.max(0, item.trim_end - item.trim_start)}
        <li
          class="timeline-card"
          class:selected={idx === selectedIndex}
          class:missing={item.clip.missing}
          class:drag-over={dragOverIndex === idx && draggedIndex !== idx}
          draggable={!disabled}
          ondragstart={(e) => handleDragStart(idx, e)}
          ondragover={(e) => handleDragOver(idx, e)}
          ondrop={(e) => handleDrop(idx, e)}
          ondragend={handleDragEnd}
        >
          <button
            type="button"
            class="card-main"
            onclick={() => onSelect(idx)}
          >
            <span class="index-pill">{idx + 1}</span>
            <div class="card-info">
              <div class="card-title">{item.clip.file_name}</div>
              <div class="card-sub">
                {#if item.clip.missing}
                  <span class="missing-badge">Missing file</span>
                {:else}
                  <span>{dur.toFixed(1)}s ({item.trim_start.toFixed(1)}s – {item.trim_end.toFixed(1)}s)</span>
                  <span class="dot">·</span>
                  <span>{item.clip.width}×{item.clip.height}</span>
                  {#if !item.clip.has_audio}
                    <span class="dot">·</span>
                    <span>Silent</span>
                  {/if}
                {/if}
              </div>
            </div>
          </button>

          <div class="card-actions">
            <button
              type="button"
              class="icon-btn"
              onclick={() => onMove(idx, idx - 1)}
              disabled={disabled || idx === 0}
              aria-label={`Move ${item.clip.file_name} earlier`}
              title="Move up"
            >↑</button>
            <button
              type="button"
              class="icon-btn"
              onclick={() => onMove(idx, idx + 1)}
              disabled={disabled || idx === items.length - 1}
              aria-label={`Move ${item.clip.file_name} later`}
              title="Move down"
            >↓</button>
            <button
              type="button"
              class="icon-btn remove-btn"
              onclick={() => onRemove(item.uid)}
              disabled={disabled}
              aria-label={`Remove ${item.clip.file_name} from timeline`}
              title="Remove from timeline"
            >×</button>
          </div>
        </li>
      {/each}
    </ul>
  {/if}

  {#if selectedItem && !selectedItem.clip.missing}
    <div class="trim-panel">
      <div class="trim-header">
        <span class="trim-title">Trim: {selectedItem.clip.file_name}</span>
        <div class="trim-quick-actions">
          <button
            type="button"
            class="mini-btn"
            onclick={() => setInFromPlayhead(selectedItem)}
            disabled={disabled}
            title="Set trim start to current preview playhead"
          >
            Set In ({activeClipTime.toFixed(1)}s)
          </button>
          <button
            type="button"
            class="mini-btn"
            onclick={() => setOutFromPlayhead(selectedItem)}
            disabled={disabled}
            title="Set trim end to current preview playhead"
          >
            Set Out ({activeClipTime.toFixed(1)}s)
          </button>
          <button
            type="button"
            class="mini-btn"
            onclick={() => resetTrim(selectedItem)}
            disabled={disabled || (selectedItem.trim_start <= 0.05 && Math.abs(selectedItem.trim_end - selectedItem.clip.duration) <= 0.05)}
          >
            Reset
          </button>
        </div>
      </div>

      <div class="trim-inputs">
        <label class="trim-field">
          <span>In (s)</span>
          <input
            type="number"
            min="0"
            max={Math.max(0, selectedItem.trim_end - 0.1).toFixed(1)}
            step="0.1"
            value={selectedItem.trim_start.toFixed(1)}
            onchange={(e) => handleTrimStartInput(selectedItem, (e.currentTarget as HTMLInputElement).value)}
            disabled={disabled}
          />
          <input
            type="range"
            min="0"
            max={selectedItem.clip.duration}
            step="0.1"
            value={selectedItem.trim_start}
            oninput={(e) => handleTrimStartInput(selectedItem, (e.currentTarget as HTMLInputElement).value)}
            disabled={disabled}
            aria-label="Trim start slider"
          />
        </label>

        <label class="trim-field">
          <span>Out (s)</span>
          <input
            type="number"
            min={Math.min(selectedItem.clip.duration, selectedItem.trim_start + 0.1).toFixed(1)}
            max={selectedItem.clip.duration.toFixed(1)}
            step="0.1"
            value={selectedItem.trim_end.toFixed(1)}
            onchange={(e) => handleTrimEndInput(selectedItem, (e.currentTarget as HTMLInputElement).value)}
            disabled={disabled}
          />
          <input
            type="range"
            min="0"
            max={selectedItem.clip.duration}
            step="0.1"
            value={selectedItem.trim_end}
            oninput={(e) => handleTrimEndInput(selectedItem, (e.currentTarget as HTMLInputElement).value)}
            disabled={disabled}
            aria-label="Trim end slider"
          />
        </label>
      </div>
    </div>
  {/if}
</section>

<style>
  .timeline-section {
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.75rem;
    min-height: 0;
  }

  .timeline-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .header-meta {
    display: flex;
    align-items: center;
    gap: 0.5rem;
  }

  .timeline-header h3 {
    margin: 0;
    font-size: 0.95rem;
    color: var(--accent-text);
  }

  .total-badge {
    font-size: 0.75rem;
    color: var(--text-secondary);
    background: var(--bg-tertiary);
    padding: 0.15rem 0.45rem;
    border-radius: 999px;
    font-variant-numeric: tabular-nums;
  }

  .add-btn {
    padding: 0.35rem 0.7rem;
    min-height: 2rem;
    font-size: 0.85rem;
    font-weight: 700;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    cursor: pointer;
  }

  .add-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .empty-timeline {
    padding: 1rem;
    text-align: center;
    color: var(--text-secondary);
    font-size: 0.85rem;
    background: var(--bg-primary);
    border-radius: 6px;
    border: 1px dashed var(--border);
  }

  .empty-timeline p {
    margin: 0;
  }

  .timeline-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    max-height: 11.5rem;
    overflow-y: auto;
  }

  .timeline-card {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-left: 3px solid var(--border-control);
    border-radius: 6px;
    padding: 0.35rem 0.45rem;
    transition: border-color 0.15s ease, background 0.15s ease;
  }

  .timeline-card.selected {
    background: var(--bg-tertiary);
    border-left-color: var(--accent);
    border-color: var(--selected-border);
  }

  .timeline-card.missing {
    border-left-color: var(--danger-text);
    background: var(--danger);
  }

  .timeline-card.drag-over {
    outline: 2px dashed var(--accent);
  }

  .card-main {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 0.5rem;
    background: transparent;
    border: none;
    color: inherit;
    text-align: left;
    padding: 0.1rem;
    cursor: pointer;
    min-width: 0;
    min-height: auto;
  }

  .index-pill {
    width: 1.4rem;
    height: 1.4rem;
    border-radius: 4px;
    background: var(--bg-secondary);
    border: 1px solid var(--border-control);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 0.75rem;
    font-weight: 700;
    flex-shrink: 0;
    font-variant-numeric: tabular-nums;
  }

  .card-info {
    flex: 1;
    min-width: 0;
  }

  .card-title {
    font-size: 0.84rem;
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .card-sub {
    display: flex;
    align-items: center;
    gap: 0.3rem;
    font-size: 0.76rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    margin-top: 0.1rem;
    flex-wrap: wrap;
  }

  .missing-badge {
    display: inline-block;
    padding: 0.08rem 0.4rem;
    border-radius: 4px;
    font-weight: 700;
    background: rgba(0, 0, 0, 0.25);
    color: var(--danger-text);
  }

  .dot {
    opacity: 0.6;
  }

  .card-actions {
    display: flex;
    align-items: center;
    gap: 0.2rem;
    flex-shrink: 0;
  }

  .icon-btn {
    width: 1.7rem;
    height: 1.7rem;
    min-height: auto;
    padding: 0;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 0.85rem;
    line-height: 1;
  }

  .icon-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .icon-btn.remove-btn:hover:not(:disabled) {
    background: var(--danger);
    color: var(--danger-text);
    border-color: var(--danger-text);
  }

  .icon-btn:disabled {
    opacity: 0.35;
    cursor: not-allowed;
  }

  .trim-panel {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.55rem 0.65rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .trim-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
    flex-wrap: wrap;
  }

  .trim-title {
    font-size: 0.8rem;
    font-weight: 700;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 18rem;
  }

  .trim-quick-actions {
    display: flex;
    gap: 0.35rem;
    flex-wrap: wrap;
  }

  .mini-btn {
    padding: 0.2rem 0.5rem;
    min-height: 1.7rem;
    font-size: 0.75rem;
    font-weight: 600;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    cursor: pointer;
    font-variant-numeric: tabular-nums;
  }

  .mini-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .mini-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .trim-inputs {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.65rem;
  }

  .trim-field {
    display: grid;
    grid-template-columns: auto 4.5rem 1fr;
    align-items: center;
    gap: 0.4rem;
    font-size: 0.78rem;
    color: var(--text-secondary);
  }

  .trim-field input[type='number'] {
    padding: 0.25rem 0.35rem;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    font-size: 0.8rem;
    font-variant-numeric: tabular-nums;
  }

  .trim-field input[type='range'] {
    width: 100%;
    accent-color: var(--accent);
    margin: 0;
  }

  @media (max-width: 56rem) {
    .trim-inputs {
      grid-template-columns: 1fr;
    }
  }
</style>
