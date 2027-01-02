<script lang="ts">
  import type { EditorProjectSummary, RecentVideoEntry } from '$lib/types';

  interface Props {
    recentVideos: RecentVideoEntry[];
    projects: EditorProjectSummary[];
    totalClipCount: number;
    isOpening: boolean;
    isLoadingOverview: boolean;
    onOpenVideo: () => void;
    onResumeVideo: (videoPath: string) => void;
    onRemoveRecentVideo: (videoPath: string) => void;
    onOpenProject: (projectId: string) => void;
    onNewEditorProject: () => void;
    onContinueLatestEditor: () => void;
  }

  let {
    recentVideos, projects, totalClipCount, isOpening, isLoadingOverview,
    onOpenVideo, onResumeVideo, onRemoveRecentVideo, onOpenProject,
    onNewEditorProject, onContinueLatestEditor,
  }: Props = $props();

  const hasHistory = $derived(recentVideos.length > 0 || projects.length > 0 || totalClipCount > 0);

  function formatTime(seconds: number): string {
    const whole = Number.isFinite(seconds) ? Math.max(0, Math.floor(seconds)) : 0;
    const minutes = Math.floor(whole / 60);
    const remainder = String(whole % 60).padStart(2, '0');
    return minutes >= 60
      ? `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}:${remainder}`
      : `${minutes}:${remainder}`;
  }

  function formatDate(timestamp: string): string {
    const date = new Date(timestamp);
    if (!Number.isFinite(date.getTime())) return 'Recently';
    return date.toLocaleString(undefined, {
      month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit',
      ...(date.getFullYear() !== new Date().getFullYear() ? { year: 'numeric' as const } : {}),
    });
  }

  function basename(path: string): string {
    return path.split(/[\\/]/).pop() || path;
  }
</script>

<div class="start-hub" class:first-visit={!hasHistory} aria-busy={isLoadingOverview}>
  {#if !hasHistory}
    <div class="brand-empty">
      <img class="brand-logo" src="/logo.svg" alt="" aria-hidden="true" width="112" height="112" />
      <h1 class="brand-name">BuzzerCut</h1>
      <p class="brand-tagline">Watch the game. Keep the moments.</p>
      <p class="empty-status">No video loaded</p>
      <button type="button" class="empty-cue" onclick={onOpenVideo} disabled={isOpening}>
        <span class="keycap" aria-hidden="true">O</span>
        <span>Press O to open a video file</span>
      </button>
      <button type="button" class="empty-editor" onclick={onNewEditorProject} disabled={isOpening}>
        Open Video Editor
      </button>
    </div>
  {:else}
    <header class="hub-header">
      <div class="hub-brand">
        <img src="/logo.svg" alt="" aria-hidden="true" width="40" height="40" />
        <div>
          <h1>BuzzerCut</h1>
          <p>Pick up where you left off, or start something new</p>
        </div>
      </div>
      <div class="quick-actions">
        <button type="button" class="primary" onclick={onOpenVideo} disabled={isOpening}>Open Video (O)</button>
        {#if projects.length > 0}
          <button type="button" onclick={onContinueLatestEditor} disabled={isOpening}>Continue Editing</button>
          <button type="button" onclick={onNewEditorProject} disabled={isOpening}>New Project</button>
        {:else}
          <button type="button" onclick={onNewEditorProject} disabled={isOpening}>Open Editor</button>
        {/if}
      </div>
    </header>

    {#if recentVideos.length > 0}
      <section aria-labelledby="recent-videos-heading">
        <h2 id="recent-videos-heading">Continue Clipping</h2>
        <ul class="history-list">
          {#each recentVideos as entry (entry.video_path)}
            <li class="history-card">
              <div class="history-info">
                <h3 title={entry.video_path}>{entry.file_name}</h3>
                <div class="metadata">
                  <span class="badge">{entry.clip_count} {entry.clip_count === 1 ? 'clip' : 'clips'}</span>
                  <span>
                    {#if entry.last_position >= 1 && entry.duration > 0}
                      {formatTime(entry.last_position)} / {formatTime(entry.duration)}
                    {:else if entry.duration > 0}
                      {formatTime(entry.duration)}
                    {:else}
                      Ready to clip
                    {/if}
                  </span>
                  <span title={entry.last_opened_at}>{formatDate(entry.last_opened_at)}</span>
                  {#if !entry.exists}
                    <span class="badge missing" title="File was moved, renamed, or on an unmounted drive. Its saved clips remain available in the sidebar.">Missing file</span>
                  {/if}
                </div>
              </div>
              <div class="card-actions">
                <button type="button" onclick={() => onResumeVideo(entry.video_path)} disabled={!entry.exists || isOpening}>Resume</button>
                <button type="button" class="remove-button" onclick={() => onRemoveRecentVideo(entry.video_path)} disabled={isOpening} aria-label="Remove from recent videos" title="Remove from recent list (keeps saved clips)">×</button>
              </div>
            </li>
          {/each}
        </ul>
      </section>
    {/if}

    {#if projects.length > 0}
      <section aria-labelledby="editor-projects-heading">
        <h2 id="editor-projects-heading">Continue Editing</h2>
        <ul class="history-list">
          {#each projects as proj (proj.id)}
            <li class="history-card">
              <div class="history-info">
                <h3>{proj.name}</h3>
                <div class="metadata">
                  <span class="badge">{proj.clip_count} {proj.clip_count === 1 ? 'clip' : 'clips'}</span>
                  {#if proj.source_video_path}
                    <span class="source-name" title={proj.source_video_path}>{basename(proj.source_video_path)}</span>
                  {/if}
                  <span title={proj.updated_at}>{formatDate(proj.updated_at)}</span>
                </div>
              </div>
              <button type="button" onclick={() => onOpenProject(proj.id)} disabled={isOpening}>Open</button>
            </li>
          {/each}
        </ul>
      </section>
    {/if}

    {#if totalClipCount > 0 && recentVideos.length === 0 && projects.length === 0}
      <p class="saved-clips-callout">
        Your {totalClipCount} saved {totalClipCount === 1 ? 'clip is' : 'clips are'} ready in the sidebar.
        Edit them or assemble them into a highlight video.
      </p>
    {/if}
  {/if}
</div>

<style>
  .start-hub {
    width: 100%;
    height: 100%;
    overflow-y: auto;
    box-sizing: border-box;
    padding: clamp(1rem, 3vw, 2rem);
    color: var(--text-primary);
  }

  .first-visit { display: flex; }
  .brand-empty { margin: auto; width: 100%; text-align: center; display: flex; flex-direction: column; align-items: center; }
  .brand-logo { width: clamp(72px, 14vh, 112px); height: auto; margin-bottom: 1.1rem; }
  .brand-name { font-size: clamp(2rem, 5vw, 2.75rem); font-weight: 800; line-height: 0.95; letter-spacing: -0.02em; }
  .brand-tagline { margin: 0.6rem 0 0; font-size: 1rem; line-height: 1.5; color: var(--text-secondary); }
  .empty-status { margin: 1rem 0 0; font-size: 0.75rem; font-weight: 700; letter-spacing: 0.12em; text-transform: uppercase; color: var(--text-secondary); }
  .empty-cue { display: flex; align-items: center; gap: 0.75rem; margin-top: 1.25rem; padding: 0.6rem 1rem; text-align: left; }
  .keycap { display: inline-flex; align-items: center; justify-content: center; min-width: 2.5rem; height: 2.5rem; box-sizing: border-box; background: var(--bg-tertiary); border: 1px solid var(--border-control); border-bottom-width: 3px; border-radius: 0.375rem; font-size: 1.25rem; font-weight: 800; flex-shrink: 0; }
  .empty-editor { margin-top: 0.75rem; background: transparent; font-size: 0.875rem; }
  h1 { margin: 0; font-family: 'Arial Narrow', 'Roboto Condensed', 'Helvetica Neue', Arial, sans-serif; }
  .hub-header { display: flex; align-items: flex-start; justify-content: space-between; flex-wrap: wrap; gap: 1.25rem; margin-bottom: 2rem; }
  .hub-brand { display: flex; align-items: center; gap: 0.75rem; min-width: 0; }
  .hub-brand img { flex-shrink: 0; }
  .hub-brand h1 { font-size: 1.625rem; letter-spacing: -0.025em; }
  .hub-brand p { margin: 0.25rem 0 0; font-size: 0.875rem; color: var(--text-secondary); line-height: 1.5; }
  .quick-actions, .card-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 0.5rem; }
  section + section { margin-top: 1.75rem; }
  h2 { font-size: 1rem; margin: 0 0 0.75rem; }
  .history-list { list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 0.65rem; }
  .history-card { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 0.75rem; padding: 0.9rem; background: var(--bg-secondary); border: 1px solid var(--border); border-radius: 8px; }
  .history-info { flex: 1 1 12rem; min-width: 0; }
  h3 { margin: 0 0 0.5rem; font-size: 0.9375rem; font-weight: 650; overflow-wrap: anywhere; }
  .metadata { display: flex; align-items: center; flex-wrap: wrap; gap: 0.4rem 0.75rem; font-size: 0.75rem; color: var(--text-secondary); font-variant-numeric: tabular-nums; }
  .badge { padding: 0.2rem 0.4rem; background: var(--bg-tertiary); border-radius: 4px; }
  .missing { background: var(--danger); color: var(--danger-text); }
  .source-name { overflow-wrap: anywhere; min-width: 0; }
  .saved-clips-callout { margin: 0; padding: 1rem; line-height: 1.6; background: var(--bg-secondary); border: 1px solid var(--border); border-radius: 8px; color: var(--text-secondary); }
  button { font-family: inherit; font-size: 0.875rem; font-weight: 600; min-height: 2.5rem; padding: 0.5rem 0.8rem; background: var(--bg-tertiary); color: var(--text-primary); border: 1px solid var(--border-control); border-radius: 6px; cursor: pointer; box-sizing: border-box; }
  button:hover:not(:disabled) { background: var(--bg-hover); border-color: var(--accent-text); }
  button:active:not(:disabled) { transform: translateY(1px); }
  button.primary { background: var(--accent); color: var(--accent-ink); border-color: var(--accent); font-weight: 800; }
  button.primary:hover:not(:disabled) { background: var(--accent-hover); border-color: var(--accent-hover); }
  button.primary:active:not(:disabled) { background: var(--accent-active); }
  button:focus-visible { outline: 2px solid var(--ring); outline-offset: 2px; }
  button:disabled { opacity: 0.5; cursor: not-allowed; }
  .remove-button { background: transparent; border-color: transparent; padding: 0.25rem 0.6rem; font-size: 1.25rem; color: var(--text-secondary); }
  .remove-button:hover:not(:disabled) { background: var(--danger); color: var(--danger-text); border-color: transparent; }
  @media (max-height: 620px) {
    .brand-logo { width: 72px; margin-bottom: 0.75rem; }
    .brand-name { font-size: 2.125rem; }
    .empty-cue { margin-top: 1rem; }
  }
</style>
