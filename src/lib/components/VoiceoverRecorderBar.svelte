<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { listen, type UnlistenFn } from '@tauri-apps/api/event';
  import { api } from '$lib/api';
  import type { EditorStore } from '$lib/stores/editorStore.svelte';
  import type { AudioInputDevice, VoiceoverErrorEvent, VoiceoverLevelEvent, VoiceoverStartInfo } from '$lib/types';

  interface Props {
    store: EditorStore;
    open: boolean;
    disabled?: boolean;
    onClose: () => void;
    onSaved: () => void;
    onToast: (message: string, type?: 'success' | 'error') => void;
    onUnlockAudio?: () => void;
  }

  let { store, open, disabled = false, onClose, onSaved, onToast, onUnlockAudio }: Props = $props();
  let devices = $state<AudioInputDevice[]>([]);
  let deviceId = $state('');
  let refreshing = $state(false);
  let listenersReady = $state(false);
  let listenerError = $state<string | null>(null);
  let countdownEnabled = $state(true);
  let countdown = $state(3);
  let error = $state<string | null>(null);
  let level = $state(0);
  let peak = $state(0);
  let lastSignalElapsed = $state(0);
  let deviceName = $state('');
  let discarding = $state(false);
  let mounted = false;
  let registeringListeners = false;
  let generation = 0;
  let activeRecordingId: string | null = null;
  let countdownTimer: ReturnType<typeof setInterval> | null = null;
  let startupTask: Promise<VoiceoverStartInfo> | null = null;
  let saveTask: Promise<void> | null = null;
  let cancelTask: Promise<void> | null = null;
  let pendingLevel: { payload: VoiceoverLevelEvent; now: number } | null = null;
  const unlisteners: UnlistenFn[] = [];

  const busy = $derived(store.voiceoverState !== 'idle');
  const recording = $derived(store.voiceoverState === 'recording');
  const silent = $derived(recording && store.voiceoverElapsed - lastSignalElapsed > 2);
  const timer = $derived.by(() => {
    const tenths = Math.floor(store.voiceoverElapsed * 10);
    return `${String(Math.floor(tenths / 600)).padStart(2, '0')}:${String(Math.floor(tenths / 10) % 60).padStart(2, '0')}.${tenths % 10}`;
  });

  function detectPlatform(): 'macos' | 'windows' | 'linux' | 'other' {
    if (typeof navigator === 'undefined') return 'other';
    const platform = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`.toLowerCase();
    if (platform.includes('mac')) return 'macos';
    if (platform.includes('win')) return 'windows';
    if (platform.includes('linux') || platform.includes('x11')) return 'linux';
    return 'other';
  }

  function describeError(cause: unknown): string {
    const raw = cause instanceof Error ? cause.message : String(cause);
    const message = raw.trim().replace(/\.+$/, '') || 'Microphone recording failed';
    if (/temporarily busy|in use by another|device is busy|microphone is (?:currently )?busy/i.test(message)) {
      return `${message}. Close other apps using the microphone or choose another input device.`;
    }
    const platformHint = (() => {
      switch (detectPlatform()) {
        case 'macos':
          return ' On macOS, open System Settings → Privacy & Security → Microphone and allow BuzzerCut.';
        case 'windows':
          return ' On Windows, open Settings → Privacy & security → Microphone and allow desktop apps.';
        case 'linux':
          return ' On Linux, check PipeWire/PulseAudio input settings and microphone permissions.';
        default:
          return '';
      }
    })();
    return `${message}. Check your microphone connection and permissions.${platformHint}`;
  }

  async function refreshDevices() {
    if (refreshing || busy) return;
    refreshing = true;
    error = null;
    try {
      const inputs = await api.listAudioInputDevices();
      if (!mounted) return;
      devices = inputs;
      if (!inputs.some((device) => device.id === deviceId)) {
        deviceId = inputs.find((device) => device.is_default)?.id ?? inputs[0]?.id ?? '';
      }
      if (inputs.length === 0) error = describeError('No microphone found');
    } catch (cause) {
      if (mounted) {
        devices = [];
        error = describeError(cause);
      }
    } finally {
      refreshing = false;
    }
  }

  $effect(() => {
    if (open) {
      untrack(() => {
        void ensureListeners();
        void refreshDevices();
      });
    }
  });

  function clearCountdown() {
    if (countdownTimer !== null) clearInterval(countdownTimer);
    countdownTimer = null;
  }

  function resetSession(restorePlayhead: boolean) {
    clearCountdown();
    store.isPlaying = false;
    store.shuttleRate = 1;
    if (restorePlayhead) store.reelTime = store.voiceoverStartTime;
    store.voiceoverState = 'idle';
    store.voiceoverElapsed = 0;
    store.voiceoverClockOriginMs = null;
    activeRecordingId = null;
    pendingLevel = null;
    startupTask = null;
    level = 0;
    peak = 0;
    lastSignalElapsed = 0;
  }

  // All exit paths use this method, including the parent editor's teardown.
  export function cancelRecording(): Promise<void> {
    if (cancelTask) return cancelTask;
    if (store.voiceoverState === 'idle') return Promise.resolve();
    generation += 1;
    clearCountdown();
    store.isPlaying = false;
    store.shuttleRate = 1;
    if (store.voiceoverState === 'countdown') {
      resetSession(true);
      return Promise.resolve();
    }
    store.voiceoverState = 'saving';
    discarding = true;
    const pendingStart = startupTask;
    const pendingSave = saveTask;
    cancelTask = (async () => {
      try {
        await api.cancelVoiceoverRecording();
        // Drain an IPC startup that may not yet have reserved its native session
        // when Cancel arrived, then cancel once more before allowing another take.
        if (pendingStart) {
          await pendingStart.catch(() => {});
          await api.cancelVoiceoverRecording();
        }
        if (pendingSave) await pendingSave;
      } finally {
        resetSession(true);
        discarding = false;
      }
    })().finally(() => { cancelTask = null; });
    return cancelTask;
  }

  async function discard() {
    try {
      await cancelRecording();
    } catch (cause) {
      if (mounted) {
        error = describeError(cause);
        onToast(`Could not discard voiceover: ${String(cause)}`, 'error');
      }
    }
  }

  async function beginCapture(token: number) {
    const recordingId = activeRecordingId;
    if (!mounted || disabled || token !== generation || !recordingId) return;
    store.voiceoverState = 'starting';
    try {
      startupTask = api.startVoiceoverRecording(deviceId || null, recordingId);
      const info = await startupTask;
      if (!mounted || token !== generation) return;
      deviceName = info.device_name;
      const now = performance.now();
      // Early level events can arrive before the command reply; anchor the clock
      // directly from the first PCM timestamp so steady-state sync can slew smoothly.
      const earlyLevel = pendingLevel;
      if (earlyLevel && Number.isFinite(earlyLevel.payload.elapsed_secs) && earlyLevel.payload.elapsed_secs >= 0) {
        store.voiceoverClockOriginMs = earlyLevel.now - earlyLevel.payload.elapsed_secs * 1000;
        store.voiceoverElapsed = Math.max(
          0,
          earlyLevel.payload.elapsed_secs,
          (now - store.voiceoverClockOriginMs) / 1000
        );
      } else {
        store.voiceoverClockOriginMs = now;
      }
      store.voiceoverState = 'recording';
      store.shuttleRate = 1;
      store.isPlaying = store.clips.length > 0 && store.voiceoverStartTime < store.totalDuration;
    } catch (cause) {
      if (!mounted || token !== generation) return;
      await api.cancelVoiceoverRecording().catch(() => {});
      if (!mounted || token !== generation) return;
      resetSession(true);
      error = describeError(cause);
      onToast(`Could not start voiceover: ${String(cause)}`, 'error');
    } finally {
      if (token === generation) startupTask = null;
    }
  }

  function record() {
    if (busy || disabled || refreshing || !listenersReady || devices.length === 0) return;
    if (!store.voiceoverMuteTimeline) onUnlockAudio?.();
    const token = ++generation;
    activeRecordingId = crypto.getRandomValues(new Uint32Array(4)).join('-');
    error = null;
    pendingLevel = null;
    store.voiceoverStartTime = store.reelTime;
    store.voiceoverElapsed = 0;
    store.voiceoverClockOriginMs = null;
    lastSignalElapsed = 0;
    store.isPlaying = false;
    store.shuttleRate = 1;
    if (!countdownEnabled) {
      void beginCapture(token);
      return;
    }
    countdown = 3;
    store.voiceoverState = 'countdown';
    countdownTimer = setInterval(() => {
      if (disabled) return;
      countdown -= 1;
      if (countdown <= 0) {
        clearCountdown();
        void beginCapture(token);
      }
    }, 1000);
  }

  export function stopAndSave(): Promise<void> {
    if (saveTask) return saveTask;
    if (store.voiceoverState !== 'recording') return Promise.resolve();
    const token = generation;
    const startTime = store.voiceoverStartTime;
    store.voiceoverState = 'saving';
    store.isPlaying = false;
    store.shuttleRate = 1;
    saveTask = (async () => {
      try {
        const prepared = await api.stopVoiceoverRecording();
        if (!mounted || token !== generation) return;
        store.addAudioClip(prepared, 1, {
          timelineOffset: startTime,
          volume: 1.0,
          duckUnderVideo: false,
        });
        resetSession(false);
        onSaved();
        onToast('Voiceover saved to A2', 'success');
      } catch (cause) {
        if (!mounted || token !== generation) return;
        await api.cancelVoiceoverRecording().catch(() => {});
        if (!mounted || token !== generation) return;
        resetSession(true);
        error = describeError(cause);
        onToast(`Could not save voiceover: ${String(cause)}`, 'error');
      }
    })().finally(() => { saveTask = null; });
    return saveTask;
  }

  async function ensureListeners() {
    if (!mounted || listenersReady || registeringListeners) return;
    registeringListeners = true;
    listenerError = null;
    const registered: UnlistenFn[] = [];
    async function register<T>(name: string, handler: (payload: T) => void) {
      const unlisten = await listen<T>(name, (event) => { if (mounted) handler(event.payload); });
      registered.push(unlisten);
    }
    try {
      await Promise.all([
        register<VoiceoverLevelEvent>('voiceover-level', (payload) => {
          if (payload.recording_id !== activeRecordingId) return;
          if (store.voiceoverState !== 'starting' && store.voiceoverState !== 'recording') return;
          const now = performance.now();
          pendingLevel = { payload, now };
          level = Number.isFinite(payload.level) ? Math.max(0, Math.min(1, payload.level)) : 0;
          peak = Number.isFinite(payload.peak) ? Math.max(0, Math.min(1, payload.peak)) : 0;
          if (level > 0.003 || peak > 0.01) lastSignalElapsed = payload.elapsed_secs;
          store.syncVoiceoverElapsed(payload.elapsed_secs, now);
        }),
        register<VoiceoverErrorEvent>('voiceover-error', (payload) => {
          if (payload.recording_id !== activeRecordingId) return;
          if (store.voiceoverState === 'idle' || store.voiceoverState === 'saving' || discarding) return;
          const message = payload.message;
          void (async () => {
            await cancelRecording().catch(() => {});
            if (!mounted) return;
            error = describeError(message);
            onToast(`Voiceover stopped: ${message}`, 'error');
          })();
        }),
      ]);
      if (!mounted) {
        for (const unlisten of registered) unlisten();
        return;
      }
      unlisteners.push(...registered);
      listenersReady = true;
    } catch (cause) {
      for (const unlisten of registered) unlisten();
      if (mounted) listenerError = describeError(cause);
    } finally {
      registeringListeners = false;
    }
  }

  onMount(() => {
    mounted = true;
    void ensureListeners();

    return () => {
      mounted = false;
      clearCountdown();
      void cancelRecording().catch((cause) => console.error('Failed to cancel voiceover on exit:', cause));
      for (const unlisten of unlisteners) unlisten();
      unlisteners.length = 0;
    };
  });
</script>

{#if open}
  <section class="recorder-bar" class:recording data-voiceover-recorder aria-label="Voiceover recorder">
    <div class="recorder-row">
      <strong class="recorder-title"><span class="rec-dot" aria-hidden="true"></span>Voiceover</strong>
      <label class="mic-picker">
        <span class="sr-only">Microphone</span>
        <select bind:value={deviceId} disabled={busy || refreshing || disabled} aria-label="Microphone">
          {#if devices.length === 0}<option value="">{refreshing ? 'Finding microphones…' : 'No microphone available'}</option>{/if}
          {#each devices as device (device.id)}
            <option value={device.id}>{device.name}{device.is_default ? ' (Default)' : ''}</option>
          {/each}
        </select>
      </label>
      <button type="button" onclick={refreshDevices} disabled={busy || refreshing || disabled} aria-label="Refresh microphones" title="Refresh microphones">↻ Refresh</button>
      <div class="meter" role="meter" aria-label="Microphone input level" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(level * 100)} aria-valuetext={`${Math.round(level * 100)} percent RMS, ${Math.round(peak * 100)} percent peak`}>
        <div class="meter-fill" style="width: {Math.sqrt(level) * 100}%;"></div>
        <div class="meter-peak" style="left: {Math.min(99, Math.sqrt(peak) * 100)}%;"></div>
      </div>
      <span class="elapsed" aria-label="Recording elapsed time">{timer}</span>
      <button type="button" class="close-btn" onclick={onClose} disabled={busy} aria-label="Close voiceover recorder">✕</button>
    </div>
    <div class="recorder-row options-row">
      <label><input type="checkbox" bind:checked={countdownEnabled} disabled={busy || disabled} /> 3s countdown</label>
      <label><input type="checkbox" checked={!store.voiceoverMuteTimeline} onchange={(event) => { const hear = event.currentTarget.checked; store.voiceoverMuteTimeline = !hear; if (hear) onUnlockAudio?.(); }} disabled={disabled} /> Hear timeline audio</label>
      <span class="session-status" role="status" title={deviceName}>
        {#if recording}<span class="rec-label">REC</span> Recording to A2{#if silent}<span class="signal-hint-inline"> · No signal detected — check microphone</span>{/if}
        {:else if store.voiceoverState === 'countdown'}Starting in {countdown}…
        {:else if store.voiceoverState === 'starting'}Connecting microphone…
        {:else if store.voiceoverState === 'saving'}{discarding ? 'Discarding…' : 'Saving take…'}
        {:else}Ready · A2{/if}
      </span>
      <div class="recorder-actions">
        {#if store.voiceoverState === 'countdown'}
          <button type="button" onclick={discard} {disabled}>Cancel Countdown</button>
        {:else if store.voiceoverState === 'starting' || recording}
          <button type="button" onclick={discard} {disabled}>Discard</button>
          {#if recording}<button type="button" class="save-btn" onclick={stopAndSave} {disabled} title="Stop & Save (Space / Enter)">■ Stop &amp; Save</button>{/if}
        {:else}
          <button type="button" class="record-btn" onclick={record} disabled={busy || disabled || refreshing || !listenersReady || devices.length === 0}>● Record</button>
        {/if}
      </div>
    </div>
    {#if listenerError || error}<p class="error-banner" role="alert">{listenerError ?? error}</p>{/if}
  </section>
{/if}

<style>
  .recorder-bar {
    flex-shrink: 0;
    box-sizing: border-box;
    padding: 0.5rem 0.65rem;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-left: 3px solid var(--accent);
    border-radius: 8px;
    display: flex;
    flex-direction: column;
    gap: 0.4rem;
    min-width: 0;
  }
  .recorder-bar.recording { border-left-color: var(--danger-text); }
  .recorder-row { display: flex; align-items: center; gap: 0.45rem; flex-wrap: wrap; }
  .recorder-title { display: inline-flex; align-items: center; gap: 0.4rem; font-size: 0.8rem; color: var(--text-primary); }
  .rec-dot { width: 0.5rem; height: 0.5rem; border-radius: 50%; background: var(--text-secondary); }
  .recording .rec-dot { background: var(--danger-text); animation: pulse 1.2s ease-in-out infinite; }
  .mic-picker { flex: 1; min-width: 8rem; }
  select { width: 100%; min-width: 0; }
  button, select {
    min-height: 1.9rem;
    border: 1px solid var(--border-control);
    border-radius: 5px;
    background: var(--bg-tertiary);
    color: var(--text-primary);
    padding: 0.25rem 0.5rem;
    font: inherit;
    font-size: 0.75rem;
  }
  button { cursor: pointer; font-weight: 700; }
  button:hover:not(:disabled) { border-color: var(--accent); background: var(--bg-hover); }
  button:disabled, select:disabled { opacity: 0.45; cursor: not-allowed; }
  button:focus-visible, select:focus-visible, input:focus-visible { outline: 2px solid var(--ring); outline-offset: 2px; }
  .record-btn { color: var(--danger-text); border-color: var(--danger-text); }
  .save-btn { background: var(--accent); color: var(--accent-ink); border-color: var(--accent); }
  .close-btn { margin-left: auto; }
  .meter { position: relative; width: clamp(3rem, 8vw, 7rem); height: 0.5rem; background: var(--bg-tertiary); border: 1px solid var(--border); border-radius: 3px; overflow: hidden; }
  .meter-fill { height: 100%; background: var(--accent); transition: width 60ms linear; }
  .meter-peak { position: absolute; top: 0; bottom: 0; width: 2px; background: var(--danger-text); }
  .elapsed { font-size: 0.8rem; font-variant-numeric: tabular-nums; color: var(--text-primary); min-width: 4.2rem; text-align: right; }
  .options-row { gap: 0.5rem 0.85rem; }
  .options-row label { display: inline-flex; align-items: center; gap: 0.3rem; font-size: 0.73rem; color: var(--text-secondary); }
  input { accent-color: var(--accent); margin: 0; }
  .session-status { font-size: 0.73rem; color: var(--text-secondary); }
  .rec-label { color: var(--danger-text); font-weight: 800; margin-right: 0.3rem; }
  .recorder-actions { display: flex; gap: 0.4rem; margin-left: auto; }
  .error-banner { margin: 0; font-size: 0.74rem; line-height: 1.4; color: var(--danger-text); background: var(--danger); padding: 0.4rem 0.5rem; border-radius: 4px; overflow-wrap: anywhere; }
  .signal-hint-inline { color: var(--text-secondary); }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }
  @keyframes pulse { 50% { opacity: 0.3; } }
  @media (prefers-reduced-motion: reduce) { .recording .rec-dot { animation: none; } .meter-fill { transition: none; } }
</style>
