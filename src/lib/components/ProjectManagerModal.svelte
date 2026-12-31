<script lang="ts">
  import { tick } from 'svelte';
  import { confirm } from '@tauri-apps/plugin-dialog';
  import type { EditorStore } from '$lib/stores/editorStore.svelte';

  interface Props {
    open?: boolean;
    store: EditorStore;
    onClose: () => void;
    onToast: (message: string, type?: 'success' | 'error') => void;
  }

  let { open = $bindable(false), store, onClose, onToast }: Props = $props();

  let dialogEl = $state<HTMLDivElement | undefined>(undefined);
  let newName = $state('');
  let renameValue = $state('');
  let busy = $state(false);

  $effect(() => {
    if (open) {
      renameValue = store.projectName;
      newName = '';
      store.refreshProjects().catch(() => {});
      tick().then(() => {
        if (open) dialogEl?.focus();
      });
    }
  });

  async function handleCreate() {
    if (busy) return;
    busy = true;
    try {
      await store.createNewProject(newName.trim() || 'Untitled Project');
      newName = '';
      onToast('Created new project', 'success');
      onClose();
    } catch (e) {
      onToast(`Failed to create project: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      busy = false;
    }
  }

  async function handleRename() {
    if (busy || !renameValue.trim()) return;
    busy = true;
    try {
      await store.renameCurrentProject(renameValue.trim());
      onToast('Project renamed', 'success');
    } catch (e) {
      onToast(`Rename failed: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      busy = false;
    }
  }

  async function handleDuplicate() {
    if (busy) return;
    busy = true;
    try {
      await store.duplicateCurrentProject(`${store.projectName} Copy`);
      renameValue = store.projectName;
      onToast('Project duplicated', 'success');
    } catch (e) {
      onToast(`Duplicate failed: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      busy = false;
    }
  }

  async function handleSwitch(id: string) {
    if (busy || id === store.projectId) return;
    busy = true;
    try {
      await store.switchProject(id);
      onToast(`Loaded "${store.projectName}"`, 'success');
      onClose();
    } catch (e) {
      onToast(`Failed to load project: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      busy = false;
    }
  }

  async function handleDelete(id: string, name: string) {
    if (busy) return;
    const ok = await confirm(`Delete project "${name}"? Saved video clips on disk will NOT be deleted.`, {
      title: 'Delete Project',
      kind: 'warning',
    });
    if (!ok) return;
    busy = true;
    try {
      await store.deleteProject(id);
      renameValue = store.projectName;
      onToast(`Deleted "${name}"`, 'success');
    } catch (e) {
      onToast(`Failed to delete project: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      busy = false;
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key === 'Escape' && !busy) {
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
      aria-labelledby="projects-modal-title"
      tabindex="-1"
    >
      <div class="modal-header">
        <h2 id="projects-modal-title">Editor Projects</h2>
        <button type="button" class="close-btn" onclick={onClose} disabled={busy} aria-label="Close">×</button>
      </div>

      <div class="action-card">
        <span class="card-label">Active Project</span>
        <div class="inline-form">
          <input type="text" bind:value={renameValue} placeholder="Project name" disabled={busy} />
          <button type="button" class="btn" onclick={handleRename} disabled={busy || !renameValue.trim()}>
            Rename
          </button>
          <button type="button" class="btn" onclick={handleDuplicate} disabled={busy}>
            Duplicate
          </button>
        </div>
      </div>

      <div class="action-card">
        <span class="card-label">New Blank Project</span>
        <div class="inline-form">
          <input type="text" bind:value={newName} placeholder="e.g. Finals Highlight Reel" disabled={busy} />
          <button type="button" class="btn primary" onclick={handleCreate} disabled={busy}>
            + Create
          </button>
        </div>
      </div>

      <div class="project-list-wrap">
        <h3>Saved Projects ({store.projects.length})</h3>
        {#if store.projects.length === 0}
          <p class="empty-hint">No saved projects yet.</p>
        {:else}
          <ul class="project-list">
            {#each store.projects as proj (proj.id)}
              <li class="project-row" class:active={proj.id === store.projectId}>
                <div class="project-info">
                  <div class="project-name">
                    {proj.name}
                    {#if proj.id === store.projectId}
                      <span class="active-pill">Current</span>
                    {/if}
                  </div>
                  <div class="project-meta">
                    <span>{proj.clip_count} {proj.clip_count === 1 ? 'clip' : 'clips'}</span>
                    <span>·</span>
                    <span>Updated {proj.updated_at.slice(0, 16).replace('T', ' ')}</span>
                  </div>
                </div>
                <div class="row-actions">
                  {#if proj.id !== store.projectId}
                    <button type="button" class="btn" onclick={() => handleSwitch(proj.id)} disabled={busy}>
                      Open
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="btn danger"
                    onclick={() => handleDelete(proj.id, proj.name)}
                    disabled={busy}
                  >
                    Delete
                  </button>
                </div>
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      <div class="modal-footer">
        <button type="button" class="btn" onclick={onClose} disabled={busy}>Done</button>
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
    z-index: 10030;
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
    padding: 1rem 1.2rem;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    outline: none;
  }

  .modal-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }

  .modal-header h2 {
    margin: 0;
    font-size: 1.1rem;
    color: var(--accent-text);
  }

  .close-btn {
    width: 2rem;
    height: 2rem;
    min-height: auto;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: none;
    font-size: 1.3rem;
    cursor: pointer;
  }

  .action-card {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.6rem;
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }

  .card-label {
    font-size: 0.75rem;
    font-weight: 700;
    color: var(--text-secondary);
  }

  .inline-form {
    display: flex;
    gap: 0.4rem;
  }

  .inline-form input {
    flex: 1;
    padding: 0.35rem 0.55rem;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 5px;
    font-size: 0.84rem;
  }

  .project-list-wrap {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    min-height: 0;
    flex: 1;
  }

  .project-list-wrap h3 {
    margin: 0;
    font-size: 0.85rem;
    color: var(--text-secondary);
  }

  .project-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    overflow-y: auto;
    max-height: 16rem;
  }

  .project-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
    padding: 0.5rem 0.65rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .project-row.active {
    border-color: var(--accent);
    background: var(--bg-tertiary);
  }

  .project-info {
    min-width: 0;
    flex: 1;
  }

  .project-name {
    font-size: 0.86rem;
    font-weight: 700;
    display: flex;
    align-items: center;
    gap: 0.4rem;
  }

  .active-pill {
    font-size: 0.66rem;
    padding: 0.08rem 0.35rem;
    border-radius: 999px;
    background: var(--accent);
    color: var(--accent-ink);
  }

  .project-meta {
    display: flex;
    gap: 0.3rem;
    font-size: 0.74rem;
    color: var(--text-secondary);
    margin-top: 0.12rem;
  }

  .row-actions {
    display: flex;
    gap: 0.35rem;
  }

  .btn {
    padding: 0.32rem 0.65rem;
    min-height: 1.9rem;
    font-size: 0.8rem;
    font-weight: 700;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 5px;
    cursor: pointer;
  }

  .btn.primary {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .btn.danger {
    background: var(--danger);
    color: var(--danger-text);
    border-color: var(--danger-text);
  }

  .empty-hint {
    margin: 0;
    font-size: 0.82rem;
    color: var(--text-secondary);
  }

  .modal-footer {
    display: flex;
    justify-content: flex-end;
  }
</style>
