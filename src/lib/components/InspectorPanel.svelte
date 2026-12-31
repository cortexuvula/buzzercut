<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { EditorStore } from '$lib/stores/editorStore.svelte';
  import {
    DEFAULT_COLOR_ADJUSTMENTS,
    type ColorAdjustments,
    type NormalizedCrop,
    type TransitionKind,
  } from '$lib/types';
  import {
    clampSpeed,
    clampTrimEdit,
    MIN_CLIP_DURATION,
    MIN_OVERLAY_DURATION,
    snapEndToDuration,
  } from '$lib/editor/timelineMath';

  interface Props {
    store: EditorStore;
    disabled?: boolean;
  }

  let { store, disabled = false }: Props = $props();

  const SPEED_PRESETS = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0];

  const TRANSITION_CATALOG: { value: TransitionKind; label: string }[] = [
    { value: 'cut', label: 'Hard Cut' },
    { value: 'fade', label: 'Fade' },
    { value: 'fade_black', label: 'Fade Black' },
    { value: 'fade_white', label: 'Fade White' },
    { value: 'wipe_left', label: 'Wipe Left' },
    { value: 'wipe_right', label: 'Wipe Right' },
    { value: 'slide_left', label: 'Slide Left' },
    { value: 'slide_right', label: 'Slide Right' },
    { value: 'zoom_in', label: 'Zoom In' },
  ];

  const COLOR_PRESETS: { label: string; color: ColorAdjustments }[] = [
    { label: 'Normal', color: { ...DEFAULT_COLOR_ADJUSTMENTS } },
    { label: 'Vivid', color: { brightness: 0.03, contrast: 1.15, saturation: 1.35, gamma: 1.0 } },
    { label: 'Punch', color: { brightness: -0.02, contrast: 1.3, saturation: 1.15, gamma: 0.95 } },
    { label: 'Warm', color: { brightness: 0.05, contrast: 1.08, saturation: 1.25, gamma: 1.1 } },
    { label: 'B&W', color: { brightness: 0.0, contrast: 1.2, saturation: 0.0, gamma: 1.0 } },
  ];

  let clipTab = $state<'general' | 'transform' | 'color'>('general');

  onDestroy(() => {
    store.commitTransaction();
  });

  function switchClipTab(tab: 'general' | 'transform' | 'color') {
    store.commitTransaction();
    clipTab = tab;
  }

  function finiteOr(raw: number, fallback: number): number {
    return Number.isFinite(raw) ? raw : fallback;
  }

  function commitSliderTransaction() {
    store.commitTransaction();
  }

  function updateCropField(
    uid: string,
    current: NormalizedCrop | null,
    field: keyof NormalizedCrop,
    raw: number
  ) {
    if (!Number.isFinite(raw)) return;
    const base: NormalizedCrop = current ?? { x: 0, y: 0, width: 1, height: 1 };
    const next = { ...base, [field]: raw };
    next.x = Math.max(0, Math.min(0.95, next.x));
    next.y = Math.max(0, Math.min(0.95, next.y));
    next.width = Math.max(0.05, Math.min(1 - next.x, next.width));
    next.height = Math.max(0.05, Math.min(1 - next.y, next.height));
    store.updateClip(uid, { crop: next }, true);
  }

  function updateColorField(
    uid: string,
    current: ColorAdjustments,
    field: keyof ColorAdjustments,
    raw: number
  ) {
    if (!Number.isFinite(raw)) return;
    store.updateClip(uid, { color: { ...current, [field]: raw } }, true);
  }

  function rotateClip(uid: string, current: number, delta: number) {
    const next = (((current + delta) % 360) + 360) % 360;
    store.updateClip(uid, { rotation: next });
  }
</script>

<section class="inspector-panel" aria-label="Selection inspector">
  {#if store.selectedClip}
    {@const clip = store.selectedClip}
    <div class="insp-header">
      <div class="insp-title-row">
        <h3>Clip Inspector</h3>
        <span class="badge">{clip.clip.file_name}</span>
      </div>
      <div class="tab-bar" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={clipTab === 'general'}
          class="tab-btn"
          class:active={clipTab === 'general'}
          onclick={() => switchClipTab('general')}
        >Timing & Audio</button>
        <button
          type="button"
          role="tab"
          aria-selected={clipTab === 'transform'}
          class="tab-btn"
          class:active={clipTab === 'transform'}
          onclick={() => switchClipTab('transform')}
        >Transform</button>
        <button
          type="button"
          role="tab"
          aria-selected={clipTab === 'color'}
          class="tab-btn"
          class:active={clipTab === 'color'}
          onclick={() => switchClipTab('color')}
        >Color</button>
      </div>
    </div>

    {#if clip.clip.missing}
      <div class="missing-box">
        <p>File missing on disk: <code>{clip.clip.source_path}</code></p>
        <button type="button" class="danger-btn" onclick={() => store.removeClip(clip.uid)} {disabled}>
          Remove Missing Clip
        </button>
      </div>
    {:else if clipTab === 'general'}
      {@const minSourceDur = Math.min(
        clip.clip.duration,
        MIN_CLIP_DURATION * Math.max(1, clampSpeed(clip.speed))
      )}
      <div class="insp-body">
        <div class="field-group">
          <div class="field-label-row">
            <span>Trim Bounds</span>
            <button
              type="button"
              class="mini-btn"
              onclick={() => store.updateClip(clip.uid, { trim_start: 0, trim_end: clip.clip.duration })}
              {disabled}
            >Reset</button>
          </div>
          <div class="two-col">
            <label class="num-field">
              <span>In (s)</span>
              <input
                type="number"
                min="0"
                max={Math.max(0, clip.trim_end - minSourceDur)}
                step="0.05"
                value={clip.trim_start}
                onchange={(e) => {
                  const raw = finiteOr(e.currentTarget.valueAsNumber, 0);
                  const rounded = Math.round(Math.max(0, raw) * 100) / 100;
                  const clamped = clampTrimEdit(
                    rounded,
                    clip.trim_end,
                    clip.clip.duration,
                    true,
                    clip.speed
                  );
                  store.updateClip(clip.uid, { trim_start: clamped.trim_start });
                  e.currentTarget.value = String(clamped.trim_start);
                }}
                {disabled}
              />
            </label>
            <label class="num-field">
              <span>Out (s)</span>
              <input
                type="number"
                min={Math.min(clip.clip.duration, clip.trim_start + minSourceDur)}
                max={clip.clip.duration}
                step="0.05"
                value={clip.trim_end}
                onchange={(e) => {
                  const raw = finiteOr(e.currentTarget.valueAsNumber, clip.clip.duration);
                  const snapped = snapEndToDuration(raw, clip.clip.duration);
                  const clamped = clampTrimEdit(
                    clip.trim_start,
                    snapped,
                    clip.clip.duration,
                    false,
                    clip.speed
                  );
                  store.updateClip(clip.uid, { trim_end: clamped.trim_end });
                  e.currentTarget.value = String(clamped.trim_end);
                }}
                {disabled}
              />
            </label>
          </div>
        </div>

        <div class="field-group">
          <div class="field-label-row">
            <span>Speed</span>
            <span class="val-pill">{clip.speed.toFixed(2)}×</span>
          </div>
          <div class="chip-row">
            {#each SPEED_PRESETS as sp (sp)}
              <button
                type="button"
                class="chip-btn"
                class:active={Math.abs(clip.speed - sp) < 0.01}
                onclick={() => store.updateClip(clip.uid, { speed: sp })}
                {disabled}
              >{sp}×</button>
            {/each}
          </div>
          <input
            type="range"
            min="0.25"
            max="4"
            step="0.05"
            value={clip.speed}
            oninput={(e) => store.updateClip(clip.uid, { speed: e.currentTarget.valueAsNumber }, true)}
            onchange={commitSliderTransaction}
            onpointerup={commitSliderTransaction}
            onpointercancel={commitSliderTransaction}
            onblur={commitSliderTransaction}
            {disabled}
          />
        </div>

        <div class="field-group">
          <div class="field-label-row">
            <span>Clip Audio</span>
            <label class="inline-check">
              <input
                type="checkbox"
                checked={clip.muted}
                onchange={(e) => store.updateClip(clip.uid, { muted: e.currentTarget.checked })}
                {disabled}
              />
              <span>Mute</span>
            </label>
          </div>
          <label class="slider-field">
            <span>Volume ({Math.round(clip.volume * 100)}%)</span>
            <input
              type="range"
              min="0"
              max="2"
              step="0.05"
              value={clip.volume}
              oninput={(e) => store.updateClip(clip.uid, { volume: e.currentTarget.valueAsNumber }, true)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              disabled={disabled || clip.muted}
            />
          </label>
          <div class="two-col">
            <label class="num-field">
              <span>Fade In (s)</span>
              <input
                type="number"
                min="0"
                max="10"
                step="0.1"
                value={clip.audio_fade_in}
                onchange={(e) => {
                  const val = Math.max(0, finiteOr(e.currentTarget.valueAsNumber, 0));
                  store.updateClip(clip.uid, { audio_fade_in: val });
                  e.currentTarget.value = String(val);
                }}
                disabled={disabled || clip.muted}
              />
            </label>
            <label class="num-field">
              <span>Fade Out (s)</span>
              <input
                type="number"
                min="0"
                max="10"
                step="0.1"
                value={clip.audio_fade_out}
                onchange={(e) => {
                  const val = Math.max(0, finiteOr(e.currentTarget.valueAsNumber, 0));
                  store.updateClip(clip.uid, { audio_fade_out: val });
                  e.currentTarget.value = String(val);
                }}
                disabled={disabled || clip.muted}
              />
            </label>
          </div>
        </div>
      </div>
    {:else if clipTab === 'transform'}
      {@const crop = clip.crop ?? { x: 0, y: 0, width: 1, height: 1 }}
      <div class="insp-body">
        <div class="field-group">
          <div class="field-label-row">
            <span>Rotate & Flip</span>
            <span class="val-pill">{clip.rotation}°</span>
          </div>
          <div class="chip-row">
            <button type="button" class="chip-btn" onclick={() => rotateClip(clip.uid, clip.rotation, -90)} {disabled}>↺ -90°</button>
            <button type="button" class="chip-btn" onclick={() => rotateClip(clip.uid, clip.rotation, 90)} {disabled}>↻ +90°</button>
            <button
              type="button"
              class="chip-btn"
              class:active={clip.flip_h}
              onclick={() => store.updateClip(clip.uid, { flip_h: !clip.flip_h })}
              {disabled}
            >Flip H</button>
            <button
              type="button"
              class="chip-btn"
              class:active={clip.flip_v}
              onclick={() => store.updateClip(clip.uid, { flip_v: !clip.flip_v })}
              {disabled}
            >Flip V</button>
          </div>
        </div>

        <div class="field-group">
          <div class="field-label-row">
            <span>Crop Frame</span>
            <button
              type="button"
              class="mini-btn"
              onclick={() => store.updateClip(clip.uid, { crop: null })}
              disabled={disabled || !clip.crop}
            >Reset Crop</button>
          </div>
          <label class="slider-field">
            <span>X ({Math.round(crop.x * 100)}%)</span>
            <input
              type="range" min="0" max="0.9" step="0.01" value={crop.x}
              oninput={(e) => updateCropField(clip.uid, clip.crop, 'x', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Y ({Math.round(crop.y * 100)}%)</span>
            <input
              type="range" min="0" max="0.9" step="0.01" value={crop.y}
              oninput={(e) => updateCropField(clip.uid, clip.crop, 'y', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Width ({Math.round(crop.width * 100)}%)</span>
            <input
              type="range" min="0.05" max={Math.max(0.05, 1 - crop.x)} step="0.01" value={crop.width}
              oninput={(e) => updateCropField(clip.uid, clip.crop, 'width', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Height ({Math.round(crop.height * 100)}%)</span>
            <input
              type="range" min="0.05" max={Math.max(0.05, 1 - crop.y)} step="0.01" value={crop.height}
              oninput={(e) => updateCropField(clip.uid, clip.crop, 'height', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
        </div>
      </div>
    {:else}
      <div class="insp-body">
        <div class="field-group">
          <div class="field-label-row">
            <span>Color Presets</span>
          </div>
          <div class="chip-row">
            {#each COLOR_PRESETS as cp (cp.label)}
              <button
                type="button"
                class="chip-btn"
                onclick={() => store.updateClip(clip.uid, { color: { ...cp.color } })}
                {disabled}
              >{cp.label}</button>
            {/each}
          </div>
        </div>

        <div class="field-group">
          <label class="slider-field">
            <span>Brightness ({clip.color.brightness.toFixed(2)})</span>
            <input
              type="range" min="-0.5" max="0.5" step="0.01" value={clip.color.brightness}
              oninput={(e) => updateColorField(clip.uid, clip.color, 'brightness', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Contrast ({clip.color.contrast.toFixed(2)})</span>
            <input
              type="range" min="0.2" max="2.5" step="0.02" value={clip.color.contrast}
              oninput={(e) => updateColorField(clip.uid, clip.color, 'contrast', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Saturation ({clip.color.saturation.toFixed(2)})</span>
            <input
              type="range" min="0" max="2.5" step="0.02" value={clip.color.saturation}
              oninput={(e) => updateColorField(clip.uid, clip.color, 'saturation', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          <label class="slider-field">
            <span>Gamma ({clip.color.gamma.toFixed(2)})</span>
            <input
              type="range" min="0.2" max="3.0" step="0.02" value={clip.color.gamma}
              oninput={(e) => updateColorField(clip.uid, clip.color, 'gamma', e.currentTarget.valueAsNumber)}
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
        </div>
      </div>
    {/if}

  {:else if store.selectedTransitionIndex >= 0}
    {@const tIdx = store.selectedTransitionIndex}
    {@const tr = store.transitions[tIdx] ?? { kind: 'cut', duration: 0 }}
    {@const eff = store.layout.transitions[tIdx]}
    <div class="insp-header">
      <div class="insp-title-row">
        <h3>Transition ({tIdx + 1} → {tIdx + 2})</h3>
      </div>
    </div>
    <div class="insp-body">
      <div class="field-group">
        <span class="field-label">Style</span>
        <div class="chip-grid">
          {#each TRANSITION_CATALOG as opt (opt.value)}
            <button
              type="button"
              class="chip-btn"
              class:active={tr.kind === opt.value}
              onclick={() =>
                store.setTransition(tIdx, {
                  kind: opt.value,
                  duration: opt.value === 'cut' ? 0 : Math.max(0.3, tr.duration || 0.5),
                })
              }
              {disabled}
            >{opt.label}</button>
          {/each}
        </div>
      </div>

      {#if tr.kind !== 'cut'}
        <div class="field-group">
          <label class="slider-field">
            <span>Duration ({tr.duration.toFixed(2)}s)</span>
            <input
              type="range"
              min="0.1"
              max="3"
              step="0.05"
              value={tr.duration}
              oninput={(e) =>
                store.setTransition(
                  tIdx,
                  { kind: tr.kind, duration: e.currentTarget.valueAsNumber },
                  true
                )
              }
              onchange={commitSliderTransaction}
              onpointerup={commitSliderTransaction}
              onpointercancel={commitSliderTransaction}
              onblur={commitSliderTransaction}
              {disabled}
            />
          </label>
          {#if eff && Math.abs(eff.duration - tr.duration) > 0.02}
            <p class="hint-note">
              Effective duration clamped to {eff.duration.toFixed(2)}s for adjacent clip length.
            </p>
          {/if}
        </div>
      {/if}
    </div>

  {:else if store.selectedAudio}
    {@const audio = store.selectedAudio}
    <div class="insp-header">
      <div class="insp-title-row">
        <h3>Audio Track</h3>
        <span class="badge">{audio.audio.file_name}</span>
      </div>
    </div>
    {#if audio.audio.missing}
      <div class="missing-box">
        <p>Audio file missing: <code>{audio.audio.source_path}</code></p>
        <button type="button" class="danger-btn" onclick={() => store.removeAudioClip(audio.uid)} {disabled}>
          Remove Missing Audio
        </button>
      </div>
    {:else}
      <div class="insp-body">
        <div class="field-group">
          <span class="field-label">Track Lane</span>
          <div class="chip-row">
            <button
              type="button"
              class="chip-btn"
              class:active={audio.track_index === 0}
              onclick={() => store.updateAudioClip(audio.uid, { track_index: 0 })}
              {disabled}
            >A1 Music</button>
            <button
              type="button"
              class="chip-btn"
              class:active={audio.track_index === 1}
              onclick={() => store.updateAudioClip(audio.uid, { track_index: 1 })}
              {disabled}
            >A2 SFX / VO</button>
          </div>
        </div>

        <div class="field-group">
          <div class="two-col">
            <label class="num-field">
              <span>Start At (s)</span>
              <input
                type="number" min="0" step="0.1" value={audio.timeline_offset}
                onchange={(e) => {
                  const val = Math.max(0, finiteOr(e.currentTarget.valueAsNumber, 0));
                  store.updateAudioClip(audio.uid, { timeline_offset: val });
                  e.currentTarget.value = String(val);
                }}
                {disabled}
              />
            </label>
            <label class="num-field">
              <span>Volume (%)</span>
              <input
                type="number" min="0" max="200" step="5" value={Math.round(audio.volume * 100)}
                onchange={(e) => {
                  const pct = Math.max(0, Math.min(200, finiteOr(e.currentTarget.valueAsNumber, 0)));
                  store.updateAudioClip(audio.uid, { volume: pct / 100 });
                  e.currentTarget.value = String(Math.round(pct));
                }}
                disabled={disabled || audio.muted}
              />
            </label>
          </div>
          <div class="two-col">
            <label class="num-field">
              <span>Trim In (s)</span>
              <input
                type="number" min="0" max={Math.max(0, audio.trim_end - MIN_CLIP_DURATION)} step="0.1" value={audio.trim_start}
                onchange={(e) => {
                  const raw = finiteOr(e.currentTarget.valueAsNumber, 0);
                  const clamped = clampTrimEdit(raw, audio.trim_end, audio.audio.duration, true);
                  store.updateAudioClip(audio.uid, { trim_start: clamped.trim_start });
                  e.currentTarget.value = String(clamped.trim_start);
                }}
                {disabled}
              />
            </label>
            <label class="num-field">
              <span>Trim Out (s)</span>
              <input
                type="number" min={Math.min(audio.audio.duration, audio.trim_start + MIN_CLIP_DURATION)} max={audio.audio.duration} step="0.1" value={audio.trim_end}
                onchange={(e) => {
                  const raw = finiteOr(e.currentTarget.valueAsNumber, audio.audio.duration);
                  const snapped = snapEndToDuration(raw, audio.audio.duration);
                  const clamped = clampTrimEdit(audio.trim_start, snapped, audio.audio.duration, false);
                  store.updateAudioClip(audio.uid, { trim_end: clamped.trim_end });
                  e.currentTarget.value = String(clamped.trim_end);
                }}
                {disabled}
              />
            </label>
          </div>
          <div class="two-col">
            <label class="num-field">
              <span>Fade In (s)</span>
              <input
                type="number" min="0" max="15" step="0.1" value={audio.fade_in}
                onchange={(e) => {
                  const val = Math.max(0, finiteOr(e.currentTarget.valueAsNumber, 0));
                  store.updateAudioClip(audio.uid, { fade_in: val });
                  e.currentTarget.value = String(val);
                }}
                {disabled}
              />
            </label>
            <label class="num-field">
              <span>Fade Out (s)</span>
              <input
                type="number" min="0" max="15" step="0.1" value={audio.fade_out}
                onchange={(e) => {
                  const val = Math.max(0, finiteOr(e.currentTarget.valueAsNumber, 0));
                  store.updateAudioClip(audio.uid, { fade_out: val });
                  e.currentTarget.value = String(val);
                }}
                {disabled}
              />
            </label>
          </div>
        </div>

        <div class="field-group">
          <label class="inline-check">
            <input
              type="checkbox"
              checked={audio.duck_under_video}
              onchange={(e) => store.updateAudioClip(audio.uid, { duck_under_video: e.currentTarget.checked })}
              {disabled}
            />
            <span>Auto-duck under video audio (-24 dB, 4:1)</span>
          </label>
          <label class="inline-check">
            <input
              type="checkbox"
              checked={audio.muted}
              onchange={(e) => store.updateAudioClip(audio.uid, { muted: e.currentTarget.checked })}
              {disabled}
            />
            <span>Mute track clip</span>
          </label>
        </div>

        <button type="button" class="danger-btn" onclick={() => store.removeAudioClip(audio.uid)} {disabled}>
          Remove Audio Clip
        </button>
      </div>
    {/if}

  {:else if store.selectedOverlay}
    {@const ov = store.selectedOverlay}
    <div class="insp-header">
      <div class="insp-title-row">
        <h3>Overlay ({ov.kind.replace('_', ' ')})</h3>
      </div>
    </div>
    <div class="insp-body">
      {#if ov.kind === 'text' || ov.kind === 'lower_third'}
        <div class="field-group">
          <label class="text-field">
            <span>{ov.kind === 'lower_third' ? 'Headline' : 'Text'}</span>
            <input
              type="text"
              value={ov.text}
              oninput={(e) => store.updateOverlay(ov.id, { text: e.currentTarget.value })}
              {disabled}
            />
          </label>
          {#if ov.kind === 'lower_third'}
            <label class="text-field">
              <span>Subtitle</span>
              <input
                type="text"
                value={ov.subtitle}
                oninput={(e) => store.updateOverlay(ov.id, { subtitle: e.currentTarget.value })}
                {disabled}
              />
            </label>
          {/if}
          <div class="two-col">
            <label class="num-field">
              <span>Font Size</span>
              <input
                type="number" min="12" max="120" value={ov.font_size}
                onchange={(e) => {
                  const val = Math.max(12, Math.min(120, finiteOr(e.currentTarget.valueAsNumber, 32)));
                  store.updateOverlay(ov.id, { font_size: val });
                  e.currentTarget.value = String(val);
                }}
                {disabled}
              />
            </label>
            <label class="color-field">
              <span>Text Color</span>
              <input
                type="color"
                value={ov.color.startsWith('#') ? ov.color : '#ffffff'}
                oninput={(e) => store.updateOverlay(ov.id, { color: e.currentTarget.value })}
                {disabled}
              />
            </label>
          </div>
          {#if ov.kind === 'lower_third'}
            <label class="color-field">
              <span>Accent Bar</span>
              <input
                type="color"
                value={ov.accent_color.startsWith('#') ? ov.accent_color : '#ff6b1a'}
                oninput={(e) => store.updateOverlay(ov.id, { accent_color: e.currentTarget.value })}
                {disabled}
              />
            </label>
          {/if}
        </div>
      {:else if ov.kind === 'scoreboard'}
        <div class="field-group">
          <div class="two-col">
            <label class="text-field">
              <span>Home Team</span>
              <input type="text" value={ov.home_team} oninput={(e) => store.updateOverlay(ov.id, { home_team: e.currentTarget.value })} {disabled} />
            </label>
            <label class="text-field">
              <span>Home Score</span>
              <input type="text" value={ov.home_score} oninput={(e) => store.updateOverlay(ov.id, { home_score: e.currentTarget.value })} {disabled} />
            </label>
          </div>
          <div class="two-col">
            <label class="text-field">
              <span>Away Team</span>
              <input type="text" value={ov.away_team} oninput={(e) => store.updateOverlay(ov.id, { away_team: e.currentTarget.value })} {disabled} />
            </label>
            <label class="text-field">
              <span>Away Score</span>
              <input type="text" value={ov.away_score} oninput={(e) => store.updateOverlay(ov.id, { away_score: e.currentTarget.value })} {disabled} />
            </label>
          </div>
          <div class="two-col">
            <label class="text-field">
              <span>Period / Clock</span>
              <input type="text" value={ov.period_label} oninput={(e) => store.updateOverlay(ov.id, { period_label: e.currentTarget.value })} {disabled} />
            </label>
            <label class="color-field">
              <span>Accent</span>
              <input
                type="color"
                value={ov.accent_color.startsWith('#') ? ov.accent_color : '#ff6b1a'}
                oninput={(e) => store.updateOverlay(ov.id, { accent_color: e.currentTarget.value })}
                {disabled}
              />
            </label>
          </div>
        </div>
      {:else if ov.kind === 'image'}
        <div class="field-group">
          <p class="hint-note">
            {#if ov.image_asset?.missing}
              Missing image file: <code>{ov.image_path}</code>
            {:else}
              Logo: <strong>{ov.image_asset?.file_name ?? ov.image_path}</strong>
            {/if}
          </p>
        </div>
      {/if}

      <div class="field-group">
        <div class="two-col">
          <label class="num-field">
            <span>Start (s)</span>
            <input
              type="number" min="0" step="0.1" value={ov.start_time}
              onchange={(e) => {
                const raw = finiteOr(e.currentTarget.valueAsNumber, 0);
                const val = Math.max(0, Math.min(ov.end_time - MIN_OVERLAY_DURATION, raw));
                store.updateOverlay(ov.id, { start_time: val });
                e.currentTarget.value = String(val);
              }}
              {disabled}
            />
          </label>
          <label class="num-field">
            <span>End (s)</span>
            <input
              type="number" min={ov.start_time + MIN_OVERLAY_DURATION} step="0.1" value={ov.end_time}
              onchange={(e) => {
                const raw = finiteOr(e.currentTarget.valueAsNumber, ov.end_time);
                const val = Math.max(ov.start_time + MIN_OVERLAY_DURATION, raw);
                store.updateOverlay(ov.id, { end_time: val });
                e.currentTarget.value = String(val);
              }}
              {disabled}
            />
          </label>
        </div>
        <label class="slider-field">
          <span>Opacity ({Math.round(ov.opacity * 100)}%)</span>
          <input
            type="range" min="0.05" max="1" step="0.05" value={ov.opacity}
            oninput={(e) => store.updateOverlay(ov.id, { opacity: e.currentTarget.valueAsNumber }, true)}
            onchange={commitSliderTransaction}
            onpointerup={commitSliderTransaction}
            onpointercancel={commitSliderTransaction}
            onblur={commitSliderTransaction}
            {disabled}
          />
        </label>
        <p class="hint-note">Tip: drag the overlay box directly on the preview stage to position or resize.</p>
      </div>

      <button type="button" class="danger-btn" onclick={() => store.removeOverlay(ov.id)} {disabled}>
        Remove Overlay
      </button>
    </div>

  {:else}
    <div class="empty-inspector">
      <h3>Inspector</h3>
      <p>Select a clip, transition pill, audio track item, or overlay on the timeline to edit its properties.</p>
      <dl class="shortcuts-list">
        <div><dt>Space</dt><dd>Play / Pause</dd></div>
        <div><dt>J / K / L</dt><dd>Shuttle -1× / Stop / +1×–2×</dd></div>
        <div><dt>S</dt><dd>Split clip at playhead</dd></div>
        <div><dt>I / O</dt><dd>Set selected clip In / Out</dd></div>
        <div><dt>Del</dt><dd>Remove selection</dd></div>
        <div><dt>⌘/Ctrl+Z</dt><dd>Undo / Shift+Z Redo</dd></div>
      </dl>
    </div>
  {/if}
</section>

<style>
  .inspector-panel {
    display: flex;
    flex-direction: column;
    gap: 0.6rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.7rem;
    overflow-y: auto;
    min-height: 0;
  }

  .insp-header {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
    border-bottom: 1px solid var(--border);
    padding-bottom: 0.5rem;
  }

  .insp-title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.4rem;
  }

  .insp-title-row h3,
  .empty-inspector h3 {
    margin: 0;
    font-size: 0.92rem;
    color: var(--accent-text);
  }

  .badge {
    font-size: 0.7rem;
    color: var(--text-secondary);
    background: var(--bg-tertiary);
    padding: 0.12rem 0.4rem;
    border-radius: 4px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 10rem;
  }

  .tab-bar {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 0.25rem;
  }

  .tab-btn {
    padding: 0.28rem 0.35rem;
    min-height: 1.75rem;
    font-size: 0.74rem;
    font-weight: 700;
    background: var(--bg-primary);
    color: var(--text-secondary);
    border: 1px solid var(--border);
    border-radius: 5px;
    cursor: pointer;
  }

  .tab-btn.active {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .insp-body {
    display: flex;
    flex-direction: column;
    gap: 0.65rem;
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.5rem 0.55rem;
  }

  .field-label-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 0.76rem;
    font-weight: 700;
    color: var(--text-secondary);
  }

  .field-label {
    font-size: 0.76rem;
    font-weight: 700;
    color: var(--text-secondary);
  }

  .val-pill {
    font-size: 0.72rem;
    color: var(--accent-text);
    font-variant-numeric: tabular-nums;
  }

  .two-col {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.4rem;
  }

  .num-field,
  .text-field,
  .color-field,
  .slider-field {
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
    font-size: 0.73rem;
    color: var(--text-secondary);
  }

  .num-field input,
  .text-field input {
    width: 100%;
    box-sizing: border-box;
    padding: 0.28rem 0.4rem;
    background: var(--bg-secondary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    font-size: 0.78rem;
  }

  .color-field input[type='color'] {
    width: 100%;
    height: 1.85rem;
    border: 1px solid var(--border-control);
    border-radius: 4px;
    background: var(--bg-secondary);
    padding: 2px;
    cursor: pointer;
  }

  .slider-field input[type='range'],
  .field-group > input[type='range'] {
    width: 100%;
    accent-color: var(--accent);
    margin: 0;
  }

  .chip-row {
    display: flex;
    flex-wrap: wrap;
    gap: 0.25rem;
  }

  .chip-grid {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 0.28rem;
  }

  .chip-btn,
  .mini-btn {
    padding: 0.22rem 0.45rem;
    min-height: 1.65rem;
    font-size: 0.72rem;
    font-weight: 700;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border-control);
    border-radius: 4px;
    cursor: pointer;
  }

  .chip-btn.active {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .inline-check {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    font-size: 0.75rem;
    color: var(--text-primary);
    cursor: pointer;
  }

  .danger-btn {
    padding: 0.4rem 0.65rem;
    min-height: 2rem;
    background: var(--danger);
    color: var(--danger-text);
    border: 1px solid var(--danger-text);
    border-radius: 6px;
    font-size: 0.78rem;
    font-weight: 700;
    cursor: pointer;
  }

  .missing-box {
    padding: 0.6rem;
    background: var(--danger);
    color: var(--danger-text);
    border-radius: 6px;
    font-size: 0.78rem;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }

  .missing-box p {
    margin: 0;
    word-break: break-all;
  }

  .hint-note {
    margin: 0;
    font-size: 0.72rem;
    color: var(--text-secondary);
    line-height: 1.35;
  }

  .empty-inspector {
    display: flex;
    flex-direction: column;
    gap: 0.55rem;
    font-size: 0.78rem;
    color: var(--text-secondary);
  }

  .empty-inspector p {
    margin: 0;
    line-height: 1.4;
  }

  .shortcuts-list {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 0.55rem;
  }

  .shortcuts-list > div {
    display: flex;
    justify-content: space-between;
    gap: 0.5rem;
  }

  .shortcuts-list dt {
    font-weight: 700;
    color: var(--accent-text);
    font-family: ui-monospace, monospace;
    font-size: 0.74rem;
  }

  .shortcuts-list dd {
    margin: 0;
    color: var(--text-secondary);
    font-size: 0.74rem;
  }
</style>
