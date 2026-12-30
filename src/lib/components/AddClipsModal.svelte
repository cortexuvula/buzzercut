<script lang="ts">
  import { tick } from 'svelte';
  import { open as openFileDialog } from '@tauri-apps/plugin-dialog';
  import { api } from '$lib/api';
  import type { Clip, PreparedEditorClip } from '$lib/types';

  interface Props {
    open?: boolean;
    existingPaths: Set<string>;
    existingClipIds: Set<number>;
    onAddClip: (clip: PreparedEditorClip) => void;
    onClose: () => void;
  }

  let {
    open = $bindable(false),
    existingPaths,
    existingClipIds,
    onAddClip,
    onClose,
  }: Props = $props();

  let dialogEl = $state<HTMLDivElement | undefined>(undefined);

  let allClips = $state<Clip[]>([]);
  let isLoadingList = $state(false);
  let busyMessage = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);
  let loadRequestId = 0;

  $effect(() => {
    if (open) {
      errorMessage = null;
      loadAllClips();
      tick().then(() => {
        if (open) dialogEl?.focus();
      });
      return () => {
        loadRequestId += 1;
        isLoadingList = false;
      };
    } else {
      loadRequestId += 1;
      isLoadingList = false;
    }
  });

  async function loadAllClips() {
    const reqId = ++loadRequestId;
    isLoadingList = true;
    errorMessage = null;
    try {
      const clips = await api.getAllClips();
      if (reqId !== loadRequestId || !open) return;
      allClips = clips;
    } catch (e) {
      if (reqId !== loadRequestId || !open) return;
      if (!busyMessage && !errorMessage) {
        errorMessage = e instanceof Error ? e.message : String(e);
      }
    } finally {
      if (reqId === loadRequestId && open) {
        isLoadingList = false;
      }
    }
  }

  async function addSavedClip(clip: Clip) {
    if (busyMessage) return;
    busyMessage = `Preparing ${basename(clip.clip_path)}...`;
    errorMessage = null;
    try {
      const prepared = await api.prepareEditorClip(clip.id, null);
      onAddClip(prepared);
    } catch (e) {
      errorMessage = e instanceof Error ? e.message : String(e);
    } finally {
      busyMessage = null;
    }
  }

  async function importExternalFiles() {
    if (busyMessage) return;
    busyMessage = 'Choose video files to import…';
    errorMessage = null;
    try {
      const selected = await openFileDialog({
        multiple: true,
        filters: [
          {
            name: 'Video',
            extensions: ['mp4', 'mkv', 'avi', 'mov', 'webm', 'ts', 'ogg', 'ogv', 'm4v'],
          },
        ],
      });

      const paths = Array.isArray(selected)
        ? selected
        : typeof selected === 'string'
          ? [selected]
          : [];

      if (paths.length === 0) return;

      const failures: string[] = [];
      let addedCount = 0;

      for (const path of paths) {
        busyMessage = `Preparing ${basename(path)} (converting if needed for preview)...`;
        try {
          const prepared = await api.prepareEditorClip(null, path);
          onAddClip(prepared);
          addedCount += 1;
        } catch (e) {
          const reason = e instanceof Error ? e.message : String(e);
          failures.push(`${basename(path)}: ${reason}`);
        }
      }

      if (failures.length > 0) {
        const prefix =
          addedCount > 0
            ? `Imported ${addedCount} of ${paths.length} files. Failed (${failures.length}): `
            : `Failed to import ${failures.length} ${failures.length === 1 ? 'file' : 'files'}: `;
        errorMessage = prefix + failures.join('; ');
      } else {
        onClose();
      }
    } catch (e) {
      errorMessage = e instanceof Error ? e.message : String(e);
    } finally {
      busyMessage = null;
    }
  }

  function stripVerbatimPrefix(path: string): string {
    if (path.startsWith('\\\\?\\UNC\\') || path.startsWith('\\\\?\\unc\\')) {
      return `\\\\${path.slice(8)}`;
    }
    if (path.startsWith('\\\\?\\')) {
      return path.slice(4);
    }
    return path;
  }

  function basename(path: string): string {
    return path.split(/[\\/]/).pop() ?? path;
  }

  function handleKeydown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key === 'Tab' && dialogEl) {
      const focusable = [...dialogEl.querySelectorAll<HTMLElement>('button:not(:disabled)')];
      const first = focusable[0];
      const last = focusable.at(-1);
      const active = document.activeElement;
      if (!first || !last) {
        e.preventDefault();
        dialogEl.focus();
      } else if (active === dialogEl || !dialogEl.contains(active)) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      } else if (e.shiftKey ? active === first : active === last) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      }
      return;
    }
    if (e.key === 'Escape' && !busyMessage) {
      e.preventDefault();
      onClose();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div class="modal-backdrop" role="presentation">
    <div
      bind:this={dialogEl}
      class="modal-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="add-clips-title"
      tabindex="-1"
    >
      <div class="modal-header">
        <h2 id="add-clips-title">Add Clips to Highlight Reel</h2>
        <button
          type="button"
          class="close-btn"
          onclick={onClose}
          disabled={Boolean(busyMessage)}
          aria-label="Close modal"
        >×</button>
      </div>

      <div class="import-bar">
        <button
          type="button"
          class="primary-btn"
          onclick={importExternalFiles}
          disabled={Boolean(busyMessage)}
        >
          Import External Video File(s)...
        </button>
        <span class="import-hint">Supports MP4, MKV, MOV, AVI, TS, WebM</span>
      </div>

      {#if busyMessage}
        <div class="status-banner" role="status" aria-live="polite">
          {busyMessage}
        </div>
      {/if}

      {#if errorMessage}
        <div class="error-banner" role="alert">
          {errorMessage}
        </div>
      {/if}

      <div class="library-section">
        <h3>Saved Clips Library ({allClips.length})</h3>
        {#if isLoadingList}
          <p class="hint-text">Loading saved clips...</p>
        {:else if allClips.length === 0}
          <p class="hint-text">No saved clips found in BuzzerCut history yet.</p>
        {:else}
          <ul class="library-list">
            {#each allClips as clip (clip.id)}
              {@const inTimeline = existingClipIds.has(clip.id) || existingPaths.has(stripVerbatimPrefix(clip.clip_path))}
              <li class="library-item">
                <div class="library-info">
                  <div class="library-name">{basename(clip.clip_path)}</div>
                  <div class="library-meta">
                    <span>From {basename(clip.video_path)}</span>
                    <span>·</span>
                    <span>{clip.start_time.toFixed(1)}s — {clip.end_time.toFixed(1)}s</span>
                  </div>
                </div>
                <button
                  type="button"
                  class="add-item-btn"
                  onclick={() => addSavedClip(clip)}
                  disabled={Boolean(busyMessage)}
                >
                  {inTimeline ? 'Add Again' : 'Add'}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      <div class="modal-footer">
        <button
          type="button"
          class="secondary-btn"
          onclick={onClose}
          disabled={Boolean(busyMessage)}
        >
          Done
        </button>
      </div>
    </div>
  </div>
{/if}

<style>
  .modal-backdrop {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.72);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: 10020;
    padding: 1rem;
  }

  .modal-dialog {
    width: 100%;
    max-width: 38rem;
    max-height: 85vh;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 1rem 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 0.85rem;
    box-shadow: 0 12px 36px rgba(0, 0, 0, 0.5);
    outline: none;
  }

  .modal-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
  }

  .modal-header h2 {
    margin: 0;
    font-size: 1.15rem;
    color: var(--accent-text);
  }

  .close-btn {
    width: 2rem;
    height: 2rem;
    min-height: auto;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: 1px solid transparent;
    border-radius: 6px;
    font-size: 1.3rem;
    cursor: pointer;
  }

  .close-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .import-bar {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    flex-wrap: wrap;
    padding: 0.75rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 8px;
  }

  .primary-btn {
    padding: 0.5rem 0.9rem;
    background: var(--accent);
    color: var(--accent-ink);
    border: 1px solid var(--accent);
    border-radius: 6px;
    font-weight: 800;
    font-size: 0.88rem;
    cursor: pointer;
  }

  .primary-btn:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  .import-hint {
    font-size: 0.8rem;
    color: var(--text-secondary);
  }

  .status-banner {
    padding: 0.6rem 0.75rem;
    background: var(--bg-tertiary);
    border: 1px solid var(--accent-border);
    border-radius: 6px;
    font-size: 0.85rem;
    color: var(--text-primary);
  }

  .error-banner {
    padding: 0.6rem 0.75rem;
    background: var(--danger);
    color: var(--danger-text);
    border-radius: 6px;
    font-size: 0.85rem;
  }

  .library-section {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    min-height: 0;
    flex: 1;
  }

  .library-section h3 {
    margin: 0;
    font-size: 0.9rem;
    color: var(--text-secondary);
  }

  .hint-text {
    margin: 0;
    font-size: 0.85rem;
    color: var(--text-secondary);
  }

  .library-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    overflow-y: auto;
    max-height: 18rem;
  }

  .library-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.6rem;
    padding: 0.5rem 0.65rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .library-info {
    flex: 1;
    min-width: 0;
  }

  .library-name {
    font-size: 0.85rem;
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-all;
  }

  .library-meta {
    display: flex;
    gap: 0.35rem;
    font-size: 0.76rem;
    color: var(--text-secondary);
    margin-top: 0.15rem;
    flex-wrap: wrap;
    font-variant-numeric: tabular-nums;
  }

  .add-item-btn,
  .secondary-btn {
    padding: 0.35rem 0.75rem;
    min-height: 2rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    font-size: 0.83rem;
    font-weight: 600;
    cursor: pointer;
    flex-shrink: 0;
  }

  .add-item-btn:hover:not(:disabled),
  .secondary-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  button:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .modal-footer {
    display: flex;
    justify-content: flex-end;
  }
</style>
