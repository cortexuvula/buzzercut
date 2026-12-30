<script lang="ts">
  import type {
    ExportPresetId,
    ExportPresetInfo,
    ExportResult,
    FramingMode,
  } from '$lib/types';

  interface Props {
    presets: ExportPresetInfo[];
    presetId: ExportPresetId;
    framingMode: FramingMode;
    transitionSecs: number;
    totalDuration: number;
    hasMissingClips: boolean;
    clipCount: number;
    isExporting: boolean;
    exportProgress: number;
    lastExportResult: ExportResult | null;
    exportError: string | null;
    onSelectPreset: (preset: ExportPresetInfo) => void;
    onSelectFraming: (mode: FramingMode) => void;
    onSelectTransition: (secs: number) => void;
    onStartExport: () => void;
    onCancelExport: () => void;
  }

  let {
    presets,
    presetId,
    framingMode,
    transitionSecs,
    totalDuration,
    hasMissingClips,
    clipCount,
    isExporting,
    exportProgress,
    lastExportResult,
    exportError,
    onSelectPreset,
    onSelectFraming,
    onSelectTransition,
    onStartExport,
    onCancelExport,
  }: Props = $props();

  const TRANSITION_OPTIONS = [
    { value: 0, label: 'Cut' },
    { value: 0.3, label: '0.3s Fade' },
    { value: 0.5, label: '0.5s Fade' },
    { value: 1.0, label: '1.0s Fade' },
  ];

  const FRAMING_OPTIONS: { value: FramingMode; label: string; hint: string }[] = [
    { value: 'blur_fill', label: 'Blur-Fill', hint: 'Full frame over blurred background' },
    { value: 'center_crop', label: 'Center Crop', hint: 'Zoom & fill target frame' },
    { value: 'letterbox', label: 'Letterbox', hint: 'Fit with black bars' },
  ];

  const durationAdvisory = $derived.by<string | null>(() => {
    if (!Number.isFinite(totalDuration) || totalDuration <= 0) return null;
    switch (presetId) {
      case 'vertical_9_16':
        if (totalDuration > 180) {
          return `Reel is ${Math.round(totalDuration)}s — exceeds YouTube Shorts (3m) and Instagram Reels (90s recommended) limits.`;
        }
        if (totalDuration > 90) {
          return `Reel is ${Math.round(totalDuration)}s — exceeds Instagram Reels' 90s recommendation (still within YouTube Shorts 3m & TikTok).`;
        }
        if (totalDuration > 60) {
          return `Reel is ${Math.round(totalDuration)}s — longer than 60s; check platform limits for strict 60s feeds.`;
        }
        return null;
      case 'instagram_square':
      case 'instagram_portrait':
        if (totalDuration > 60) {
          return `Reel is ${Math.round(totalDuration)}s — exceeds the classic 60s Instagram Feed recommendation.`;
        }
        return null;
      case 'twitter_x':
        if (totalDuration > 140) {
          return `Reel is ${Math.round(totalDuration)}s — exceeds X / Twitter's standard 2m 20s (140s) video limit.`;
        }
        return null;
      default:
        return null;
    }
  });

  function formatDuration(secs: number): string {
    const safe = Number.isFinite(secs) && secs >= 0 ? secs : 0;
    const m = Math.floor(safe / 60);
    const s = safe % 60;
    return m > 0 ? `${m}m ${s.toFixed(1)}s` : `${s.toFixed(1)}s`;
  }

  function formatBytes(bytes: number): string {
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
</script>

<aside class="export-panel" aria-label="Export settings">
  <div class="panel-header">
    <h3>Export Format</h3>
    <span class="duration-pill">{formatDuration(totalDuration)}</span>
  </div>

  <div class="preset-grid" role="radiogroup" aria-label="Export platform presets">
    {#each presets as preset (preset.id)}
      <button
        type="button"
        role="radio"
        aria-checked={preset.id === presetId}
        class="preset-card"
        class:active={preset.id === presetId}
        onclick={() => onSelectPreset(preset)}
        disabled={isExporting}
      >
        <div class="preset-top">
          <span class="preset-label">{preset.label}</span>
          <span class="aspect-badge">{preset.aspect_label}</span>
        </div>
        <div class="preset-sub">{preset.subtitle}</div>
      </button>
    {/each}
  </div>

  {#if presetId !== 'desktop_original'}
    <div class="control-group">
      <span class="group-label">Framing Mode</span>
      <div class="segmented" role="radiogroup" aria-label="Aspect-ratio framing mode">
        {#each FRAMING_OPTIONS as opt (opt.value)}
          <button
            type="button"
            role="radio"
            aria-checked={framingMode === opt.value}
            class="seg-btn"
            class:active={framingMode === opt.value}
            onclick={() => onSelectFraming(opt.value)}
            disabled={isExporting}
            title={opt.hint}
          >
            {opt.label}
          </button>
        {/each}
      </div>
    </div>
  {/if}

  <div class="control-group">
    <span class="group-label">Clip Transitions</span>
    <div class="segmented" role="radiogroup" aria-label="Clip transition style">
      {#each TRANSITION_OPTIONS as opt (opt.value)}
        <button
          type="button"
          role="radio"
          aria-checked={Math.abs(transitionSecs - opt.value) < 0.01}
          class="seg-btn"
          class:active={Math.abs(transitionSecs - opt.value) < 0.01}
          onclick={() => onSelectTransition(opt.value)}
          disabled={isExporting}
        >
          {opt.label}
        </button>
      {/each}
    </div>
  </div>

  {#if durationAdvisory}
    <div class="advisory-banner" role="note">
      {durationAdvisory}
    </div>
  {/if}

  {#if hasMissingClips}
    <div class="error-banner" role="alert">
      Remove missing clip(s) from the timeline before exporting.
    </div>
  {/if}

  {#if exportError}
    <div class="error-banner" role="alert">
      {exportError}
    </div>
  {/if}

  {#if isExporting}
    <div class="progress-box" role="status" aria-live="polite">
      <div class="progress-top">
        <span>Exporting highlight reel...</span>
        <span class="pct">{exportProgress.toFixed(0)}%</span>
      </div>
      <div class="progress-track">
        <div class="progress-fill" style="width: {Math.max(0, Math.min(100, exportProgress))}%"></div>
      </div>
      <button type="button" class="cancel-btn" onclick={onCancelExport}>
        Cancel Export
      </button>
    </div>
  {:else}
    <button
      type="button"
      class="export-btn"
      onclick={onStartExport}
      disabled={clipCount === 0 || hasMissingClips}
    >
      Export Video (.mp4)
    </button>
  {/if}

  {#if lastExportResult && !isExporting}
    <div class="success-banner" role="status">
      <div class="success-title">
        Export saved ({formatBytes(lastExportResult.file_size_bytes)}{lastExportResult.used_stream_copy ? ' · Lossless' : ''})
      </div>
      <div class="success-path">{lastExportResult.output_path}</div>
    </div>
  {/if}
</aside>

<style>
  .export-panel {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.85rem;
    overflow-y: auto;
    min-height: 0;
  }

  .panel-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .panel-header h3 {
    margin: 0;
    font-size: 1rem;
    color: var(--accent-text);
  }

  .duration-pill {
    font-size: 0.78rem;
    font-weight: 700;
    color: var(--text-primary);
    background: var(--bg-tertiary);
    border: 1px solid var(--border-control);
    padding: 0.15rem 0.5rem;
    border-radius: 999px;
    font-variant-numeric: tabular-nums;
  }

  .preset-grid {
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
  }

  .preset-card {
    text-align: left;
    padding: 0.55rem 0.7rem;
    min-height: auto;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-left: 3px solid transparent;
    border-radius: 6px;
    cursor: pointer;
    transition: background 0.15s ease, border-color 0.15s ease;
  }

  .preset-card:hover:not(:disabled) {
    background: var(--bg-tertiary);
    border-color: var(--border-control);
  }

  .preset-card.active {
    background: var(--bg-tertiary);
    border-color: var(--selected-border);
    border-left-color: var(--accent);
  }

  .preset-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .preset-label {
    font-size: 0.88rem;
    font-weight: 700;
  }

  .aspect-badge {
    font-size: 0.72rem;
    font-weight: 700;
    padding: 0.1rem 0.4rem;
    border-radius: 4px;
    background: var(--bg-secondary);
    border: 1px solid var(--border-control);
    color: var(--accent-text);
  }

  .preset-sub {
    margin-top: 0.2rem;
    font-size: 0.75rem;
    color: var(--text-secondary);
  }

  .control-group {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }

  .group-label {
    font-size: 0.8rem;
    font-weight: 700;
    color: var(--text-secondary);
  }

  .segmented {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(4.5rem, 1fr));
    gap: 0.35rem;
  }

  .seg-btn {
    padding: 0.4rem 0.45rem;
    min-height: 2rem;
    font-size: 0.78rem;
    font-weight: 600;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 6px;
    cursor: pointer;
  }

  .seg-btn.active {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
    font-weight: 800;
  }

  .seg-btn:hover:not(:disabled):not(.active) {
    background: var(--bg-hover);
  }

  .advisory-banner {
    padding: 0.55rem 0.7rem;
    border-radius: 6px;
    background: var(--bg-tertiary);
    border: 1px solid var(--amber);
    color: var(--text-primary);
    font-size: 0.78rem;
    line-height: 1.4;
  }

  .error-banner {
    padding: 0.55rem 0.7rem;
    border-radius: 6px;
    background: var(--danger);
    color: var(--danger-text);
    font-size: 0.8rem;
    line-height: 1.4;
    word-break: break-word;
  }

  .progress-box {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    padding: 0.75rem;
    background: var(--bg-primary);
    border: 1px solid var(--accent-border);
    border-radius: 8px;
  }

  .progress-top {
    display: flex;
    justify-content: space-between;
    font-size: 0.84rem;
    font-weight: 600;
  }

  .pct {
    font-variant-numeric: tabular-nums;
    color: var(--accent-text);
  }

  .progress-track {
    width: 100%;
    height: 8px;
    background: var(--bg-tertiary);
    border-radius: 999px;
    overflow: hidden;
  }

  .progress-fill {
    height: 100%;
    background: linear-gradient(90deg, var(--accent) 0%, var(--amber) 100%);
    transition: width 0.2s ease;
  }

  .cancel-btn {
    padding: 0.45rem 0.75rem;
    min-height: 2.2rem;
    background: var(--danger);
    color: var(--danger-text);
    border: 1px solid var(--danger-text);
    border-radius: 6px;
    font-size: 0.85rem;
    font-weight: 700;
    cursor: pointer;
  }

  .export-btn {
    padding: 0.7rem 1rem;
    min-height: 2.75rem;
    background: var(--accent);
    color: var(--accent-ink);
    border: 1px solid var(--accent);
    border-radius: 8px;
    font-size: 0.95rem;
    font-weight: 800;
    cursor: pointer;
  }

  .export-btn:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  button:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .success-banner {
    padding: 0.6rem 0.75rem;
    border-radius: 6px;
    background: var(--success);
    color: var(--success-text);
    font-size: 0.8rem;
  }

  .success-title {
    font-weight: 700;
    margin-bottom: 0.2rem;
  }

  .success-path {
    font-size: 0.74rem;
    word-break: break-all;
    opacity: 0.9;
  }
</style>
