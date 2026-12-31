<script lang="ts">
  import type {
    CustomExportSettings,
    ExportContainer,
    ExportPresetId,
    ExportPresetInfo,
    ExportResult,
    FramingMode,
  } from '$lib/types';

  interface Props {
    presets: ExportPresetInfo[];
    presetId: ExportPresetId;
    framingMode: FramingMode;
    customExportEnabled: boolean;
    customExport: CustomExportSettings;
    totalDuration: number;
    hasMissingClips: boolean;
    clipCount: number;
    isExporting: boolean;
    isCancelling?: boolean;
    exportProgress: number;
    lastExportResult: ExportResult | null;
    exportError: string | null;
    onSelectPreset: (preset: ExportPresetInfo) => void;
    onSelectFraming: (mode: FramingMode) => void;
    onToggleCustomExport: (enabled: boolean) => void;
    onUpdateCustomExport: (patch: Partial<CustomExportSettings>) => void;
    onStartExport: () => void;
    onCancelExport: () => void;
  }

  let {
    presets,
    presetId,
    framingMode,
    customExportEnabled,
    customExport,
    totalDuration,
    hasMissingClips,
    clipCount,
    isExporting,
    isCancelling = false,
    exportProgress,
    lastExportResult,
    exportError,
    onSelectPreset,
    onSelectFraming,
    onToggleCustomExport,
    onUpdateCustomExport,
    onStartExport,
    onCancelExport,
  }: Props = $props();

  const FRAMING_OPTIONS: { value: FramingMode; label: string; hint: string }[] = [
    { value: 'blur_fill', label: 'Blur-Fill', hint: 'Full frame over blurred background' },
    { value: 'center_crop', label: 'Center Crop', hint: 'Zoom & fill target frame' },
    { value: 'letterbox', label: 'Letterbox', hint: 'Fit with black bars' },
  ];

  const activeContainer = $derived<ExportContainer>(
    customExportEnabled ? customExport.container : 'mp4'
  );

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

  function selectContainer(container: ExportContainer) {
    onUpdateCustomExport({
      container,
      video_codec: container === 'webm' ? 'vp9' : 'h264',
    });
  }

  function parseOptionalInt(raw: string): number | null {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const n = Number(trimmed);
    return Number.isFinite(n) && n > 0 ? Math.round(n) : null;
  }

  function roundEvenOrNull(val: number | null): number | null {
    if (val === null) return null;
    const clamped = Math.max(16, Math.min(4096, val));
    return clamped % 2 === 0 ? clamped : clamped + 1;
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

  <!-- Collapsible Advanced / Custom Export Overrides (`GE9`) -->
  <div class="custom-box">
    <label class="custom-toggle">
      <input
        type="checkbox"
        checked={customExportEnabled}
        onchange={(e) => onToggleCustomExport(e.currentTarget.checked)}
        disabled={isExporting}
      />
      <span>Custom Export Overrides</span>
    </label>

    {#if customExportEnabled}
      <div class="custom-fields">
        <div class="segmented" role="radiogroup" aria-label="Export container and codec">
          <button
            type="button"
            role="radio"
            aria-checked={customExport.container === 'mp4'}
            class="seg-btn"
            class:active={customExport.container === 'mp4'}
            onclick={() => selectContainer('mp4')}
            disabled={isExporting}
          >MP4 (H.264)</button>
          <button
            type="button"
            role="radio"
            aria-checked={customExport.container === 'webm'}
            class="seg-btn"
            class:active={customExport.container === 'webm'}
            onclick={() => selectContainer('webm')}
            disabled={isExporting}
          >WebM (VP9)</button>
        </div>

        <div class="two-col">
          <label class="num-field">
            <span>Width (even)</span>
            <input
              type="number"
              min="16"
              max="4096"
              step="2"
              placeholder="Preset"
              value={customExport.width ?? ''}
              onchange={(e) => {
                const w = roundEvenOrNull(parseOptionalInt(e.currentTarget.value));
                onUpdateCustomExport({
                  width: w,
                  height: w === null ? null : (customExport.height ?? 1080),
                });
                e.currentTarget.value = w === null ? '' : String(w);
              }}
              disabled={isExporting}
            />
          </label>
          <label class="num-field">
            <span>Height (even)</span>
            <input
              type="number"
              min="16"
              max="4096"
              step="2"
              placeholder="Preset"
              value={customExport.height ?? ''}
              onchange={(e) => {
                const h = roundEvenOrNull(parseOptionalInt(e.currentTarget.value));
                onUpdateCustomExport({
                  height: h,
                  width: h === null ? null : (customExport.width ?? 1920),
                });
                e.currentTarget.value = h === null ? '' : String(h);
              }}
              disabled={isExporting}
            />
          </label>
        </div>

        <div class="two-col">
          <label class="num-field">
            <span>FPS (1–120)</span>
            <input
              type="number"
              min="1"
              max="120"
              step="1"
              placeholder="Auto"
              value={customExport.fps ?? ''}
              onchange={(e) => {
                const rawFps = parseOptionalInt(e.currentTarget.value);
                const fps = rawFps === null ? null : Math.max(1, Math.min(120, rawFps));
                onUpdateCustomExport({ fps });
                e.currentTarget.value = fps === null ? '' : String(fps);
              }}
              disabled={isExporting}
            />
          </label>
          <label class="num-field">
            <span>CRF (0–51)</span>
            <input
              type="number"
              min="0"
              max="51"
              step="1"
              placeholder={customExport.container === 'webm' ? '30' : 'Preset'}
              value={customExport.crf ?? ''}
              onchange={(e) => {
                const trimmed = e.currentTarget.value.trim();
                const parsed = trimmed === '' ? null : Number(trimmed);
                const crf =
                  parsed !== null && Number.isFinite(parsed)
                    ? Math.max(0, Math.min(51, Math.round(parsed)))
                    : null;
                onUpdateCustomExport({
                  crf,
                  video_bitrate_kbps: crf !== null ? null : customExport.video_bitrate_kbps,
                });
                e.currentTarget.value = crf === null ? '' : String(crf);
              }}
              disabled={isExporting}
            />
          </label>
        </div>

        <label class="num-field">
          <span>Target Bitrate (kbps, overrides CRF)</span>
          <input
            type="number"
            min="200"
            max="100000"
            step="500"
            placeholder="Optional (e.g. 8000)"
            value={customExport.video_bitrate_kbps ?? ''}
            onchange={(e) => {
              const rawBr = parseOptionalInt(e.currentTarget.value);
              const br = rawBr === null ? null : Math.max(200, Math.min(100000, rawBr));
              onUpdateCustomExport({ video_bitrate_kbps: br });
              e.currentTarget.value = br === null ? '' : String(br);
            }}
            disabled={isExporting}
          />
        </label>

        <label class="custom-toggle sub">
          <input
            type="checkbox"
            checked={customExport.loudnorm}
            onchange={(e) => onUpdateCustomExport({ loudnorm: e.currentTarget.checked })}
            disabled={isExporting}
          />
          <span>Normalize Loudness (EBU R128)</span>
        </label>
      </div>
    {/if}
  </div>

  {#if durationAdvisory}
    <div class="advisory-banner" role="note">
      {durationAdvisory}
    </div>
  {/if}

  {#if hasMissingClips}
    <div class="error-banner" role="alert">
      Remove missing clip, audio, or overlay file(s) before exporting.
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
        <span>Exporting highlight video...</span>
        <span class="pct">{exportProgress.toFixed(0)}%</span>
      </div>
      <div class="progress-track">
        <div class="progress-fill" style="width: {Math.max(0, Math.min(100, exportProgress))}%"></div>
      </div>
      <button type="button" class="cancel-btn" onclick={onCancelExport} disabled={isCancelling}>
        {isCancelling ? 'Cancelling...' : 'Cancel Export'}
      </button>
    </div>
  {:else}
    <button
      type="button"
      class="export-btn"
      onclick={onStartExport}
      disabled={clipCount === 0 || hasMissingClips}
    >
      Export Video (.{activeContainer})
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
    gap: 0.65rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.75rem;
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
    font-size: 0.95rem;
    color: var(--accent-text);
  }

  .duration-pill {
    font-size: 0.75rem;
    font-weight: 700;
    color: var(--text-primary);
    background: var(--bg-tertiary);
    border: 1px solid var(--border-control);
    padding: 0.12rem 0.45rem;
    border-radius: 999px;
    font-variant-numeric: tabular-nums;
  }

  .preset-grid {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }

  .preset-card {
    text-align: left;
    padding: 0.45rem 0.6rem;
    min-height: auto;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-left: 3px solid transparent;
    border-radius: 6px;
    cursor: pointer;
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
    gap: 0.4rem;
  }

  .preset-label {
    font-size: 0.82rem;
    font-weight: 700;
  }

  .aspect-badge {
    font-size: 0.68rem;
    font-weight: 700;
    padding: 0.08rem 0.35rem;
    border-radius: 4px;
    background: var(--bg-secondary);
    border: 1px solid var(--border-control);
    color: var(--accent-text);
  }

  .preset-sub {
    margin-top: 0.15rem;
    font-size: 0.71rem;
    color: var(--text-secondary);
  }

  .control-group {
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
  }

  .group-label {
    font-size: 0.76rem;
    font-weight: 700;
    color: var(--text-secondary);
  }

  .segmented {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(4.2rem, 1fr));
    gap: 0.3rem;
  }

  .seg-btn {
    padding: 0.32rem 0.4rem;
    min-height: 1.85rem;
    font-size: 0.74rem;
    font-weight: 700;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 5px;
    cursor: pointer;
  }

  .seg-btn.active {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
    font-weight: 800;
  }

  .custom-box {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.5rem 0.6rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .custom-toggle {
    display: flex;
    align-items: center;
    gap: 0.4rem;
    font-size: 0.78rem;
    font-weight: 700;
    color: var(--text-primary);
    cursor: pointer;
  }

  .custom-toggle.sub {
    font-size: 0.74rem;
    font-weight: 600;
    color: var(--text-secondary);
  }

  .custom-fields {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
  }

  .two-col {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.4rem;
  }

  .num-field {
    display: flex;
    flex-direction: column;
    gap: 0.18rem;
    font-size: 0.71rem;
    color: var(--text-secondary);
  }

  .num-field input {
    width: 100%;
    box-sizing: border-box;
    padding: 0.28rem 0.4rem;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    font-size: 0.76rem;
  }

  .advisory-banner {
    padding: 0.5rem 0.6rem;
    border-radius: 6px;
    background: var(--bg-tertiary);
    border: 1px solid var(--amber);
    color: var(--text-primary);
    font-size: 0.74rem;
    line-height: 1.35;
  }

  .error-banner {
    padding: 0.5rem 0.6rem;
    border-radius: 6px;
    background: var(--danger);
    color: var(--danger-text);
    font-size: 0.76rem;
    line-height: 1.35;
    word-break: break-word;
    max-height: 10rem;
    overflow-y: auto;
  }

  .progress-box {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
    padding: 0.65rem;
    background: var(--bg-primary);
    border: 1px solid var(--accent-border);
    border-radius: 8px;
  }

  .progress-top {
    display: flex;
    justify-content: space-between;
    font-size: 0.8rem;
    font-weight: 600;
  }

  .pct {
    font-variant-numeric: tabular-nums;
    color: var(--accent-text);
  }

  .progress-track {
    width: 100%;
    height: 7px;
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
    padding: 0.4rem 0.7rem;
    min-height: 2rem;
    background: var(--danger);
    color: var(--danger-text);
    border: 1px solid var(--danger-text);
    border-radius: 6px;
    font-size: 0.8rem;
    font-weight: 700;
    cursor: pointer;
  }

  .export-btn {
    padding: 0.62rem 0.9rem;
    min-height: 2.5rem;
    background: var(--accent);
    color: var(--accent-ink);
    border: 1px solid var(--accent);
    border-radius: 8px;
    font-size: 0.9rem;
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
    padding: 0.55rem 0.65rem;
    border-radius: 6px;
    background: var(--success);
    color: var(--success-text);
    font-size: 0.76rem;
  }

  .success-title {
    font-weight: 700;
    margin-bottom: 0.15rem;
  }

  .success-path {
    font-size: 0.7rem;
    word-break: break-all;
    opacity: 0.9;
  }
</style>
