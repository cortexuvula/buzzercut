<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { confirm, open as openFileDialog, save } from '@tauri-apps/plugin-dialog';
  import { api } from '$lib/api';
  import { EditorStore } from '$lib/stores/editorStore.svelte';
  import { buildExportOverlaySpecs } from '$lib/editor/overlayRenderer';
  import {
    clampTrimEdit,
    segmentClipTimeAtReelTime,
    snapEndToDuration,
  } from '$lib/editor/timelineMath';
  import EditorPreview from './EditorPreview.svelte';
  import TimelineWorkspace from './TimelineWorkspace.svelte';
  import VoiceoverRecorderBar from './VoiceoverRecorderBar.svelte';
  import InspectorPanel from './InspectorPanel.svelte';
  import ExportPanel from './ExportPanel.svelte';
  import AddClipsModal from './AddClipsModal.svelte';
  import ProjectManagerModal from './ProjectManagerModal.svelte';
  import type { EditorLaunchRequest, ExportResult } from '$lib/types';

  interface Props {
    launchRequest: EditorLaunchRequest;
    backLabel?: string;
    outputDir: string | null;
    isExporting?: boolean;
    onBack: () => void;
    onToast: (message: string, type?: 'success' | 'error') => void;
  }

  let {
    launchRequest,
    backLabel = '← Clipping',
    outputDir,
    isExporting = $bindable(false),
    onBack,
    onToast,
  }: Props = $props();

  const store = new EditorStore();

  let isInitializing = $state(true);
  let initializationError = $state<string | null>(null);
  let addClipsOpen = $state(false);
  let projectsOpen = $state(false);
  let addClipsOpener: HTMLButtonElement | null = null;
  let rightTab = $state<'inspector' | 'export'>('inspector');

  let exportProgress = $state(0);
  let exportError = $state<string | null>(null);
  let lastExportResult = $state<ExportResult | null>(null);
  let cancelRequested = $state(false);
  let isChoosingOutput = $state(false);
  let isLeaving = $state(false);
  let exportTask: Promise<void> | null = null;
  let assetsReleased = false;
  let lastProjectId: string | null = null;
  let voiceoverOpen = $state(false);
  let editorPreview = $state<{ unlockAudio: () => void } | undefined>(undefined);
  let voiceoverRecorder = $state<{
    cancelRecording: () => Promise<void>;
    stopAndSave: () => Promise<void>;
  } | undefined>(undefined);
  const isVoiceoverBusy = $derived(store.voiceoverState !== 'idle');

  $effect(() => {
    const pid = store.projectId;
    if (lastProjectId !== null && pid !== lastProjectId) {
      lastExportResult = null;
      exportError = null;
      exportProgress = 0;
      initializationError = null;
    }
    lastProjectId = pid;
  });

  function stripVerbatimPrefix(path: string): string {
    if (path.startsWith('\\\\?\\UNC\\') || path.startsWith('\\\\?\\unc\\')) {
      return `\\\\${path.slice(8)}`;
    }
    if (path.startsWith('\\\\?\\')) {
      return path.slice(4);
    }
    return path;
  }

  const existingPaths = $derived(
    new Set(store.clips.map((item) => stripVerbatimPrefix(item.clip.source_path)))
  );

  const existingClipIds = $derived(
    new Set(
      store.clips
        .map((item) => item.clip.clip_id)
        .filter((id): id is number => id !== null)
    )
  );

  const modalOrBusy = $derived(
    addClipsOpen || projectsOpen || isExporting || isChoosingOutput || isLeaving || isVoiceoverBusy
  );

  async function cancelActiveVoiceover() {
    if (!isVoiceoverBusy) return;
    if (voiceoverRecorder) {
      await voiceoverRecorder.cancelRecording();
    } else {
      store.isPlaying = false;
      store.shuttleRate = 1;
      await api.cancelVoiceoverRecording();
      store.reelTime = store.voiceoverStartTime;
      store.voiceoverState = 'idle';
      store.voiceoverElapsed = 0;
      store.voiceoverClockOriginMs = null;
    }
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
      exportProgress = 0;
      exportError = null;
      if (cancelRequested) {
        api.cancelExport().catch((err) => {
          console.error('Deferred export cancel failed:', err);
        });
      }
    });

    registerListener<number>('export-progress', (pct) => {
      if (Number.isFinite(pct)) {
        exportProgress = Math.max(0, Math.min(100, pct));
      }
      if (cancelRequested) {
        api.cancelExport().catch(() => {});
      }
    });

    registerListener<ExportResult>('export-completed', () => {
      exportProgress = 100;
    });

    registerListener<string>('export-failed', () => {});

    registerListener<void>('export-cancelled', () => {
      exportProgress = 0;
    });

    // Flush any pending debounced project save when the desktop window is closing.
    listen<void>('app-closing', () => {
      if (!mounted) return;
      isLeaving = true;
      store.flushSave().catch((err) => {
        console.error('Failed to flush project save on close:', err);
      });
      cancelActiveVoiceover().catch((err) => {
        console.error('Failed to cancel voiceover on close:', err);
      });
    })
      .then((unlisten) => {
        if (!mounted) {
          unlisten();
        } else {
          unlisteners.push(unlisten);
        }
      })
      .catch((err) => {
        console.error('Failed to listen for app-closing:', err);
      });

    const handlePageHide = () => {
      store.flushSave().catch(() => {});
      cancelActiveVoiceover().catch(() => {});
    };
    window.addEventListener('pagehide', handlePageHide);

    (async () => {
      try {
        await store.initialize(launchRequest, () => !mounted || isLeaving);
      } catch (e) {
        if (mounted && !isLeaving) {
          initializationError = e instanceof Error ? e.message : String(e);
          onToast(
            'Failed to initialize editor: ' + initializationError,
            'error'
          );
        }
      } finally {
        if (mounted) {
          isInitializing = false;
        }
      }
    })();

    // Guarded NLE keyboard shortcuts (`GE8`): strictly disabled in inputs, modals, active drags, or active exports
    const handleKeydown = (e: KeyboardEvent) => {
      const target = e.target;
      const typingText = target instanceof HTMLElement && (
        target instanceof HTMLTextAreaElement ||
        (target instanceof HTMLInputElement && !['checkbox', 'radio', 'button', 'submit', 'range'].includes(target.type)) ||
        target.isContentEditable || target.closest('[contenteditable="true"], [contenteditable=""]')
      );
      if (isVoiceoverBusy) {
        if (typingText || target instanceof HTMLSelectElement) return;
        const isCheckbox = target instanceof HTMLInputElement && target.type === 'checkbox';
        // Preserve Space toggling on the monitor checkbox while still allowing Enter/Escape.
        if (isCheckbox && e.key === ' ') return;
        if (target instanceof HTMLInputElement && !isCheckbox) return;

        const mod = e.metaKey || e.ctrlKey;
        const keyLower = e.key.toLowerCase();
        const focusedButton = target instanceof HTMLElement ? target.closest('button') : null;
        // Preserve native Enter/Space activation on enabled buttons other than Stop & Save
        // (e.g. Discard, ← Clipping, Inspector/Export tabs).
        const isOtherEnabledButton = Boolean(
          focusedButton &&
          !focusedButton.disabled &&
          !focusedButton.classList.contains('save-btn')
        );
        const isSaveKey =
          !mod &&
          !e.altKey &&
          (e.key === ' ' || e.key === 'Enter') &&
          store.voiceoverState === 'recording' &&
          !isOtherEnabledButton;
        const isCancelKey =
          e.key === 'Escape' &&
          ['countdown', 'starting', 'recording'].includes(store.voiceoverState);
        const isBlockedNleKey =
          (mod && keyLower === 'z') ||
          (!mod && !e.altKey && (
            (e.key === ' ' && !isOtherEnabledButton) ||
            ['j', 'k', 'l', 's', 'i', 'o', 'delete', 'backspace', '+', '=', '-'].includes(keyLower)
          ));

        if (isSaveKey || e.key === 'Escape' || isBlockedNleKey) {
          e.preventDefault();
          e.stopPropagation();
        }
        if (e.repeat || isLeaving) return;
        if (isSaveKey) {
          void voiceoverRecorder?.stopAndSave();
        } else if (isCancelKey) {
          void cancelActiveVoiceover().catch((cause) => onToast(`Could not discard voiceover: ${String(cause)}`, 'error'));
        }
        return;
      }
      if (modalOrBusy || store.isPointerDragging) return;
      if (target instanceof HTMLElement && target.closest('[data-voiceover-recorder]')) return;
      if (
        target instanceof HTMLElement &&
        (target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement ||
          target instanceof HTMLSelectElement ||
          target.isContentEditable ||
          target.closest('[contenteditable="true"], [contenteditable=""]'))
      ) {
        return;
      }

      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === 'z') {
        e.preventDefault();
        if (e.shiftKey) {
          store.redo();
        } else {
          store.undo();
        }
        return;
      }

      if (mod || e.altKey) return;
      const key = e.key.toLowerCase();

      if (e.key === ' ') {
        e.preventDefault();
        if (store.isPlaying) {
          store.isPlaying = false;
          store.shuttleRate = 1;
        } else if (store.clips.length > 0) {
          if (store.reelTime >= store.totalDuration - 0.02) store.reelTime = 0;
          store.shuttleRate = 1;
          store.isPlaying = true;
        }
      } else if (key === 'j') {
        e.preventDefault();
        if (store.clips.length > 0) {
          store.shuttleRate = store.isPlaying && store.shuttleRate < 0 ? Math.max(-4, store.shuttleRate * 2) : -1;
          store.isPlaying = true;
        }
      } else if (key === 'k') {
        e.preventDefault();
        store.isPlaying = false;
        store.shuttleRate = 1;
      } else if (key === 'l') {
        e.preventDefault();
        if (store.clips.length > 0) {
          store.shuttleRate = store.isPlaying && store.shuttleRate > 0 ? Math.min(4, store.shuttleRate * 2) : 1;
          store.isPlaying = true;
        }
      } else if (key === 's') {
        e.preventDefault();
        if (store.canSplitAtPlayhead) {
          store.splitAtPlayhead();
        }
      } else if (key === 'i' || key === 'o') {
        const clip = store.selectedClip;
        if (!clip || clip.clip.missing) return;
        const seg = store.layout.segments.find((s) => s.uid === clip.uid);
        if (!seg || seg.missing || seg.duration <= 0) return;
        if (store.reelTime < seg.startTime - 1e-6 || store.reelTime > seg.endTime + 1e-6) return;
        e.preventDefault();
        const clipSourceTime = segmentClipTimeAtReelTime(seg, store.reelTime);
        if (key === 'i') {
          const rounded = Math.round(clipSourceTime * 100) / 100;
          const clamped = clampTrimEdit(
            rounded,
            clip.trim_end,
            clip.clip.duration,
            true,
            clip.speed
          );
          if (clamped.trim_start !== clip.trim_start) {
            store.updateClip(clip.uid, { trim_start: clamped.trim_start });
            const updatedSeg = store.layout.segments.find((s) => s.uid === clip.uid);
            if (updatedSeg) {
              store.reelTime = updatedSeg.startTime;
            }
          }
        } else {
          const snapped = snapEndToDuration(clipSourceTime, clip.clip.duration);
          const clamped = clampTrimEdit(
            clip.trim_start,
            snapped,
            clip.clip.duration,
            false,
            clip.speed
          );
          if (clamped.trim_end !== clip.trim_end) {
            store.updateClip(clip.uid, { trim_end: clamped.trim_end });
            const updatedSeg = store.layout.segments.find((s) => s.uid === clip.uid);
            if (updatedSeg) {
              store.reelTime = updatedSeg.endTime;
            }
          }
        }
      } else if (e.key === 'Delete' || e.key === 'Backspace') {
        if (store.selection) {
          e.preventDefault();
          store.deleteSelection();
        }
      } else if (e.key === '+' || e.key === '=') {
        e.preventDefault();
        store.zoom = Math.min(4, Math.round((store.zoom + 0.25) * 100) / 100);
      } else if (e.key === '-') {
        e.preventDefault();
        store.zoom = Math.max(0.25, Math.round((store.zoom - 0.25) * 100) / 100);
      }
    };

    window.addEventListener('keydown', handleKeydown, true);

    return () => {
      mounted = false;
      window.removeEventListener('keydown', handleKeydown, true);
      window.removeEventListener('pagehide', handlePageHide);
      store.flushSave().catch((err) => console.error('Failed to auto-save project on exit:', err));
      const voiceoverCleanup = cancelActiveVoiceover();
      voiceoverCleanup.catch((err) => console.error('Failed to cancel voiceover on exit:', err));
      if (!assetsReleased && !isExporting) {
        voiceoverCleanup.catch(() => {}).then(() => api.releaseEditorAssets()).catch((err) => {
          console.error('Failed to release editor preview assets:', err);
        });
      }
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  });

  async function handleAddAudio(trackIndex: 0 | 1) {
    if (modalOrBusy) return;
    isChoosingOutput = true;
    try {
      const selected = await openFileDialog({
        multiple: false,
        filters: [
          { name: 'Audio', extensions: ['mp3', 'wav', 'm4a', 'aac', 'flac', 'ogg', 'opus'] },
        ],
      });
      if (typeof selected !== 'string') return;
      const prepared = await api.prepareEditorAudio(selected);
      store.addAudioClip(prepared, trackIndex);
      rightTab = 'inspector';
      onToast(`Added audio "${prepared.file_name}" to A${trackIndex + 1}`, 'success');
    } catch (e) {
      onToast(`Failed to import audio: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      isChoosingOutput = false;
    }
  }

  async function handleAddImageOverlay() {
    if (modalOrBusy) return;
    isChoosingOutput = true;
    try {
      const selected = await openFileDialog({
        multiple: false,
        filters: [{ name: 'Image', extensions: ['png', 'jpg', 'jpeg', 'webp', 'gif'] }],
      });
      if (typeof selected !== 'string') return;
      const prepared = await api.prepareEditorImage(selected);
      store.addOverlay('image', prepared);
      rightTab = 'inspector';
      onToast(`Added logo overlay "${prepared.file_name}"`, 'success');
    } catch (e) {
      onToast(`Failed to import image: ${e instanceof Error ? e.message : String(e)}`, 'error');
    } finally {
      isChoosingOutput = false;
    }
  }

  function computeDefaultSavePath(ext: 'mp4' | 'webm'): string {
    const suffix = store.activePreset?.filename_suffix ?? 'highlights';
    const rawBase = stripVerbatimPrefix(
      store.sourceVideoPath || store.clips[0]?.clip.source_path || 'highlights.mp4'
    );
    const fileName = rawBase.split(/[\\/]/).pop() ?? 'highlights.mp4';
    const stem = fileName.replace(/\.[^.]+$/, '') || 'highlights';
    const suggestedFile = `${stem}_highlights_${suffix}.${ext}`;

    let baseDir = stripVerbatimPrefix(outputDir?.trim() || '');
    if (!baseDir) {
      const refPath = stripVerbatimPrefix(store.sourceVideoPath || store.clips[0]?.clip.source_path || '');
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

  const KNOWN_CONTAINER_EXTENSIONS = new Set([
    'mp4',
    'm4v',
    'webm',
    'mkv',
    'mov',
    'avi',
    'ts',
    'ogg',
    'ogv',
  ]);

  function ensureExportExtension(path: string, ext: 'mp4' | 'webm'): string {
    const lastSep = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
    const dir = lastSep >= 0 ? path.slice(0, lastSep + 1) : '';
    const fileName = lastSep >= 0 ? path.slice(lastSep + 1) : path;
    const dotIdx = fileName.lastIndexOf('.');
    if (dotIdx > 0) {
      const currentExt = fileName.slice(dotIdx + 1).toLowerCase();
      if (currentExt === ext) return path;
      if (KNOWN_CONTAINER_EXTENSIONS.has(currentExt)) {
        return `${dir}${fileName.slice(0, dotIdx)}.${ext}`;
      }
    }
    return `${path}.${ext}`;
  }

  function summarizeExportError(msg: string): string {
    const compact = msg
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean)[0] ?? msg.trim();
    const maxLen = 180;
    return compact.length > maxLen ? `${compact.slice(0, maxLen - 1)}…` : compact;
  }

  function handleStartExport() {
    if (exportTask || isLeaving || isVoiceoverBusy || store.clips.length === 0 || store.hasMissingAssets) return;
    exportTask = runExport().finally(() => {
      exportTask = null;
    });
  }

  async function runExport() {
    exportError = null;
    lastExportResult = null;
    cancelRequested = false;
    store.isPlaying = false;

    const ext: 'mp4' | 'webm' =
      store.customExportEnabled && store.customExport.container === 'webm' ? 'webm' : 'mp4';

    isChoosingOutput = true;
    try {
      const chosenPath = await save({
        title: 'Export Highlight Video',
        defaultPath: computeDefaultSavePath(ext),
        filters: [
          ext === 'webm'
            ? { name: 'WebM Video', extensions: ['webm'] }
            : { name: 'MP4 Video', extensions: ['mp4'] },
        ],
      });
      if (!chosenPath || store.clips.length === 0 || store.hasMissingAssets) return;

      const targetPath = ensureExportExtension(chosenPath, ext);
      isChoosingOutput = false;
      isExporting = true;
      exportProgress = 0;

      if (cancelRequested) {
        exportProgress = 0;
        onToast('Export cancelled', 'success');
        return;
      }

      const dims = store.getEstimatedExportDimensions();
      const overlaySpecs = await buildExportOverlaySpecs(store.overlays, dims.width, dims.height);

      if (cancelRequested) {
        exportProgress = 0;
        onToast('Export cancelled', 'success');
        return;
      }

      const result = await api.exportNleVideo({
        clips: store.clips.map((item) => ({
          asset_id: item.clip.asset_id,
          trim_start: item.trim_start,
          trim_end: item.trim_end,
          speed: item.speed,
          volume: item.volume,
          muted: item.muted,
          audio_fade_in: item.audio_fade_in,
          audio_fade_out: item.audio_fade_out,
          rotation: item.rotation,
          flip_h: item.flip_h,
          flip_v: item.flip_v,
          crop: item.crop,
          color: item.color,
        })),
        transitions: store.transitions,
        audio_clips: store.audioClips.map((a) => ({
          asset_id: a.audio.asset_id,
          track_index: a.track_index,
          timeline_offset: a.timeline_offset,
          trim_start: a.trim_start,
          trim_end: a.trim_end,
          volume: a.volume,
          muted: a.muted,
          fade_in: a.fade_in,
          fade_out: a.fade_out,
          duck_under_video: a.duck_under_video,
        })),
        overlays: overlaySpecs,
        preset_id: store.presetId,
        framing_mode: store.framingMode,
        custom_export: store.customExportEnabled ? store.customExport : null,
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
        onToast('Export failed: ' + summarizeExportError(msg), 'error');
      }
    } finally {
      cancelRequested = false;
      isChoosingOutput = false;
      isExporting = false;
    }
  }

  async function requestCancelExport() {
    if (!isExporting) return;
    cancelRequested = true;
    // Retry briefly in case `exportNleVideo` is still crossing IPC / entering Phase 1
    // so early cancel clicks are never silently dropped.
    for (let attempt = 0; attempt < 25; attempt++) {
      if (!isExporting) return;
      try {
        const cancelled = await api.cancelExport();
        if (cancelled) return;
      } catch (e) {
        console.error('Failed to cancel export:', e);
      }
      await new Promise((resolve) => setTimeout(resolve, 80));
    }
  }

  async function handleCancelExport() {
    await requestCancelExport();
  }

  async function handleBackClick() {
    if (isLeaving || isChoosingOutput || store.voiceoverState === 'saving') return;
    isLeaving = true;
    try {
      if (!isVoiceoverBusy) {
        store.isPlaying = false;
      }
      if (isVoiceoverBusy) {
        const proceed = await confirm(
          'A voiceover take is in progress. Discard the take and return to Clipping?',
          { title: 'Voiceover In Progress', kind: 'warning' }
        );
        if (!proceed) return;
        await cancelActiveVoiceover();
      }
      if (isExporting) {
        const proceed = await confirm(
          'An export is currently in progress. Cancel the export and return to Clipping?',
          { title: 'Export In Progress', kind: 'warning' }
        );
        if (!proceed) return;
        await requestCancelExport();
        await exportTask;
      }
      await store.flushSave();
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
  <header class="editor-header" inert={addClipsOpen || projectsOpen}>
    <button
      type="button"
      class="back-btn"
      onclick={handleBackClick}
      disabled={isLeaving || isChoosingOutput || store.voiceoverState === 'saving'}
    >
      {backLabel}
    </button>

    <div class="header-title-group">
      <h1>Video Editor</h1>
      <button
        type="button"
        class="project-btn"
        onclick={() => { projectsOpen = true; }}
        disabled={isInitializing || isExporting || isChoosingOutput || isLeaving || isVoiceoverBusy}
        title="Switch, rename, duplicate, or create projects"
      >
        {store.projectName} ▾
      </button>
      {#if store.sourceVideoPath}
        <span class="source-label">{store.sourceVideoPath.split(/[\\/]/).pop()}</span>
      {/if}
    </div>

    <div class="header-spacer"></div>

    <div class="sidebar-toggle" role="tablist" aria-label="Right panel mode">
      <button
        type="button"
        role="tab"
        aria-selected={rightTab === 'inspector'}
        class="mode-tab"
        class:active={rightTab === 'inspector'}
        onclick={() => { rightTab = 'inspector'; }}
      >
        Inspector
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={rightTab === 'export'}
        class="mode-tab"
        class:active={rightTab === 'export'}
        onclick={() => { rightTab = 'export'; }}
      >
        Export{isExporting ? ` (${exportProgress.toFixed(0)}%)` : ''}
      </button>
    </div>
  </header>

  {#if isInitializing}
    <div class="loading-state" role="status">
      Preparing project and media assets...
    </div>
  {:else if initializationError}
    <div class="loading-state" role="alert">
      Could not open the editor: {initializationError}. Return to Clipping and reopen the editor to retry.
    </div>
  {:else}
    <div class="editor-body" inert={addClipsOpen || projectsOpen || isLeaving || isChoosingOutput}>
      <div class="workspace-col">
        <div class="preview-slot">
          <EditorPreview
            bind:this={editorPreview}
            {store}
            disabled={isExporting || isChoosingOutput || isLeaving || isVoiceoverBusy}
          />
        </div>
        <VoiceoverRecorderBar
          bind:this={voiceoverRecorder}
          {store}
          open={voiceoverOpen}
          disabled={isExporting || isChoosingOutput || isLeaving}
          onClose={() => { voiceoverOpen = false; }}
          onSaved={() => { rightTab = 'inspector'; }}
          onUnlockAudio={() => editorPreview?.unlockAudio()}
          {onToast}
        />
        <TimelineWorkspace
          {store}
          disabled={isExporting || isChoosingOutput || isLeaving || isVoiceoverBusy}
          {voiceoverOpen}
          onToggleVoiceover={() => { if (!modalOrBusy) voiceoverOpen = !voiceoverOpen; }}
          onOpenAddClips={(opener) => {
            addClipsOpener = opener;
            addClipsOpen = true;
          }}
          onAddAudio={handleAddAudio}
          onAddImageOverlay={handleAddImageOverlay}
        />
      </div>

      <div class="side-col">
        {#if rightTab === 'inspector'}
          <InspectorPanel
            {store}
            disabled={isExporting || isChoosingOutput || isLeaving || isVoiceoverBusy}
          />
        {:else}
          <div class="export-slot" inert={isVoiceoverBusy}>
          <ExportPanel
            presets={store.presets}
            presetId={store.presetId}
            framingMode={store.framingMode}
            customExportEnabled={store.customExportEnabled}
            customExport={store.customExport}
            totalDuration={store.totalDuration}
            hasMissingClips={store.hasMissingAssets}
            clipCount={store.clips.length}
            {isExporting}
            isCancelling={cancelRequested}
            {exportProgress}
            {lastExportResult}
            {exportError}
            onSelectPreset={(p) => store.selectPreset(p)}
            onSelectFraming={(m) => store.selectFraming(m)}
            onToggleCustomExport={(en) => store.setCustomExportEnabled(en)}
            onUpdateCustomExport={(patch) => store.updateCustomExport(patch)}
            onStartExport={handleStartExport}
            onCancelExport={handleCancelExport}
          />
          </div>
        {/if}
      </div>
    </div>
  {/if}

  <AddClipsModal
    bind:open={addClipsOpen}
    {existingPaths}
    {existingClipIds}
    onAddClip={(clip) => {
      store.addClip(clip);
      rightTab = 'inspector';
    }}
    onClose={async () => {
      addClipsOpen = false;
      await tick();
      if (!addClipsOpen) addClipsOpener?.focus();
    }}
  />

  <ProjectManagerModal
    bind:open={projectsOpen}
    {store}
    onClose={() => { projectsOpen = false; }}
    {onToast}
  />
</div>

<style>
  .editor-shell {
    grid-column: 1 / -1;
    grid-row: 1 / -1;
    display: flex;
    flex-direction: column;
    gap: 0.55rem;
    min-height: 0;
    height: 100%;
    overflow: hidden;
  }

  .editor-header {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    padding: 0.4rem 0.65rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    flex-shrink: 0;
  }

  .back-btn,
  .project-btn {
    padding: 0.34rem 0.72rem;
    min-height: 2rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    font-size: 0.82rem;
    font-weight: 700;
    cursor: pointer;
    flex-shrink: 0;
  }

  .back-btn:hover:not(:disabled),
  .project-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  .header-title-group {
    display: flex;
    align-items: center;
    gap: 0.55rem;
    min-width: 0;
  }

  .header-title-group h1 {
    margin: 0;
    font-size: 1rem;
    color: var(--accent-text);
    white-space: nowrap;
  }

  .source-label {
    font-size: 0.76rem;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .header-spacer {
    flex: 1;
  }

  .sidebar-toggle {
    display: flex;
    gap: 0.25rem;
    background: var(--bg-primary);
    padding: 0.18rem;
    border-radius: 6px;
    border: 1px solid var(--border);
  }

  .mode-tab {
    padding: 0.28rem 0.7rem;
    min-height: 1.75rem;
    font-size: 0.78rem;
    font-weight: 700;
    background: transparent;
    color: var(--text-secondary);
    border: none;
    border-radius: 4px;
    cursor: pointer;
  }

  .mode-tab.active {
    background: var(--accent);
    color: var(--accent-ink);
  }

  .loading-state {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--text-secondary);
    font-size: 0.92rem;
  }

  .editor-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1.85fr) minmax(17.5rem, 21rem);
    gap: 0.6rem;
    overflow: hidden;
  }

  .workspace-col {
    display: flex;
    flex-direction: column;
    gap: 0.55rem;
    min-width: 0;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
  }

  .preview-slot {
    display: flex;
    flex-direction: column;
    flex: 1 0 auto;
    min-width: 0;
  }

  .side-col {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .side-col > :global(*) {
    flex: 1;
    min-height: 0;
  }

  .export-slot { display: flex; flex-direction: column; }
  .export-slot > :global(*) { flex: 1; min-height: 0; }

  @media (max-width: 58rem) {
    .editor-body {
      grid-template-columns: minmax(0, 1fr);
      overflow-y: auto;
    }

    .workspace-col,
    .side-col {
      overflow: visible;
    }
  }
</style>
