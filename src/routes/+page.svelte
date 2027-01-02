<script lang="ts">
  import { onMount } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { api } from '$lib/api';
  import { open, confirm } from '@tauri-apps/plugin-dialog';
  import VideoPlayer from '$lib/components/VideoPlayer.svelte';
  import StartHub from '$lib/components/StartHub.svelte';
  import SettingsDialog from '$lib/components/SettingsDialog.svelte';
  import VideoEditor from '$lib/components/VideoEditor.svelte';
  import type { Settings, Clip, EditorLaunchRequest, RecentVideoEntry, EditorProjectSummary } from '$lib/types';

  const WEB_COMPATIBLE_EXTENSIONS = new Set(['mp4', 'webm', 'ogg', 'ogv', 'm4v']);

  function isWebCompatibleFormat(filePath: string): boolean {
    const ext = filePath.split('.').pop()?.toLowerCase() ?? '';
    return WEB_COMPATIBLE_EXTENSIONS.has(ext);
  }

  let videoPath = $state('');
  let sourceVideoPath = $state('');
  let streamUrl = $state('');
  let loadId = $state(0);
  let probedDuration = $state(0);
  let duration = $state(0);
  let position = $state(0);
  let clips: Clip[] = $state([]);
  let overviewLoading = $state(true);
  let recentVideos = $state<RecentVideoEntry[]>([]);
  let allClips = $state<Clip[]>([]);
  let editorProjects = $state<EditorProjectSummary[]>([]);
  let missingSources = $state<Set<string>>(new Set());
  let clipFilterVideo = $state<string>('__all__');
  let initialSeekTime = $state(0);
  let seekRequest = $state<{ time: number; seq: number } | null>(null);
  let seekSeq = 0;
  let editorLaunchRequest = $state<EditorLaunchRequest>({ kind: 'resume_latest' });
  let overviewRequestId = 0;
  let lastPersistedPos = -1;
  let lastPersistedLoadId = -1;
  let lastPersistedAtMs = 0;

  const sourceVideoOptions = $derived.by(() => {
    const sources = new Map<string, { path: string; basename: string; count: number }>();
    for (const clip of allClips) {
      const source = sources.get(clip.video_path);
      if (source) source.count += 1;
      else sources.set(clip.video_path, { path: clip.video_path, basename: basename(clip.video_path), count: 1 });
    }
    return [...sources.values()];
  });
  const displayedClips = $derived(videoPath
    ? clips
    : clipFilterVideo === '__all__' ? allClips : allClips.filter((clip) => clip.video_path === clipFilterVideo));

  function basename(path: string): string {
    return path.split(/[\\/]/).pop() || path;
  }

  function formatTime(seconds: number): string {
    const whole = Number.isFinite(seconds) ? Math.max(0, Math.floor(seconds)) : 0;
    const minutes = Math.floor(whole / 60);
    const remainder = String(whole % 60).padStart(2, '0');
    return minutes >= 60
      ? `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, '0')}:${remainder}`
      : `${minutes}:${remainder}`;
  }

  function isSourceMissing(path: string): boolean {
    return missingSources.has(path);
  }

  // Mode toggle between Clipping workspace and Highlight Video Editor
  let mode = $state<'clip' | 'editor'>('clip');
  let isExporting = $state(false);

  // In-flight operation guards
  let isOpening = $state(false);
  let isClipping = $state(false);
  let deletingIds = $state<Set<number>>(new Set());
  let clipsRequestId = 0;

  // Toast notification state
  let toastMessage = $state('');
  let toastType = $state<'success' | 'error'>('success');
  let toastTimeout: ReturnType<typeof setTimeout> | null = null;

  function showToast(message: string, type: 'success' | 'error' = 'success') {
    toastMessage = message;
    toastType = type;
    if (toastTimeout) clearTimeout(toastTimeout);
    toastTimeout = setTimeout(() => { toastMessage = ''; }, 3000);
  }

  let settingsOpen = $state(false);
  let settingsSaveError = $state<string | null>(null);
  let savedSettings: Settings = $state({
    buffer_before: 5.0,
    buffer_after: 5.0,
    clip_key: 'c',
    output_dir: null,
    theme: 'dark'
  });
  let settings: Settings = $state({
    buffer_before: 5.0,
    buffer_after: 5.0,
    clip_key: 'c',
    output_dir: null,
    theme: 'dark'
  });

  function openSettings() {
    if (settingsOpen || isOpening || isClipping) return;
    savedSettings = $state.snapshot(settings);
    settingsSaveError = null;
    settingsOpen = true;
  }

  async function saveSettings(newSettings: Settings) {
    settingsSaveError = null;
    try {
      const normalized: Settings = {
        ...$state.snapshot(newSettings),
        output_dir: newSettings.output_dir?.trim() ? newSettings.output_dir.trim() : null,
      };
      await api.saveSettings(normalized);
      settings = normalized;
      savedSettings = $state.snapshot(normalized);
      showToast('Settings saved', 'success');
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      settingsSaveError = message;
      showToast('Failed to save settings: ' + message, 'error');
      throw e; // Re-throw so SettingsDialog keeps the dialog open
    }
  }

  async function refreshClips() {
    const requestId = ++clipsRequestId;
    const expectedLoadId = loadId;
    try {
      const loaded = await api.getClips();
      if (requestId === clipsRequestId && expectedLoadId === loadId && videoPath) {
        clips = loaded;
      }
    } catch (e) {
      if (requestId === clipsRequestId) {
        console.error('Failed to load clips:', e);
      }
    }
  }

  async function refreshOverview() {
    const requestId = ++overviewRequestId;
    try {
      const overview = await api.getStartupOverview();
      if (requestId !== overviewRequestId) return;
      recentVideos = overview.recent_videos;
      allClips = overview.clips;
      editorProjects = overview.projects;
      const missing = new Set(overview.missing_sources ?? []);
      for (const entry of overview.recent_videos) {
        if (!entry.exists) missing.add(entry.video_path);
      }
      missingSources = missing;
      const distinctSources = new Set(overview.clips.map((clip) => clip.video_path));
      if (clipFilterVideo !== '__all__' && (distinctSources.size <= 1 || !distinctSources.has(clipFilterVideo))) {
        clipFilterVideo = '__all__';
      }
    } catch (e) {
      if (requestId === overviewRequestId) console.error('Failed to load startup overview:', e);
    } finally {
      if (requestId === overviewRequestId) overviewLoading = false;
    }
  }

  function persistVideoPosition(targetPath: string, pos: number, dur: number, force = false) {
    if (!targetPath || !Number.isFinite(pos) || pos < 0 || !Number.isFinite(dur) || dur <= 0) return;
    const now = Date.now();
    if (!force && lastPersistedLoadId === loadId &&
      (now - lastPersistedAtMs < 3000 || Math.abs(pos - lastPersistedPos) < 0.75)) return;
    lastPersistedPos = pos;
    lastPersistedLoadId = loadId;
    lastPersistedAtMs = now;
    api.updateVideoPosition(targetPath, pos, dur).catch(() => {});
  }

  function onPositionChange(newPosition: number, newDuration: number, eventLoadId: number) {
    if (eventLoadId !== loadId || !videoPath || !sourceVideoPath) return;
    position = newPosition;
    const effectiveDur = Number.isFinite(newDuration) && newDuration > 0 ? newDuration : duration;
    duration = effectiveDur;
    persistVideoPosition(sourceVideoPath, newPosition, effectiveDur);
  }

  function onPauseOrSeek(newPosition: number, newDuration: number, eventLoadId: number) {
    if (eventLoadId !== loadId || !videoPath || !sourceVideoPath) return;
    position = newPosition;
    const effectiveDur = Number.isFinite(newDuration) && newDuration > 0 ? newDuration : duration;
    duration = effectiveDur;
    persistVideoPosition(sourceVideoPath, newPosition, effectiveDur, true);
  }

  async function openVideoPath(selected: string, seekOverride?: number) {
    if (settingsOpen || isOpening || isClipping) return;
    isOpening = true;
    try {
      // Warn for large non-web files that require FFmpeg conversion.
      if (!isWebCompatibleFormat(selected)) {
        const fileSizeBytes = await api.getFileSize(selected);
        const fileSizeGB = fileSizeBytes / (1024 * 1024 * 1024);
        if (fileSizeGB > 10) {
          const proceed = await confirm(
            `This file is ${fileSizeGB.toFixed(1)}GB. Conversion may take a long time and require significant disk space. Continue?`,
            { title: 'Large File Warning', kind: 'warning' }
          );
          if (!proceed) return;
        }
      }

      if (videoPath && sourceVideoPath && duration > 0) {
        await api.updateVideoPosition(sourceVideoPath, position, duration).catch(() => {});
      }
      const response = await api.openVideo(selected);
      const targetResume = seekOverride !== undefined && Number.isFinite(seekOverride) && seekOverride >= 0
        ? Math.min(seekOverride, Math.max(0, response.duration - 0.5))
        : response.resume_position;
      initialSeekTime = targetResume;
      position = targetResume;
      probedDuration = response.duration;
      duration = response.duration;
      videoPath = response.play_path;
      sourceVideoPath = response.source_path;
      streamUrl = response.stream_url;
      loadId += 1;
      seekRequest = null;
      lastPersistedPos = targetResume;
      lastPersistedLoadId = loadId;
      lastPersistedAtMs = Date.now();
      clipsRequestId += 1;
      clips = [];
      await refreshClips();
      if (targetResume >= 1) showToast(`Resumed at ${formatTime(targetResume)}`);
    } catch (e) {
      showToast('Failed to open video: ' + (e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      isOpening = false;
    }
  }

  async function openVideo() {
    if (settingsOpen || isOpening || isClipping) return;
    isOpening = true;
    let selected: string | string[] | null = null;
    try {
      selected = await open({
        multiple: false,
        filters: [{ name: 'Video', extensions: ['mp4', 'mkv', 'avi', 'mov', 'webm', 'ts', 'ogg', 'ogv', 'm4v'] }],
      });
    } catch (e) {
      showToast('Failed to open video: ' + (e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      isOpening = false;
    }
    if (typeof selected === 'string') await openVideoPath(selected);
  }

  async function closeCurrentVideo() {
    if (settingsOpen || isOpening || isClipping || !videoPath) return;
    isOpening = true;
    try {
      if (sourceVideoPath && duration > 0) {
        await api.updateVideoPosition(sourceVideoPath, position, duration).catch(() => {});
      }
      await api.closeVideo();
      loadId += 1;
      clipsRequestId += 1;
      videoPath = '';
      sourceVideoPath = '';
      streamUrl = '';
      position = 0;
      duration = 0;
      probedDuration = 0;
      initialSeekTime = 0;
      seekRequest = null;
      clips = [];
      clipFilterVideo = '__all__';
      await refreshOverview();
    } catch (e) {
      showToast('Failed to close video: ' + (e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      isOpening = false;
    }
  }

  async function removeRecentVideo(path: string) {
    if (settingsOpen || isOpening || isClipping) return;
    try {
      await api.removeRecentVideo(path);
      await refreshOverview();
    } catch (e) {
      showToast('Failed to remove recent video: ' + (e instanceof Error ? e.message : String(e)), 'error');
    }
  }

  function openEditor(request: EditorLaunchRequest) {
    if (isOpening || isClipping) return;
    if (videoPath && sourceVideoPath && duration > 0) {
      api.updateVideoPosition(sourceVideoPath, position, duration).catch(() => {});
    }
    editorLaunchRequest = request;
    mode = 'editor';
  }

  function editDisplayedClips() {
    if (videoPath) openEditor({ kind: 'video_clips', sourceVideoPath, clips });
    else if (displayedClips.length > 0) {
      openEditor({ kind: 'video_clips', sourceVideoPath: clipFilterVideo === '__all__' ? null : clipFilterVideo, clips: displayedClips });
    } else openEditor({ kind: 'resume_latest' });
  }

  async function saveClip() {
    if (settingsOpen || !videoPath || isOpening || isClipping) return;
    isClipping = true;
    try {
      const result = await api.saveClip(position, duration);
      if (result.success) {
        const filename = result.path.split(/[\\/]/).pop() ?? result.path;
        showToast('Clip saved: ' + filename, 'success');
        await refreshClips();
      } else {
        showToast('Clip failed: ' + (result.error ?? 'unknown error'), 'error');
      }
    } catch (e) {
      showToast('Clip error: ' + (e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      isClipping = false;
    }
  }

  async function deleteClip(clip: Clip) {
    if (settingsOpen || deletingIds.has(clip.id)) return;
    deletingIds = new Set([...deletingIds, clip.id]);
    try {
      await api.deleteClip(clip.id);
      const filename = clip.clip_path.split(/[\\/]/).pop() ?? clip.clip_path;
      showToast('Deleted: ' + filename, 'success');
      if (videoPath) await refreshClips();
      else await refreshOverview();
    } catch (e) {
      showToast('Delete failed: ' + (e instanceof Error ? e.message : String(e)), 'error');
    } finally {
      const next = new Set(deletingIds);
      next.delete(clip.id);
      deletingIds = next;
    }
  }

  // Clips refresh interval
  let clipsRefreshInterval: ReturnType<typeof setInterval> | null = null;

  onMount(() => {
    // Load saved settings from backend
    void Promise.all([api.getSettings()
      .then(loadedSettings => {
        settings = {
          ...loadedSettings,
          output_dir: loadedSettings.output_dir ?? null,
        };
        savedSettings = $state.snapshot(settings);
      })
      .catch((e) => {
        console.error('Failed to load settings:', e);
      }), refreshOverview()]);

    // Register global shortcuts (disabled in Editor mode per GE9)
    const handleKeydown = async (e: KeyboardEvent) => {
      if (mode !== 'clip' || settingsOpen || isOpening || isClipping) return;
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.repeat) return;

      const target = e.target;
      if (
        target instanceof HTMLElement &&
        (target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement ||
          target instanceof HTMLSelectElement ||
          target.isContentEditable ||
          target.closest('[contenteditable="true"], [contenteditable=""]'))
      ) {
        return; // Don't intercept when typing
      }

      if (e.key === 'o' || e.key === 'O') {
        e.preventDefault();
        await openVideo();
      } else if (
        settings.clip_key &&
        e.key.toLowerCase() === settings.clip_key.toLowerCase()
      ) {
        e.preventDefault();
        await saveClip();
      }
    };

    window.addEventListener('keydown', handleKeydown);
    let mounted = true;
    let unlistenAppClosing: UnlistenFn | null = null;
    const flushActivePosition = () => {
      if (videoPath && sourceVideoPath && duration > 0) {
        api.updateVideoPosition(sourceVideoPath, position, duration).catch(() => {});
      }
    };
    window.addEventListener('pagehide', flushActivePosition);
    listen<void>('app-closing', () => {
      if (!mounted) return;
      flushActivePosition();
    })
      .then((unlisten) => {
        if (!mounted) unlisten();
        else unlistenAppClosing = unlisten;
      })
      .catch((err) => {
        console.error('Failed to listen for app-closing:', err);
      });

    // Refresh clips list every 3 seconds to detect manual deletions
    // Skip refresh when app is not visible, opening a video, or in Editor mode
    clipsRefreshInterval = setInterval(async () => {
      if (mode === 'clip' && !isOpening && !document.hidden) {
        if (videoPath) await refreshClips();
        else await refreshOverview();
      }
    }, 3000);

    return () => {
      mounted = false;
      unlistenAppClosing?.();
      window.removeEventListener('keydown', handleKeydown);
      window.removeEventListener('pagehide', flushActivePosition);
      if (clipsRefreshInterval) clearInterval(clipsRefreshInterval);
      if (toastTimeout) clearTimeout(toastTimeout);
    };
  });
</script>

<div class="main-layout" class:editor-mode={mode === 'editor'} data-theme={settings.theme}>
  <div class="video-section" class:hidden-mode={mode === 'editor'} inert={settingsOpen || mode === 'editor'}>
    <div class="video-wrapper">
      <VideoPlayer
        {videoPath}
        {streamUrl}
        {loadId}
        {isOpening}
        {probedDuration}
        {initialSeekTime}
        {seekRequest}
        {onPositionChange}
        {onPauseOrSeek}
        {settingsOpen}
        shortcutsEnabled={mode === 'clip'}
      >
        {#snippet emptyState()}
          <StartHub
            {recentVideos}
            projects={editorProjects}
            totalClipCount={allClips.length}
            isOpening={isOpening || isClipping}
            isLoadingOverview={overviewLoading}
            onOpenVideo={openVideo}
            onResumeVideo={openVideoPath}
            onRemoveRecentVideo={removeRecentVideo}
            onOpenProject={(projectId) => openEditor({ kind: 'project', projectId })}
            onNewEditorProject={() => openEditor({ kind: 'new_blank' })}
            onContinueLatestEditor={() => openEditor({ kind: 'resume_latest' })}
          />
        {/snippet}
      </VideoPlayer>
    </div>

    <div class="controls">
      <button type="button" class="primary" onclick={openVideo} disabled={isOpening || isClipping}>
        {isOpening ? 'Opening...' : 'Open (O)'}
      </button>
      {#if videoPath}
        <button type="button" onclick={saveClip} disabled={isOpening || isClipping}>
          {isClipping ? 'Clipping...' : `Clip (${settings.clip_key.toUpperCase()})`}
        </button>
        <button type="button" onclick={closeCurrentVideo} disabled={isOpening || isClipping}>← Start Hub</button>
      {:else}
        <button type="button" onclick={() => openEditor({ kind: 'resume_latest' })} disabled={isOpening || isClipping}>Open Editor</button>
      {/if}
      <button type="button" onclick={openSettings} disabled={isOpening || isClipping}>
        Settings
      </button>
    </div>

    {#if videoPath}
      <div class="status">
        Position: {position.toFixed(1)}s / {duration.toFixed(1)}s
      </div>
    {/if}
  </div>

  <div class="clips-section" class:hidden-mode={mode === 'editor'} inert={settingsOpen || mode === 'editor'}>
    <div class="clips-header">
      <h2>
        Saved Clips ({displayedClips.length})
        {#if !videoPath && clipFilterVideo !== '__all__'}<span class="filtered-count">of {allClips.length}</span>{/if}
      </h2>
      <button
        type="button"
        class="editor-launch-btn"
        class:primary={displayedClips.length > 0}
        onclick={editDisplayedClips}
        disabled={isOpening || isClipping}
      >
        {displayedClips.length > 0 ? `Make Video (${displayedClips.length})` : 'Open Editor'}
      </button>
    </div>
    {#if !videoPath && sourceVideoOptions.length > 1}
      <select class="clip-filter-select" aria-label="Filter clips by source video" bind:value={clipFilterVideo}>
        <option value="__all__">All Videos ({allClips.length})</option>
        {#each sourceVideoOptions as source (source.path)}
          <option value={source.path}>{source.basename} ({source.count})</option>
        {/each}
      </select>
    {/if}
    {#if !videoPath && clipFilterVideo !== '__all__' && !isSourceMissing(clipFilterVideo)}
      <button type="button" class="resume-source-btn" onclick={() => openVideoPath(clipFilterVideo)} disabled={isOpening || isClipping}>
        Resume Source Video
      </button>
    {/if}
    {#if displayedClips.length === 0}
      <p class="placeholder">
        {videoPath ? `No clips yet — press ${settings.clip_key.toUpperCase()} to save one` : 'Your saved clips will appear here'}
      </p>
    {:else}
      <ul class="clip-list">
        {#each displayedClips as clip (clip.id)}
          {@const clipName = clip.clip_path.split(/[\\/]/).pop() ?? clip.clip_path}
          <li class="clip-item">
            {#if videoPath}
              <button
                type="button"
                class="clip-info clip-seek-btn"
                title="Jump to clip start"
                onclick={() => { seekRequest = { time: clip.start_time, seq: ++seekSeq }; }}
                disabled={isOpening || isClipping}
              >
                <span class="clip-name">{clipName}</span>
                <span class="clip-time">{formatTime(clip.start_time)} — {formatTime(clip.end_time)}</span>
              </button>
            {:else}
              <div class="clip-info">
                <div class="clip-name">{clipName}</div>
                {#if clipFilterVideo === '__all__'}
                  <div class="clip-source" title={clip.video_path}>{basename(clip.video_path)}</div>
                {/if}
                <div class="clip-time">{formatTime(clip.start_time)} — {formatTime(clip.end_time)}</div>
              </div>
              <button
                type="button"
                class="open-source-btn"
                title="Open source video"
                aria-label={`Open source video for ${clipName}`}
                onclick={() => openVideoPath(clip.video_path, clip.start_time)}
                disabled={isOpening || isClipping || isSourceMissing(clip.video_path)}
              >Source</button>
            {/if}
            <button
              type="button"
              class="delete-btn"
              onclick={() => deleteClip(clip)}
              disabled={deletingIds.has(clip.id)}
              title="Delete clip"
              aria-label={`Delete clip ${clipName}`}
            >×</button>
          </li>
        {/each}
      </ul>
    {/if}
  </div>

  {#if mode === 'editor'}
    <VideoEditor
      launchRequest={editorLaunchRequest}
      backLabel={videoPath ? '← Clipping' : '← Start Hub'}
      outputDir={settings.output_dir}
      bind:isExporting={isExporting}
      onBack={() => {
        mode = 'clip';
        if (videoPath) {
          refreshClips();
        }
        refreshOverview();
      }}
      onToast={showToast}
    />
  {/if}

  {#if toastMessage}
    <div
      class="toast"
      class:toast-success={toastType === 'success'}
      class:toast-error={toastType === 'error'}
      role="status"
      aria-live="polite"
    >
      {toastMessage}
    </div>
  {/if}

  <SettingsDialog
    bind:open={settingsOpen}
    bind:settings={settings}
    bind:saveError={settingsSaveError}
    onsave={saveSettings}
    oncancel={() => {
      settings = $state.snapshot(savedSettings);
      settingsSaveError = null;
      settingsOpen = false;
    }}
  />
</div>

<style>
  :global(body) {
    margin: 0;
    padding: 0;
    overflow: hidden;
    height: 100vh;
    font-family: system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, sans-serif;
  }

  :global(button), :global(input), :global(select), :global(textarea) {
    font-family: inherit;
  }

  :global(#app-root) {
    display: contents;
  }

  /* Dark theme (default) */
  .main-layout[data-theme="dark"], .main-layout:not([data-theme]) {
    --bg-primary: #0e0c0a;
    --bg-secondary: #171411;
    --bg-tertiary: #211c17;
    --bg-hover: #2a241e;
    --text-primary: #f5efe6;
    --text-secondary: #cbbfb0;
    --accent: #ff6b1a;
    --accent-hover: #ff8138;
    --accent-active: #e85a0c;
    --accent-text: #ff6b1a;
    --accent-border: #ff6b1a;
    --selected-border: #f5a623;
    --accent-ink: #120b06;
    --amber: #f5a623;
    --border: #332b24;
    --border-control: #756352;
    --ring: #ffd166;
    --danger: #3b1515;
    --danger-text: #fecaca;
    --success: #0f291e;
    --success-text: #d1fae5;
    --empty-bg: radial-gradient(circle at 50% 38%, #1c1612 0%, #0e0c0a 68%);
    color-scheme: dark;
  }

  /* Light theme */
  .main-layout[data-theme="light"] {
    --bg-primary: #f7f2ea;
    --bg-secondary: #efe7da;
    --bg-tertiary: #e2d7c6;
    --bg-hover: #d8cbb8;
    --text-primary: #16120e;
    --text-secondary: #5a4e42;
    --accent: #ff6b1a;
    --accent-hover: #ff8138;
    --accent-active: #e85a0c;
    --accent-text: #a63c07;
    --accent-border: #c2410c;
    --selected-border: #a63c07;
    --accent-ink: #120b06;
    --amber: #f5a623;
    --border: #c9bca9;
    --border-control: #8a7863;
    --ring: #120b06;
    --danger: #f7d6d6;
    --danger-text: #7f1d1d;
    --success: #dcfce7;
    --success-text: #14532d;
    --empty-bg: radial-gradient(circle at 50% 38%, #fbf8f3 0%, #efe7da 70%);
    color-scheme: light;
  }

  .main-layout {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(14rem, 1fr);
    grid-template-rows: minmax(18rem, 1fr);
    height: 100vh;
    height: 100dvh;
    gap: clamp(0.5rem, 2vw, 1rem);
    padding: clamp(0.5rem, 2vw, 1rem);
    color: var(--text-primary);
    overflow: auto;
    box-sizing: border-box;
    transition: background 0.3s ease;
    background: var(--bg-primary);
  }

  .main-layout ::selection {
    background: var(--accent);
    color: var(--accent-ink);
  }

  .video-section {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .video-wrapper {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .controls {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
    flex-shrink: 0;
  }

  .controls button {
    flex: 1 1 auto;
  }

  button {
    padding: 0.55rem 1rem;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    cursor: pointer;
    font-family: inherit;
    font-size: 0.95rem;
    font-weight: 600;
    min-height: 2.5rem;
    box-sizing: border-box;
  }

  button:hover:not(:disabled) {
    background: var(--bg-hover);
    border-color: var(--accent-text);
  }

  button:active:not(:disabled) {
    transform: translateY(1px);
  }

  button.primary {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
    font-weight: 800;
  }

  button.primary:hover:not(:disabled) {
    background: var(--accent-hover);
    border-color: var(--accent-hover);
  }

  button.primary:active:not(:disabled) {
    background: var(--accent-active);
    border-color: var(--accent-active);
  }

  button:focus-visible {
    outline: 2px solid var(--ring);
    outline-offset: 2px;
  }

  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .status {
    color: var(--text-secondary);
    font-size: 0.85rem;
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
    overflow-wrap: anywhere;
  }

  .clips-section {
    display: flex;
    flex-direction: column;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    padding: 1rem;
    border-radius: 8px;
    overflow: hidden;
    min-width: 0;
    min-height: 0;
  }

  .clips-section h2 {
    flex-shrink: 0;
    margin: 0;
    color: var(--accent-text);
  }

  .clips-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
    margin-bottom: 1rem;
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .editor-launch-btn {
    padding: 0.4rem 0.75rem;
    min-height: 2.15rem;
    font-size: 0.85rem;
  }

  .filtered-count {
    font-size: 0.75rem;
    font-weight: 500;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .clip-filter-select {
    width: 100%;
    min-width: 0;
    min-height: 2.5rem;
    flex-shrink: 0;
    padding: 0.5rem;
    margin-bottom: 0.75rem;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    font-size: 0.85rem;
  }

  .clip-filter-select:focus-visible {
    outline: 2px solid var(--ring);
    outline-offset: 2px;
  }

  .resume-source-btn {
    flex-shrink: 0;
    margin-bottom: 0.75rem;
    font-size: 0.8rem;
  }

  .hidden-mode {
    display: none !important;
  }

  .main-layout.editor-mode {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr);
    overflow: hidden;
  }

  .clips-section .placeholder {
    flex-shrink: 0;
  }

  .clip-list {
    list-style: none;
    padding: 0;
    margin: 0;
    overflow-y: auto;
    flex: 1;
    min-height: 0;
  }

  .clip-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.5rem;
    margin-bottom: 0.5rem;
    background: var(--bg-primary);
    border-radius: 6px;
    border-left: 3px solid var(--accent-border);
    transition: background 0.15s ease, border-color 0.15s ease;
  }

  .clip-item:hover,
  .clip-item:focus-within {
    background: var(--bg-tertiary);
    border-left-color: var(--selected-border);
    box-shadow: inset 0 0 0 1px var(--border-control);
  }

  .clip-info {
    flex: 1;
    min-width: 0;
  }

  .clip-seek-btn {
    background: transparent;
    border: 1px solid transparent;
    padding: 0.25rem;
    text-align: left;
    font-weight: 400;
  }

  .clip-seek-btn span {
    display: block;
  }

  .open-source-btn {
    flex-shrink: 0;
    padding: 0.35rem 0.5rem;
    margin-left: 0.5rem;
    font-size: 0.75rem;
  }

  .clip-source {
    font-size: 0.75rem;
    color: var(--text-secondary);
    margin-top: 0.25rem;
    overflow-wrap: anywhere;
  }

  .delete-btn {
    flex-shrink: 0;
    width: 28px;
    height: 28px;
    padding: 0;
    margin-left: 0.5rem;
    background: transparent;
    color: var(--text-secondary);
    font-size: 1.2rem;
    line-height: 1;
    border: none;
    border-radius: 4px;
    cursor: pointer;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .delete-btn:hover:not(:disabled) {
    background: var(--danger);
    color: var(--danger-text);
  }

  .clip-name {
    font-size: 0.85rem;
    color: var(--text-primary);
    word-break: break-all;
  }

  .clip-time {
    font-size: 0.8rem;
    color: var(--text-secondary);
    font-variant-numeric: tabular-nums;
    margin-top: 0.25rem;
    overflow-wrap: anywhere;
  }

  .toast {
    position: fixed;
    bottom: 2rem;
    left: 50%;
    transform: translateX(-50%);
    padding: 0.75rem 1.5rem;
    width: max-content;
    max-width: calc(100vw - 2rem);
    max-height: min(30vh, 9rem);
    box-sizing: border-box;
    overflow: hidden;
    display: -webkit-box;
    line-clamp: 4;
    -webkit-line-clamp: 4;
    -webkit-box-orient: vertical;
    overflow-wrap: anywhere;
    pointer-events: none;
    border-radius: 6px;
    font-size: 0.9rem;
    font-weight: 600;
    z-index: 10050;
    animation: fadeIn 0.2s ease-out;
  }

  .toast-success {
    background: var(--success);
    color: var(--success-text);
  }

  .toast-error {
    background: var(--danger);
    color: var(--danger-text);
  }

  @media (max-width: 48rem) {
    .main-layout {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: minmax(16rem, 3fr) minmax(10rem, 2fr);
    }
  }

  @keyframes fadeIn {
    from { opacity: 0; transform: translateX(-50%) translateY(10px); }
    to { opacity: 1; transform: translateX(-50%) translateY(0); }
  }
</style>
