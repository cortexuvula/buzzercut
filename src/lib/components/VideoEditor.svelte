<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { confirm, save } from '@tauri-apps/plugin-dialog';
  import { api } from '$lib/api';
  import EditorPreview from './EditorPreview.svelte';
  import ClipTimeline from './ClipTimeline.svelte';
  import ExportPanel from './ExportPanel.svelte';
  import AddClipsModal from './AddClipsModal.svelte';
  import type {
    Clip,
    EditorDraft,
    ExportPresetId,
    ExportPresetInfo,
    ExportResult,
    FramingMode,
    PreparedEditorClip,
    TimelineItem,
  } from '$lib/types';

  interface Props {
    sourceVideoPath: string;
    currentVideoClips: Clip[];
    outputDir: string | null;
    isExporting?: boolean;
    onBack: () => void;
    onToast: (message: string, type?: 'success' | 'error') => void;
  }

  let {
    sourceVideoPath,
    currentVideoClips,
    outputDir,
    isExporting = $bindable(false),
    onBack,
    onToast,
  }: Props = $props();

  let uidCounter = 0;
  function nextUid(): string {
    uidCounter += 1;
    return `item_${uidCounter}_${Date.now()}`;
  }

  let presets = $state<ExportPresetInfo[]>([]);
  let presetId = $state<ExportPresetId>('youtube_1080p');
  let framingMode = $state<FramingMode>('letterbox');
  let transitionSecs = $state(0);

  let items = $state<TimelineItem[]>([]);
  let selectedIndex = $state(0);
  let activeClipTime = $state(0);

  let isInitializing = $state(true);
  let addClipsOpen = $state(false);
  let addClipsOpener: HTMLButtonElement | null = null;
  let exportProgress = $state(0);
  let exportError = $state<string | null>(null);
  let lastExportResult = $state<ExportResult | null>(null);
  let isChoosingOutput = $state(false);
  let isLeaving = $state(false);
  let exportTask: Promise<void> | null = null;
  let assetsReleased = false;

  let draftLoaded = false;
  let draftSaveTimer: ReturnType<typeof setTimeout> | null = null;
  let pendingDraft: EditorDraft | null = null;
  let latestDraft: EditorDraft | null = null;
  let draftWrite = Promise.resolve();

  function stripVerbatimPrefix(path: string): string {
    if (path.startsWith('\\\\?\\UNC\\') || path.startsWith('\\\\?\\unc\\')) {
      return `\\\\${path.slice(8)}`;
    }
    if (path.startsWith('\\\\?\\')) {
      return path.slice(4);
    }
    return path;
  }

  const activePreset = $derived(
    presets.find((p) => p.id === presetId) ?? null
  );

  const hasMissingClips = $derived(items.some((item) => item.clip.missing));

  const existingPaths = $derived(
    new Set(items.map((item) => stripVerbatimPrefix(item.clip.source_path)))
  );

  const existingClipIds = $derived(
    new Set(
      items
        .map((item) => item.clip.clip_id)
        .filter((id): id is number => id !== null)
    )
  );

  // Mirror backend `GE2` clamped transition math for accurate UI duration preview
  const estimatedTotalDuration = $derived.by(() => {
    const playable = items
      .filter((i) => !i.clip.missing)
      .map((i) => Math.max(0, i.trim_end - i.trim_start));
    if (playable.length === 0) return 0;
    let sum = playable.reduce((a, b) => a + b, 0);
    if (playable.length > 1 && transitionSecs >= 0.1) {
      for (let i = 0; i < playable.length - 1; i++) {
        const eff = Math.min(transitionSecs, playable[i] * 0.4, playable[i + 1] * 0.4);
        if (eff >= 0.1) {
          sum -= eff;
        }
      }
    }
    return Math.max(0, sum);
  });

  function scheduleDraftSave() {
    if (!draftLoaded) return;
    pendingDraft = {
      source_video_path: sourceVideoPath || '__global__',
      items: items.map((item) => ({
        clip_id: item.clip.clip_id,
        source_path: item.clip.source_path,
        trim_start: item.trim_start,
        trim_end: item.trim_end,
      })),
      preset_id: presetId,
      framing_mode: framingMode,
      transition_secs: transitionSecs,
    };
    latestDraft = pendingDraft;
    if (draftSaveTimer) clearTimeout(draftSaveTimer);
    draftSaveTimer = setTimeout(() => {
      flushDraft().catch((err) => {
        console.error('Failed to auto-save editor draft:', err);
      });
    }, 350);
  }

  function flushDraft(): Promise<void> {
    if (draftSaveTimer) clearTimeout(draftSaveTimer);
    draftSaveTimer = null;
    const draft = pendingDraft;
    if (draft) {
      pendingDraft = null;
      draftWrite = draftWrite.catch(() => {}).then(async () => {
        try {
          await api.saveEditorDraft(draft);
        } catch (err) {
          if (latestDraft === draft) pendingDraft = draft;
          throw err;
        }
      });
    }
    return draftWrite;
  }

  onMount(() => {
    let mounted = true;
    const unlisteners: UnlistenFn[] = [];

    const registerListener = <T>(eventName: string, handler: (payload: T) => void) => {
      listen<T>(eventName, (event) => {
        if (!mounted || !isExporting) return;
        handler(event.payload);
      })
        .then((unlisten) => {
          if (!mounted) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch((err) => {
          console.error(`Failed to listen for ${eventName}:`, err);
        });
    };

    registerListener<number>('export-started', () => {
      if (!mounted || !isExporting) return;
      exportProgress = 0;
      exportError = null;
    });

    registerListener<number>('export-progress', (pct) => {
      if (!mounted || !isExporting) return;
      if (Number.isFinite(pct)) {
        exportProgress = Math.max(0, Math.min(100, pct));
      }
    });

    registerListener<ExportResult>('export-completed', () => {
      if (!mounted || !isExporting) return;
      exportProgress = 100;
    });

    registerListener<string>('export-failed', () => {
      if (!mounted || !isExporting) return;
    });

    registerListener<void>('export-cancelled', () => {
      if (!mounted || !isExporting) return;
      exportProgress = 0;
    });

    (async () => {
      try {
        const loadedPresets = await api.getExportPresets();
        if (!mounted || isLeaving) return;
        presets = loadedPresets;

        const savedDraft = await api.loadEditorDraft(sourceVideoPath || null);
        if (!mounted || isLeaving) return;

        if (savedDraft) {
          presetId = savedDraft.preset_id;
          framingMode = savedDraft.framing_mode;
          transitionSecs = savedDraft.transition_secs;
          items = savedDraft.items.map((entry) => ({
            uid: nextUid(),
            clip: entry.clip,
            trim_start: entry.trim_start,
            trim_end: entry.trim_end,
          }));
        } else if (currentVideoClips.length > 0) {
          // Pre-populate chronologically (oldest clip first -> newest clip last)
          const chronological = [...currentVideoClips].reverse();
          const preparedItems: TimelineItem[] = [];
          for (const clip of chronological) {
            try {
              const prepared = await api.prepareEditorClip(clip.id, null);
              if (!mounted || isLeaving) return;
              preparedItems.push({
                uid: nextUid(),
                clip: prepared,
                trim_start: 0,
                trim_end: prepared.duration,
              });
            } catch (e) {
              if (!mounted || isLeaving) return;
              console.warn('Skipping unavailable clip during editor init:', clip.clip_path, e);
            }
          }
          items = preparedItems;
        }

        selectedIndex = items.length > 0 ? 0 : -1;
        draftLoaded = true;
      } catch (e) {
        if (mounted && !isLeaving) {
          onToast('Failed to initialize editor: ' + (e instanceof Error ? e.message : String(e)), 'error');
        }
      } finally {
        if (mounted) {
          isInitializing = false;
        }
      }
    })();

    return () => {
      mounted = false;
      if (draftSaveTimer || pendingDraft) {
        flushDraft().catch((err) => console.error('Failed to auto-save editor draft:', err));
      }
      if (!assetsReleased && !isExporting) {
        api.releaseEditorAssets().catch((err) => {
          console.error('Failed to release editor preview assets:', err);
        });
      }
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  });

  function handleSelectPreset(preset: ExportPresetInfo) {
    presetId = preset.id;
    framingMode = preset.default_framing;
    scheduleDraftSave();
  }

  function handleSelectFraming(mode: FramingMode) {
    framingMode = mode;
    scheduleDraftSave();
  }

  function handleSelectTransition(secs: number) {
    transitionSecs = secs;
    scheduleDraftSave();
  }

  function handleAddClip(clip: PreparedEditorClip) {
    items = [
      ...items,
      {
        uid: nextUid(),
        clip,
        trim_start: 0,
        trim_end: clip.duration,
      },
    ];
    if (selectedIndex < 0) {
      selectedIndex = 0;
    }
    scheduleDraftSave();
  }

  function handleMoveClip(fromIndex: number, toIndex: number) {
    if (toIndex < 0 || toIndex >= items.length || fromIndex === toIndex) return;
    const next = [...items];
    const [moved] = next.splice(fromIndex, 1);
    next.splice(toIndex, 0, moved);
    items = next;
    if (selectedIndex === fromIndex) {
      selectedIndex = toIndex;
    } else if (fromIndex < selectedIndex && toIndex >= selectedIndex) {
      selectedIndex -= 1;
    } else if (fromIndex > selectedIndex && toIndex <= selectedIndex) {
      selectedIndex += 1;
    }
    scheduleDraftSave();
  }

  function handleRemoveClip(uid: string) {
    const idx = items.findIndex((i) => i.uid === uid);
    if (idx === -1) return;
    items = items.filter((i) => i.uid !== uid);
    if (items.length === 0) {
      selectedIndex = -1;
    } else if (selectedIndex >= items.length) {
      selectedIndex = items.length - 1;
    } else if (idx < selectedIndex) {
      selectedIndex -= 1;
    }
    scheduleDraftSave();
  }

  function handleUpdateTrim(uid: string, trimStart: number, trimEnd: number) {
    items = items.map((item) =>
      item.uid === uid ? { ...item, trim_start: trimStart, trim_end: trimEnd } : item
    );
    scheduleDraftSave();
  }

  function computeDefaultSavePath(): string {
    const suffix = activePreset?.filename_suffix ?? 'highlights';
    const rawBase = stripVerbatimPrefix(sourceVideoPath || items[0]?.clip.source_path || 'highlights.mp4');
    const fileName = rawBase.split(/[\\/]/).pop() ?? 'highlights.mp4';
    const stem = fileName.replace(/\.[^.]+$/, '') || 'highlights';
    const suggestedFile = `${stem}_highlights_${suffix}.mp4`;

    let baseDir = stripVerbatimPrefix(outputDir?.trim() || '');
    if (!baseDir) {
      const refPath = stripVerbatimPrefix(sourceVideoPath || items[0]?.clip.source_path || '');
      const lastSep = Math.max(refPath.lastIndexOf('/'), refPath.lastIndexOf('\\'));
      if (lastSep > 0) {
        baseDir = refPath.slice(0, lastSep);
      } else if (lastSep === 0 && refPath.startsWith('/')) {
        baseDir = '/';
      }
    }

    if (!baseDir) return suggestedFile;
    const isWindowsPath =
      /^[A-Za-z]:$/.test(baseDir) || (baseDir.includes('\\') && !baseDir.includes('/'));
    const sep = isWindowsPath ? '\\' : '/';
    return baseDir.endsWith('/') || baseDir.endsWith('\\')
      ? `${baseDir}${suggestedFile}`
      : `${baseDir}${sep}${suggestedFile}`;
  }

  function handleStartExport() {
    if (exportTask || isLeaving || items.length === 0 || hasMissingClips) return;
    exportTask = runExport().finally(() => { exportTask = null; });
  }

  async function runExport() {
    exportError = null;
    lastExportResult = null;

    isChoosingOutput = true;
    try {
      const targetPath = await save({
        title: 'Export Highlight Video',
        defaultPath: computeDefaultSavePath(),
        filters: [{ name: 'MP4 Video', extensions: ['mp4'] }],
      });
      if (!targetPath || items.length === 0 || hasMissingClips) return;

      isChoosingOutput = false;
      isExporting = true;
      exportProgress = 0;
      const result = await api.exportVideo({
        clips: items.map((item) => ({
          asset_id: item.clip.asset_id,
          trim_start: item.trim_start,
          trim_end: item.trim_end,
        })),
        preset_id: presetId,
        framing_mode: framingMode,
        transition_secs: transitionSecs,
        output_path: targetPath,
      });
      exportProgress = 100;
      lastExportResult = result;
      onToast('Highlight video exported successfully!', 'success');
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      if (msg === 'Export cancelled') {
        exportProgress = 0;
        onToast('Export cancelled', 'success');
      } else {
        exportError = msg;
        onToast('Export failed: ' + msg, 'error');
      }
    } finally {
      isChoosingOutput = false;
      isExporting = false;
    }
  }

  async function handleCancelExport() {
    try {
      await api.cancelExport();
    } catch (e) {
      console.error('Failed to cancel export:', e);
    }
  }

  async function handleBackClick() {
    if (isLeaving || isChoosingOutput) return;
    isLeaving = true;
    try {
      if (isExporting) {
        const proceed = await confirm(
          'An export is currently in progress. Cancel the export and return to Clipping?',
          { title: 'Export In Progress', kind: 'warning' }
        );
        if (!proceed) return;
        await api.cancelExport();
        await exportTask;
      }
      await flushDraft();
      await api.releaseEditorAssets();
      assetsReleased = true;
      onBack();
    } catch (err) {
      onToast(`Could not return to Clipping: ${String(err)}`, 'error');
    } finally {
      isLeaving = false;
    }
  }
</script>

<div class="editor-shell">
  <header class="editor-header" inert={addClipsOpen}>
    <button type="button" class="back-btn" onclick={handleBackClick} disabled={isLeaving || isChoosingOutput}>
      ← Back to Clipping
    </button>
    <div class="header-title-group">
      <h1>Highlight Editor</h1>
      {#if sourceVideoPath}
        <span class="source-label">{sourceVideoPath.split(/[\\/]/).pop()}</span>
      {/if}
    </div>
    <div class="header-spacer"></div>
  </header>

  {#if isInitializing}
    <div class="loading-state" role="status">
      Preparing clips for editor...
    </div>
  {:else}
    <div class="editor-body" inert={addClipsOpen || isLeaving || isChoosingOutput}>
      <div class="workspace-col">
        <div class="preview-slot">
          <EditorPreview
            {items}
            {selectedIndex}
            onSelectIndex={(idx) => { selectedIndex = idx; }}
            preset={activePreset}
            {framingMode}
            {transitionSecs}
            onPlayheadChange={(t) => { activeClipTime = t; }}
          />
        </div>
        <ClipTimeline
          {items}
          {selectedIndex}
          {activeClipTime}
          disabled={isExporting || isChoosingOutput || isLeaving}
          onSelect={(idx) => { selectedIndex = idx; }}
          onMove={handleMoveClip}
          onRemove={handleRemoveClip}
          onUpdateTrim={handleUpdateTrim}
          onOpenAddClips={(opener) => {
            addClipsOpener = opener;
            addClipsOpen = true;
          }}
        />
      </div>

      <ExportPanel
        {presets}
        {presetId}
        {framingMode}
        {transitionSecs}
        totalDuration={estimatedTotalDuration}
        {hasMissingClips}
        clipCount={items.length}
        {isExporting}
        {exportProgress}
        {lastExportResult}
        {exportError}
        onSelectPreset={handleSelectPreset}
        onSelectFraming={handleSelectFraming}
        onSelectTransition={handleSelectTransition}
        onStartExport={handleStartExport}
        onCancelExport={handleCancelExport}
      />
    </div>
  {/if}

  <AddClipsModal
    bind:open={addClipsOpen}
    {existingPaths}
    {existingClipIds}
    onAddClip={handleAddClip}
    onClose={async () => {
      addClipsOpen = false;
      await tick();
      if (!addClipsOpen) addClipsOpener?.focus();
    }}
  />
</div>

<style>
  .editor-shell {
    grid-column: 1 / -1;
    grid-row: 1 / -1;
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    min-height: 0;
    height: 100%;
    overflow: hidden;
  }

  .editor-header {
    display: flex;
    align-items: center;
    gap: 1rem;
    padding: 0.45rem 0.75rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    flex-shrink: 0;
  }

  .back-btn {
    padding: 0.4rem 0.85rem;
    min-height: 2.2rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    font-size: 0.88rem;
    font-weight: 700;
    cursor: pointer;
    flex-shrink: 0;
  }

  .back-btn:hover {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .header-title-group {
    display: flex;
    align-items: baseline;
    gap: 0.65rem;
    min-width: 0;
  }

  .header-title-group h1 {
    margin: 0;
    font-size: 1.1rem;
    color: var(--accent-text);
    white-space: nowrap;
  }

  .source-label {
    font-size: 0.82rem;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .header-spacer {
    flex: 1;
  }

  .loading-state {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--text-secondary);
    font-size: 0.95rem;
  }

  .editor-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1.65fr) minmax(17rem, 1fr);
    gap: 0.75rem;
    overflow: hidden;
  }

  .workspace-col {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .preview-slot {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  @media (max-width: 56rem) {
    .editor-body {
      grid-template-columns: minmax(0, 1fr);
      overflow-y: auto;
    }
  }
</style>
