import { api } from '$lib/api';
import {
  clampSpeed,
  clipEffectiveDuration,
  clampTrimEdit,
  computeSplitPoint,
  computeTimelineLayout,
  MIN_OVERLAY_DURATION,
  resolveTimelineFps,
  type TimelineLayout,
} from '$lib/editor/timelineMath';
import {
  DEFAULT_COLOR_ADJUSTMENTS,
  type AudioTrackItem,
  type AudioWaveformData,
  type BoundaryTransition,
  type ClipThumbnailStrip,
  type CustomExportSettings,
  type EditorLaunchRequest,
  type EditorOverlayItem,
  type EditorProject,
  type EditorProjectSummary,
  type EditorSelection,
  type ExportPresetId,
  type ExportPresetInfo,
  type FramingMode,
  type LoadedEditorProject,
  type NleTimelineItem,
  type OverlayKind,
  type PreparedAudioAsset,
  type PreparedEditorClip,
  type PreparedImageAsset,
} from '$lib/types';

const MAX_UNDO_HISTORY = 100;

interface UndoSnapshot {
  clips: NleTimelineItem[];
  transitions: BoundaryTransition[];
  audioClips: AudioTrackItem[];
  overlays: EditorOverlayItem[];
  presetId: ExportPresetId;
  framingMode: FramingMode;
  customExport: CustomExportSettings | null;
  customExportEnabled: boolean;
}

let uidSeq = 0;
function nextUid(prefix: string): string {
  uidSeq += 1;
  return `${prefix}_${uidSeq}_${Date.now()}`;
}

function cloneSnapshot(snap: UndoSnapshot): UndoSnapshot {
  // Entries read back from the reactive history arrays are Svelte proxies.
  // structuredClone rejects those proxies unless they are snapshotted first.
  return structuredClone($state.snapshot(snap));
}

function clipItemChanged(prev: NleTimelineItem, next: NleTimelineItem): boolean {
  if (
    prev.trim_start !== next.trim_start ||
    prev.trim_end !== next.trim_end ||
    prev.speed !== next.speed ||
    prev.volume !== next.volume ||
    prev.muted !== next.muted ||
    prev.audio_fade_in !== next.audio_fade_in ||
    prev.audio_fade_out !== next.audio_fade_out ||
    prev.rotation !== next.rotation ||
    prev.flip_h !== next.flip_h ||
    prev.flip_v !== next.flip_v
  ) {
    return true;
  }
  if ((prev.crop === null) !== (next.crop === null)) return true;
  if (
    prev.crop &&
    next.crop &&
    (prev.crop.x !== next.crop.x ||
      prev.crop.y !== next.crop.y ||
      prev.crop.width !== next.crop.width ||
      prev.crop.height !== next.crop.height)
  ) {
    return true;
  }
  return (
    prev.color.brightness !== next.color.brightness ||
    prev.color.contrast !== next.color.contrast ||
    prev.color.saturation !== next.color.saturation ||
    prev.color.gamma !== next.color.gamma
  );
}

function audioItemChanged(prev: AudioTrackItem, next: AudioTrackItem): boolean {
  return (
    prev.track_index !== next.track_index ||
    prev.timeline_offset !== next.timeline_offset ||
    prev.trim_start !== next.trim_start ||
    prev.trim_end !== next.trim_end ||
    prev.volume !== next.volume ||
    prev.muted !== next.muted ||
    prev.fade_in !== next.fade_in ||
    prev.fade_out !== next.fade_out ||
    prev.duck_under_video !== next.duck_under_video
  );
}

function overlayItemChanged(prev: EditorOverlayItem, next: EditorOverlayItem): boolean {
  return (
    prev.kind !== next.kind ||
    prev.start_time !== next.start_time ||
    prev.end_time !== next.end_time ||
    prev.x !== next.x ||
    prev.y !== next.y ||
    prev.width !== next.width ||
    prev.height !== next.height ||
    prev.opacity !== next.opacity ||
    prev.text !== next.text ||
    prev.subtitle !== next.subtitle ||
    prev.font_family !== next.font_family ||
    prev.font_size !== next.font_size ||
    prev.color !== next.color ||
    prev.background_color !== next.background_color ||
    prev.accent_color !== next.accent_color ||
    prev.text_align !== next.text_align ||
    prev.home_team !== next.home_team ||
    prev.away_team !== next.away_team ||
    prev.home_score !== next.home_score ||
    prev.away_score !== next.away_score ||
    prev.period_label !== next.period_label ||
    prev.image_path !== next.image_path ||
    prev.image_asset !== next.image_asset
  );
}

export function createDefaultTimelineItem(clip: PreparedEditorClip): NleTimelineItem {
  return {
    uid: nextUid('clip'),
    clip,
    trim_start: 0,
    trim_end: clip.duration,
    speed: 1.0,
    volume: 1.0,
    muted: false,
    audio_fade_in: 0,
    audio_fade_out: 0,
    rotation: 0,
    flip_h: false,
    flip_v: false,
    crop: null,
    color: { ...DEFAULT_COLOR_ADJUSTMENTS },
  };
}

export function createDefaultOverlay(
  kind: OverlayKind,
  startTime: number,
  maxDuration: number,
  imageAsset?: PreparedImageAsset,
  stageAspect = 16 / 9
): EditorOverlayItem {
  const safeStart = Math.max(0, startTime);
  const safeEnd = Math.max(safeStart + 0.5, Math.min(Math.max(maxDuration, safeStart + 3), safeStart + 3));

  if (kind === 'image' && imageAsset) {
    const imageAspect =
      imageAsset.width > 0 && imageAsset.height > 0 ? imageAsset.width / imageAsset.height : 1;
    const safeStageAspect =
      Number.isFinite(stageAspect) && stageAspect > 0 ? stageAspect : 16 / 9;
    // Normalized height must multiply by `stageAspect` so exported pixel aspect
    // `(width * targetW) / (height * targetH)` preserves `imageAspect` on non-square canvases.
    let width = 0.16;
    let height = (width * safeStageAspect) / imageAspect;
    if (height > 0.35) {
      height = 0.35;
      width = (height * imageAspect) / safeStageAspect;
    } else if (height < 0.06) {
      height = 0.06;
      width = (height * imageAspect) / safeStageAspect;
    }
    width = Math.max(0.06, Math.min(0.8, Math.round(width * 1000) / 1000));
    height = Math.max(0.04, Math.min(0.8, Math.round(height * 1000) / 1000));
    const x = Math.max(0.02, Math.min(0.96 - width, Math.round((0.96 - width) * 1000) / 1000));
    return {
      id: nextUid('ov'),
      kind: 'image',
      start_time: safeStart,
      end_time: safeEnd,
      x,
      y: 0.05,
      width,
      height,
      opacity: 0.9,
      text: '',
      subtitle: '',
      font_family: '',
      font_size: 24,
      color: '#ffffff',
      background_color: 'transparent',
      accent_color: '#ff6b1a',
      text_align: 'center',
      home_team: '',
      away_team: '',
      home_score: '',
      away_score: '',
      period_label: '',
      image_path: imageAsset.source_path,
      image_asset: imageAsset,
    };
  }

  if (kind === 'lower_third') {
    return {
      id: nextUid('ov'),
      kind: 'lower_third',
      start_time: safeStart,
      end_time: safeEnd,
      x: 0.05,
      y: 0.78,
      width: 0.44,
      height: 0.14,
      opacity: 1,
      text: 'BUZZER BEATER',
      subtitle: '4th Quarter · Game Winner',
      font_family: '',
      font_size: 28,
      color: '#f5efe6',
      background_color: 'rgba(14, 12, 10, 0.86)',
      accent_color: '#ff6b1a',
      text_align: 'left',
      home_team: '',
      away_team: '',
      home_score: '',
      away_score: '',
      period_label: '',
      image_path: null,
      image_asset: null,
    };
  }

  if (kind === 'scoreboard') {
    return {
      id: nextUid('ov'),
      kind: 'scoreboard',
      start_time: safeStart,
      end_time: safeEnd,
      x: 0.04,
      y: 0.04,
      width: 0.42,
      height: 0.09,
      opacity: 1,
      text: '',
      subtitle: '',
      font_family: '',
      font_size: 22,
      color: '#f5efe6',
      background_color: 'rgba(14, 12, 10, 0.9)',
      accent_color: '#ff6b1a',
      text_align: 'center',
      home_team: 'HOME',
      away_team: 'AWAY',
      home_score: '98',
      away_score: '96',
      period_label: 'Q4 0:04',
      image_path: null,
      image_asset: null,
    };
  }

  return {
    id: nextUid('ov'),
    kind: 'text',
    start_time: safeStart,
    end_time: safeEnd,
    x: 0.2,
    y: 0.1,
    width: 0.6,
    height: 0.14,
    opacity: 1,
    text: 'HIGHLIGHT REEL',
    subtitle: '',
    font_family: '',
    font_size: 44,
    color: '#ffffff',
    background_color: 'rgba(0, 0, 0, 0.45)',
    accent_color: '#ff6b1a',
    text_align: 'center',
    home_team: '',
    away_team: '',
    home_score: '',
    away_score: '',
    period_label: '',
    image_path: null,
    image_asset: null,
  };
}

/**
 * Reactive Svelte 5 runes store managing all Pro NLE Core state, Undo/Redo,
 * media analysis caches, and debounced SQLite v2 project auto-persistence.
 */
export class EditorStore {
  projectId = $state<string>(nextUid('proj'));
  projectName = $state<string>('Highlight Project');
  sourceVideoPath = $state<string | null>(null);
  isPersisted = $state<boolean>(false);
  projects = $state<EditorProjectSummary[]>([]);

  presets = $state<ExportPresetInfo[]>([]);
  presetId = $state<ExportPresetId>('youtube_1080p');
  framingMode = $state<FramingMode>('letterbox');
  customExportEnabled = $state<boolean>(false);
  customExport = $state<CustomExportSettings>({
    container: 'mp4',
    video_codec: 'h264',
    width: null,
    height: null,
    fps: null,
    crf: null,
    video_bitrate_kbps: null,
    loudnorm: false,
  });

  clips = $state<NleTimelineItem[]>([]);
  transitions = $state<BoundaryTransition[]>([]);
  audioClips = $state<AudioTrackItem[]>([]);
  overlays = $state<EditorOverlayItem[]>([]);

  reelTime = $state<number>(0);
  isPlaying = $state<boolean>(false);
  shuttleRate = $state<number>(1);
  voiceoverState = $state<'idle' | 'countdown' | 'starting' | 'recording' | 'saving'>('idle');
  voiceoverStartTime = $state<number>(0);
  voiceoverElapsed = $state<number>(0);
  voiceoverClockOriginMs = $state<number | null>(null);
  voiceoverMuteTimeline = $state<boolean>(true);
  zoom = $state<number>(1);
  snapEnabled = $state<boolean>(true);
  selection = $state<EditorSelection>(null);
  isPointerDragging = $state<boolean>(false);
  activeTrimPreview = $state<{ uid: string; sourceTime: number } | null>(null);

  thumbnails = $state<Record<string, ClipThumbnailStrip>>({});
  waveforms = $state<Record<string, AudioWaveformData>>({});

  undoStack = $state<UndoSnapshot[]>([]);
  redoStack = $state<UndoSnapshot[]>([]);

  private transactionBase: UndoSnapshot | null = null;
  private transactionDirty = false;
  private saveReady = false;
  private saveTimer: ReturnType<typeof setTimeout> | null = null;
  private pendingProject: EditorProject | null = null;
  private latestProject: EditorProject | null = null;
  private savingProjectCounts = new Map<string, number>();
  private saveChain: Promise<void> = Promise.resolve();
  private inFlightThumbs = new Set<string>();
  private inFlightWaves = new Set<string>();
  private lastVoiceoverReportedElapsed = -1;
  private lastSyncedClockOriginMs: number | null = null;

  readonly layout: TimelineLayout = $derived(
    computeTimelineLayout(this.clips, this.transitions, this.getEstimatedExportFps())
  );

  readonly totalDuration = $derived(this.layout.totalDuration);

  getVoiceoverCaptureElapsed(nowMs: number): number {
    if (this.voiceoverState !== 'recording' || this.voiceoverClockOriginMs === null) {
      this.lastVoiceoverReportedElapsed = -1;
      this.lastSyncedClockOriginMs = null;
      return this.voiceoverElapsed;
    }
    const elapsed = Math.max(0, (nowMs - this.voiceoverClockOriginMs) / 1000);
    this.voiceoverElapsed = Math.max(this.voiceoverElapsed, elapsed);
    return this.voiceoverElapsed;
  }

  syncVoiceoverElapsed(elapsedSecs: number, nowMs: number) {
    if (
      this.voiceoverState !== 'recording' ||
      this.voiceoverClockOriginMs === null ||
      !Number.isFinite(elapsedSecs) ||
      elapsedSecs < 0
    ) {
      return;
    }
    // Reset tracker whenever a new take establishes a fresh voiceoverClockOriginMs.
    if (this.voiceoverClockOriginMs !== this.lastSyncedClockOriginMs) {
      this.lastVoiceoverReportedElapsed = -1;
      this.lastSyncedClockOriginMs = this.voiceoverClockOriginMs;
    }
    const projected = this.getVoiceoverCaptureElapsed(nowMs);
    // Ignore stale timeout-flush events whose PCM elapsed time has not advanced,
    // so bursty capture callbacks never drag the local playhead clock backwards.
    if (elapsedSecs <= this.lastVoiceoverReportedElapsed + 1e-6) {
      return;
    }
    this.lastVoiceoverReportedElapsed = elapsedSecs;

    const delta = elapsedSecs - projected;
    if (Math.abs(delta) < 0.015) return;
    // Slew gently toward PCM sample time; keep backward slews tiny (<1/4 frame)
    // so monotonic playhead motion never stalls or jumps backwards.
    const correction = Math.max(-0.004, Math.min(0.015, delta * 0.15));
    const corrected = Math.max(0, projected + correction);
    const nextOriginMs = nowMs - corrected * 1000;
    this.voiceoverClockOriginMs = nextOriginMs;
    this.lastSyncedClockOriginMs = nextOriginMs;
    this.voiceoverElapsed = Math.max(this.voiceoverElapsed, corrected);
  }

  readonly activePreset = $derived(
    this.presets.find((p) => p.id === this.presetId) ?? null
  );

  readonly hasMissingAssets = $derived(
    this.clips.some((c) => c.clip.missing) ||
      this.audioClips.some((a) => a.audio.missing) ||
      this.overlays.some((o) => o.kind === 'image' && Boolean(o.image_asset?.missing))
  );

  readonly canUndo = $derived(this.undoStack.length > 0);
  readonly canRedo = $derived(this.redoStack.length > 0);

  readonly selectedClip = $derived.by(() => {
    const sel = this.selection;
    return sel?.kind === 'clip' ? this.clips.find((c) => c.uid === sel.uid) ?? null : null;
  });

  readonly selectedAudio = $derived.by(() => {
    const sel = this.selection;
    return sel?.kind === 'audio' ? this.audioClips.find((a) => a.uid === sel.uid) ?? null : null;
  });

  readonly selectedOverlay = $derived.by(() => {
    const sel = this.selection;
    return sel?.kind === 'overlay' ? this.overlays.find((o) => o.id === sel.id) ?? null : null;
  });

  readonly selectedTransitionIndex = $derived(
    this.selection?.kind === 'transition' &&
      this.selection.index >= 0 &&
      this.selection.index < Math.max(0, this.clips.length - 1)
      ? this.selection.index
      : -1
  );

  readonly canSplitAtPlayhead = $derived.by(() => {
    const target =
      this.selectedClip ??
      (() => {
        const seg = this.layout.segments.find(
          (s) => !s.missing && this.reelTime > s.startTime && this.reelTime < s.endTime
        );
        return seg ? this.clips[seg.index] ?? null : null;
      })();
    if (!target) return false;
    return computeSplitPoint(this.layout, target, this.reelTime) !== null;
  });

  private captureSnapshot(): UndoSnapshot {
    return cloneSnapshot({
      clips: $state.snapshot(this.clips),
      transitions: $state.snapshot(this.transitions),
      audioClips: $state.snapshot(this.audioClips),
      overlays: $state.snapshot(this.overlays),
      presetId: this.presetId,
      framingMode: this.framingMode,
      customExport: this.customExportEnabled ? $state.snapshot(this.customExport) : null,
      customExportEnabled: this.customExportEnabled,
    });
  }

  private restoreSnapshot(snap: UndoSnapshot) {
    const copy = cloneSnapshot(snap);
    this.clips = copy.clips;
    this.transitions = copy.transitions;
    this.audioClips = copy.audioClips;
    this.overlays = copy.overlays;
    this.presetId = copy.presetId;
    this.framingMode = copy.framingMode;
    this.customExportEnabled = copy.customExportEnabled;
    if (copy.customExport) {
      this.customExport = copy.customExport;
    }
    this.syncTransitionLength();
    this.reconcileSelection();
    this.clampPlayhead();
    this.scheduleSave();
  }

  private reconcileSelection() {
    const sel = this.selection;
    if (!sel) return;
    switch (sel.kind) {
      case 'clip':
        if (!this.clips.some((c) => c.uid === sel.uid)) {
          this.selection = null;
        }
        break;
      case 'audio':
        if (!this.audioClips.some((a) => a.uid === sel.uid)) {
          this.selection = null;
        }
        break;
      case 'overlay':
        if (!this.overlays.some((o) => o.id === sel.id)) {
          this.selection = null;
        }
        break;
      case 'transition':
        if (sel.index < 0 || sel.index >= Math.max(0, this.clips.length - 1)) {
          this.selection = null;
        }
        break;
    }
  }

  setPointerDragging(dragging: boolean) {
    this.isPointerDragging = dragging;
  }

  setTrimPreview(preview: { uid: string; sourceTime: number } | null) {
    this.activeTrimPreview = preview;
  }

  private resetTransientState() {
    this.transactionBase = null;
    this.transactionDirty = false;
    this.isPointerDragging = false;
    this.activeTrimPreview = null;
  }

  private pushUndo(base?: UndoSnapshot) {
    if (!base && this.transactionBase) {
      const pendingBase = this.transactionBase;
      const pendingDirty = this.transactionDirty;
      this.transactionBase = null;
      this.transactionDirty = false;
      if (pendingDirty) {
        this.pushUndo(pendingBase);
      }
    }
    const snapshot = base ?? this.captureSnapshot();
    const next = [...this.undoStack, snapshot];
    this.undoStack = next.length > MAX_UNDO_HISTORY ? next.slice(next.length - MAX_UNDO_HISTORY) : next;
    this.redoStack = [];
  }

  /** Begin a coalesced continuous-edit transaction (drag or slider) (`GE8`). */
  beginTransaction() {
    if (!this.transactionBase) {
      this.transactionBase = this.captureSnapshot();
      this.transactionDirty = false;
    }
  }

  /** Commit a coalesced continuous-edit transaction as a single undo step (`GE8`). */
  commitTransaction() {
    if (this.transactionBase) {
      const base = this.transactionBase;
      const dirty = this.transactionDirty;
      this.transactionBase = null;
      this.transactionDirty = false;
      if (dirty) {
        this.pushUndo(base);
        this.scheduleSave();
      }
    }
  }

  undo() {
    if (this.undoStack.length === 0) return;
    this.transactionBase = null;
    this.transactionDirty = false;
    const current = this.captureSnapshot();
    const prev = this.undoStack[this.undoStack.length - 1];
    this.undoStack = this.undoStack.slice(0, -1);
    this.redoStack = [...this.redoStack, current];
    this.restoreSnapshot(prev);
  }

  redo() {
    if (this.redoStack.length === 0) return;
    this.transactionBase = null;
    this.transactionDirty = false;
    const current = this.captureSnapshot();
    const next = this.redoStack[this.redoStack.length - 1];
    this.redoStack = this.redoStack.slice(0, -1);
    this.undoStack = [...this.undoStack, current];
    this.restoreSnapshot(next);
  }

  private syncTransitionLength() {
    const needed = Math.max(0, this.clips.length - 1);
    if (this.transitions.length === needed) return;
    if (this.transitions.length > needed) {
      this.transitions = this.transitions.slice(0, needed);
    } else {
      const next = [...this.transitions];
      while (next.length < needed) {
        next.push({ kind: 'cut', duration: 0 });
      }
      this.transitions = next;
    }
  }

  private clampPlayhead() {
    const maxDur = this.layout.totalDuration;
    if (this.reelTime > maxDur) {
      this.reelTime = maxDur;
    } else if (this.reelTime < 0) {
      this.reelTime = 0;
    }
  }

  private buildProjectPayload(): EditorProject {
    return {
      id: this.projectId,
      name: this.projectName.trim() || 'Highlight Project',
      source_video_path: this.sourceVideoPath,
      schema_version: 2,
      clips: this.clips.map((item) => ({
        id: item.uid,
        clip_id: item.clip.clip_id,
        source_path: item.clip.source_path,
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
        crop: item.crop ? { ...item.crop } : null,
        color: { ...item.color },
      })),
      transitions: this.transitions.map((t) => ({ ...t })),
      audio_clips: this.audioClips.map((a) => ({
        id: a.uid,
        source_path: a.audio.source_path,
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
      overlays: this.overlays.map(({ image_asset: _asset, ...rest }) => ({ ...rest })),
      preset_id: this.presetId,
      framing_mode: this.framingMode,
      custom_export: this.customExportEnabled ? { ...this.customExport } : null,
    };
  }

  scheduleSave() {
    if (!this.saveReady) return;
    const hasContent = this.clips.length > 0 || this.audioClips.length > 0 || this.overlays.length > 0;
    if (!this.isPersisted && !this.savingProjectCounts.has(this.projectId) && !hasContent) {
      if (this.saveTimer) clearTimeout(this.saveTimer);
      this.saveTimer = null;
      this.pendingProject = null;
      this.latestProject = null;
      return;
    }
    this.pendingProject = this.buildProjectPayload();
    this.latestProject = this.pendingProject;
    if (this.saveTimer) clearTimeout(this.saveTimer);
    this.saveTimer = setTimeout(() => {
      this.flushSave().catch((err) => {
        console.error('Failed to auto-save editor project:', err);
      });
    }, 350);
  }

  flushSave(): Promise<void> {
    if (this.transactionBase) {
      if (this.transactionDirty) {
        this.commitTransaction();
      } else {
        this.transactionBase = null;
        this.transactionDirty = false;
      }
    }
    if (this.saveTimer) clearTimeout(this.saveTimer);
    this.saveTimer = null;
    const payload = this.pendingProject;
    if (payload) {
      this.pendingProject = null;
      this.savingProjectCounts.set(payload.id, (this.savingProjectCounts.get(payload.id) ?? 0) + 1);
      this.saveChain = this.saveChain
        .catch(() => {})
        .then(async () => {
          try {
            const summary = await api.saveEditorProject(payload);
            if (payload.id === this.projectId) {
              this.isPersisted = true;
            }
            this.upsertSummary(summary);
          } catch (err) {
            if (this.latestProject === payload) this.pendingProject = payload;
            throw err;
          } finally {
            const remaining = (this.savingProjectCounts.get(payload.id) ?? 1) - 1;
            if (remaining <= 0) this.savingProjectCounts.delete(payload.id);
            else this.savingProjectCounts.set(payload.id, remaining);
          }
        });
    }
    return this.saveChain;
  }

  private upsertSummary(summary: EditorProjectSummary) {
    const others = this.projects.filter((p) => p.id !== summary.id);
    this.projects = [summary, ...others];
  }

  async initialize(
    request: EditorLaunchRequest,
    isCancelled: () => boolean
  ) {
    this.saveReady = false;
    this.isPersisted = false;

    const loadedPresets = await api.getExportPresets();
    if (isCancelled()) return;
    this.presets = loadedPresets;

    let loadedProject: LoadedEditorProject | null = null;
    let normSource: string | null = null;
    if (request.kind === 'project') {
      loadedProject = await api.loadEditorProject(request.projectId, null);
      if (isCancelled()) return;
      if (!loadedProject) throw new Error('Selected project could not be found');
    } else if (request.kind === 'resume_latest') {
      loadedProject = await api.loadEditorProject(null, null);
      if (isCancelled()) return;
    } else if (request.kind === 'video_clips') {
      normSource = request.sourceVideoPath?.trim() ? request.sourceVideoPath : null;
      if (normSource !== null) {
        loadedProject = await api.loadEditorProject(null, normSource);
        if (isCancelled()) return;
      }
    }

    let seededWithContent = false;
    if (loadedProject) {
      this.applyLoadedProject(loadedProject);
      this.isPersisted = true;
    } else {
      this.sourceVideoPath = normSource;
      this.projectId = nextUid('proj');
      this.projectName = request.kind === 'new_blank' ? 'Untitled Project' : 'Highlight Project';
      this.presetId = 'youtube_1080p';
      this.framingMode = 'letterbox';
      this.customExportEnabled = false;
      this.customExport = {
        container: 'mp4',
        video_codec: 'h264',
        width: null,
        height: null,
        fps: null,
        crf: null,
        video_bitrate_kbps: null,
        loudnorm: false,
      };
      this.audioClips = [];
      this.overlays = [];

      const preparedItems: NleTimelineItem[] = [];
      if (request.kind === 'video_clips') {
        const stem = normSource?.split(/[\\/]/).pop()?.replace(/\.[^.]+$/, '') || 'Highlight';
        this.projectName = request.projectNameHint || (normSource !== null ? `${stem} Reel` : 'Highlight Reel');
        const chronological = [...request.clips].reverse();
        for (const clip of chronological) {
          try {
            const prepared = await api.prepareEditorClip(clip.id, null);
            if (isCancelled()) return;
            preparedItems.push(createDefaultTimelineItem(prepared));
          } catch (err) {
            if (isCancelled()) return;
            console.warn('Skipping unavailable clip during editor init:', clip.clip_path, err);
          }
        }
      }
      this.clips = preparedItems;
      this.transitions = Array.from({ length: Math.max(0, preparedItems.length - 1) }, () => ({
        kind: 'cut',
        duration: 0,
      }));
      this.selection = preparedItems.length > 0 ? { kind: 'clip', uid: preparedItems[0].uid } : null;
      seededWithContent = preparedItems.length > 0;
    }

    this.projects = await api.listEditorProjects(null);
    if (isCancelled()) return;

    this.undoStack = [];
    this.redoStack = [];
    this.resetTransientState();
    this.reelTime = 0;
    this.isPlaying = false;
    this.shuttleRate = 1;
    this.saveReady = true;
    if (seededWithContent) this.scheduleSave();
    this.fetchMissingMediaAnalysis();
  }

  private applyLoadedProject(loaded: LoadedEditorProject) {
    this.projectId = loaded.id;
    this.projectName = loaded.name;
    this.sourceVideoPath = loaded.source_video_path;
    this.presetId = loaded.preset_id;
    this.framingMode = loaded.framing_mode;
    if (loaded.custom_export) {
      this.customExportEnabled = true;
      this.customExport = { ...loaded.custom_export };
    } else {
      this.customExportEnabled = false;
      this.customExport = {
        container: 'mp4',
        video_codec: 'h264',
        width: null,
        height: null,
        fps: null,
        crf: null,
        video_bitrate_kbps: null,
        loudnorm: false,
      };
    }

    this.clips = loaded.clips.map((c) => ({
      uid: c.id || nextUid('clip'),
      clip: c.clip,
      trim_start: c.trim_start,
      trim_end: c.trim_end,
      speed: c.speed,
      volume: c.volume,
      muted: c.muted,
      audio_fade_in: c.audio_fade_in,
      audio_fade_out: c.audio_fade_out,
      rotation: c.rotation,
      flip_h: c.flip_h,
      flip_v: c.flip_v,
      crop: c.crop ? { ...c.crop } : null,
      color: { ...DEFAULT_COLOR_ADJUSTMENTS, ...c.color },
    }));

    this.transitions = loaded.transitions.map((t) => ({ ...t }));
    this.syncTransitionLength();

    this.audioClips = loaded.audio_clips.map((a) => ({
      uid: a.id || nextUid('aud'),
      audio: a.audio,
      track_index: a.track_index === 1 ? 1 : 0,
      timeline_offset: a.timeline_offset,
      trim_start: a.trim_start,
      trim_end: a.trim_end,
      volume: a.volume,
      muted: a.muted,
      fade_in: a.fade_in,
      fade_out: a.fade_out,
      duck_under_video: a.duck_under_video,
    }));

    this.overlays = loaded.overlays.map((entry) => ({
      ...entry.item,
      image_asset: entry.image_asset ?? null,
    }));

    this.selection = this.clips.length > 0 ? { kind: 'clip', uid: this.clips[0].uid } : null;
    this.reelTime = 0;
    this.undoStack = [];
    this.redoStack = [];
    this.resetTransientState();
    this.fetchMissingMediaAnalysis();
  }

  fetchMissingMediaAnalysis() {
    for (const item of this.clips) {
      if (item.clip.missing) continue;
      const id = item.clip.asset_id;
      if (!this.thumbnails[id] && !this.inFlightThumbs.has(id)) {
        this.inFlightThumbs.add(id);
        api
          .getClipThumbnails(id, 8)
          .then((strip) => {
            this.thumbnails = { ...this.thumbnails, [id]: strip };
          })
          .catch((err) => {
            console.warn('Thumbnail strip failed for', id, err);
          })
          .finally(() => {
            this.inFlightThumbs.delete(id);
          });
      }
      if (!this.waveforms[id] && !this.inFlightWaves.has(id)) {
        this.inFlightWaves.add(id);
        api
          .getAudioWaveform(id, 120)
          .then((wave) => {
            this.waveforms = { ...this.waveforms, [id]: wave };
          })
          .catch((err) => {
            console.warn('Waveform failed for', id, err);
          })
          .finally(() => {
            this.inFlightWaves.delete(id);
          });
      }
    }

    for (const a of this.audioClips) {
      if (a.audio.missing) continue;
      const id = a.audio.asset_id;
      if (!this.waveforms[id] && !this.inFlightWaves.has(id)) {
        this.inFlightWaves.add(id);
        api
          .getAudioWaveform(id, 160)
          .then((wave) => {
            this.waveforms = { ...this.waveforms, [id]: wave };
          })
          .catch((err) => {
            console.warn('Audio waveform failed for', id, err);
          })
          .finally(() => {
            this.inFlightWaves.delete(id);
          });
      }
    }
  }

  // --- Video Clip Mutations ---

  addClip(clip: PreparedEditorClip) {
    this.pushUndo();
    const item = createDefaultTimelineItem(clip);
    this.clips = [...this.clips, item];
    this.syncTransitionLength();
    this.selection = { kind: 'clip', uid: item.uid };
    this.scheduleSave();
    this.fetchMissingMediaAnalysis();
  }

  moveClip(fromIndex: number, toIndex: number) {
    if (toIndex < 0 || toIndex >= this.clips.length || fromIndex === toIndex) return;
    this.pushUndo();
    const next = [...this.clips];
    const [moved] = next.splice(fromIndex, 1);
    next.splice(toIndex, 0, moved);
    this.clips = next;
    this.syncTransitionLength();
    this.scheduleSave();
  }

  removeClip(uid: string) {
    const idx = this.clips.findIndex((c) => c.uid === uid);
    if (idx === -1) return;
    this.pushUndo();
    this.clips = this.clips.filter((c) => c.uid !== uid);
    const nextTrans = [...this.transitions];
    if (nextTrans.length > 0) {
      nextTrans.splice(Math.min(idx, nextTrans.length - 1), 1);
    }
    this.transitions = nextTrans;
    this.syncTransitionLength();
    if (this.selection?.kind === 'clip' && this.selection.uid === uid) {
      const fallback = this.clips[Math.min(idx, this.clips.length - 1)];
      this.selection = fallback ? { kind: 'clip', uid: fallback.uid } : null;
    }
    this.clampPlayhead();
    this.scheduleSave();
  }

  duplicateClip(uid: string) {
    const idx = this.clips.findIndex((c) => c.uid === uid);
    if (idx === -1) return;
    this.pushUndo();
    const copy: NleTimelineItem = {
      ...structuredClone($state.snapshot(this.clips[idx])),
      uid: nextUid('clip'),
    };
    const next = [...this.clips];
    next.splice(idx + 1, 0, copy);
    this.clips = next;
    const nextTrans = [...this.transitions];
    nextTrans.splice(idx, 0, { kind: 'cut', duration: 0 });
    this.transitions = nextTrans;
    this.syncTransitionLength();
    this.selection = { kind: 'clip', uid: copy.uid };
    this.scheduleSave();
  }

  splitAtPlayhead(): boolean {
    const target =
      this.selectedClip ??
      (() => {
        const seg = this.layout.segments.find(
          (s) => !s.missing && this.reelTime > s.startTime && this.reelTime < s.endTime
        );
        return seg ? this.clips[seg.index] ?? null : null;
      })();
    if (!target) return false;

    const splitSourceTime = computeSplitPoint(this.layout, target, this.reelTime);
    if (splitSourceTime === null) return false;

    const idx = this.clips.findIndex((c) => c.uid === target.uid);
    if (idx === -1) return false;

    this.pushUndo();
    const left: NleTimelineItem = {
      ...structuredClone($state.snapshot(target)),
      trim_end: splitSourceTime,
      audio_fade_out: 0,
    };
    const right: NleTimelineItem = {
      ...structuredClone($state.snapshot(target)),
      uid: nextUid('clip'),
      trim_start: splitSourceTime,
      audio_fade_in: 0,
    };

    const next = [...this.clips];
    next.splice(idx, 1, left, right);
    this.clips = next;

    const nextTrans = [...this.transitions];
    nextTrans.splice(idx, 0, { kind: 'cut', duration: 0 });
    this.transitions = nextTrans;
    this.syncTransitionLength();

    this.selection = { kind: 'clip', uid: right.uid };
    this.scheduleSave();
    return true;
  }

  updateClip(
    uid: string,
    patch: Partial<Omit<NleTimelineItem, 'uid' | 'clip'>>,
    coalesce = false
  ) {
    const existing = this.clips.find((c) => c.uid === uid);
    if (!existing) return;

    const next: NleTimelineItem = { ...existing, ...patch };
    if (patch.speed !== undefined) {
      next.speed = clampSpeed(next.speed);
    }
    if (
      patch.trim_start !== undefined ||
      patch.trim_end !== undefined ||
      patch.speed !== undefined
    ) {
      Object.assign(
        next,
        clampTrimEdit(
          next.trim_start,
          next.trim_end,
          existing.clip.duration,
          patch.trim_start !== undefined && patch.trim_end === undefined,
          next.speed
        )
      );
    }

    if (!clipItemChanged(existing, next)) return;

    if (coalesce) {
      this.beginTransaction();
      this.transactionDirty = true;
    } else {
      this.pushUndo();
    }
    this.clips = this.clips.map((c) => (c.uid === uid ? next : c));
    this.clampPlayhead();
    if (!coalesce) this.scheduleSave();
  }

  setTransition(boundaryIndex: number, transition: BoundaryTransition, coalesce = false) {
    if (boundaryIndex < 0 || boundaryIndex >= this.transitions.length) return;
    const existing = this.transitions[boundaryIndex];
    if (existing.kind === transition.kind && existing.duration === transition.duration) return;
    if (coalesce) {
      this.beginTransaction();
      this.transactionDirty = true;
    } else {
      this.pushUndo();
    }
    this.transitions = this.transitions.map((t, i) =>
      i === boundaryIndex ? { ...transition } : t
    );
    this.clampPlayhead();
    if (!coalesce) this.scheduleSave();
  }

  // --- Audio Track Mutations (A1/A2) ---

  addAudioClip(
    audio: PreparedAudioAsset,
    trackIndex: 0 | 1 = 0,
    options?: { timelineOffset?: number; volume?: number; duckUnderVideo?: boolean }
  ) {
    this.pushUndo();
    const item: AudioTrackItem = {
      uid: nextUid('aud'),
      audio,
      track_index: trackIndex,
      timeline_offset: options?.timelineOffset ?? Math.max(0, Math.min(this.reelTime, this.totalDuration)),
      trim_start: 0,
      trim_end: audio.duration,
      volume: options?.volume ?? 0.75,
      muted: false,
      fade_in: 0,
      fade_out: 0,
      duck_under_video: options?.duckUnderVideo ?? trackIndex === 0,
    };
    this.audioClips = [...this.audioClips, item];
    this.selection = { kind: 'audio', uid: item.uid };
    this.scheduleSave();
    this.fetchMissingMediaAnalysis();
  }

  updateAudioClip(
    uid: string,
    patch: Partial<Omit<AudioTrackItem, 'uid' | 'audio'>>,
    coalesce = false
  ) {
    const existing = this.audioClips.find((a) => a.uid === uid);
    if (!existing) return;

    const next: AudioTrackItem = { ...existing, ...patch };
    if (patch.timeline_offset !== undefined) {
      next.timeline_offset = Number.isFinite(next.timeline_offset)
        ? Math.max(0, next.timeline_offset)
        : existing.timeline_offset;
    }
    if (patch.trim_start !== undefined || patch.trim_end !== undefined) {
      Object.assign(
        next,
        clampTrimEdit(
          next.trim_start,
          next.trim_end,
          existing.audio.duration,
          patch.trim_start !== undefined && patch.trim_end === undefined
        )
      );
    }

    if (!audioItemChanged(existing, next)) return;

    if (coalesce) {
      this.beginTransaction();
      this.transactionDirty = true;
    } else {
      this.pushUndo();
    }
    this.audioClips = this.audioClips.map((a) => (a.uid === uid ? next : a));
    if (!coalesce) this.scheduleSave();
  }

  removeAudioClip(uid: string) {
    if (!this.audioClips.some((a) => a.uid === uid)) return;
    this.pushUndo();
    this.audioClips = this.audioClips.filter((a) => a.uid !== uid);
    if (this.selection?.kind === 'audio' && this.selection.uid === uid) {
      this.selection = null;
    }
    this.scheduleSave();
  }

  // --- Overlay Mutations (O1) ---

  addOverlay(kind: OverlayKind, imageAsset?: PreparedImageAsset) {
    this.pushUndo();
    const dims = this.getEstimatedExportDimensions();
    const stageAspect = dims.width > 0 && dims.height > 0 ? dims.width / dims.height : 16 / 9;
    const ov = createDefaultOverlay(
      kind,
      this.reelTime,
      Math.max(this.totalDuration, 5),
      imageAsset,
      stageAspect
    );
    this.overlays = [...this.overlays, ov];
    this.selection = { kind: 'overlay', id: ov.id };
    this.scheduleSave();
  }

  updateOverlay(
    id: string,
    patch: Partial<Omit<EditorOverlayItem, 'id'>>,
    coalesce = false
  ) {
    const existing = this.overlays.find((o) => o.id === id);
    if (!existing) return;

    const next: EditorOverlayItem = { ...existing, ...patch };
    if (patch.start_time !== undefined || patch.end_time !== undefined) {
      const editingStart = patch.start_time !== undefined && patch.end_time === undefined;
      const rawStart = Number.isFinite(next.start_time) ? next.start_time : existing.start_time;
      const rawEnd = Number.isFinite(next.end_time) ? next.end_time : existing.end_time;
      if (editingStart) {
        const safeEnd = Math.max(MIN_OVERLAY_DURATION, rawEnd);
        next.start_time = Math.max(0, Math.min(safeEnd - MIN_OVERLAY_DURATION, rawStart));
        next.end_time = safeEnd;
      } else {
        const safeStart = Math.max(0, rawStart);
        next.start_time = safeStart;
        next.end_time = Math.max(safeStart + MIN_OVERLAY_DURATION, rawEnd);
      }
    }

    if (!overlayItemChanged(existing, next)) return;

    if (coalesce) {
      this.beginTransaction();
      this.transactionDirty = true;
    } else {
      this.pushUndo();
    }
    this.overlays = this.overlays.map((o) => (o.id === id ? next : o));
    if (!coalesce) this.scheduleSave();
  }

  removeOverlay(id: string) {
    if (!this.overlays.some((o) => o.id === id)) return;
    this.pushUndo();
    this.overlays = this.overlays.filter((o) => o.id !== id);
    if (this.selection?.kind === 'overlay' && this.selection.id === id) {
      this.selection = null;
    }
    this.scheduleSave();
  }

  deleteSelection() {
    if (!this.selection) return;
    switch (this.selection.kind) {
      case 'clip':
        this.removeClip(this.selection.uid);
        break;
      case 'audio':
        this.removeAudioClip(this.selection.uid);
        break;
      case 'overlay':
        this.removeOverlay(this.selection.id);
        break;
      case 'transition':
        this.setTransition(this.selection.index, { kind: 'cut', duration: 0 });
        break;
    }
  }

  // --- Export Settings Mutations ---

  selectPreset(preset: ExportPresetInfo) {
    this.pushUndo();
    this.presetId = preset.id;
    this.framingMode = preset.default_framing;
    this.scheduleSave();
  }

  selectFraming(mode: FramingMode) {
    this.pushUndo();
    this.framingMode = mode;
    this.scheduleSave();
  }

  setCustomExportEnabled(enabled: boolean) {
    this.pushUndo();
    this.customExportEnabled = enabled;
    this.scheduleSave();
  }

  updateCustomExport(patch: Partial<CustomExportSettings>) {
    this.pushUndo();
    this.customExport = { ...this.customExport, ...patch };
    this.scheduleSave();
  }

  // --- Project Management ---

  async refreshProjects() {
    this.projects = await api.listEditorProjects(null);
  }

  async switchProject(projectId: string) {
    await this.flushSave();
    const loaded = await api.loadEditorProject(projectId, null);
    if (!loaded) throw new Error('Project not found');
    this.saveReady = false;
    this.applyLoadedProject(loaded);
    this.isPersisted = true;
    this.saveReady = true;
    await this.refreshProjects();
  }

  async createNewProject(name: string, persist = true) {
    await this.flushSave();
    this.saveReady = false;
    this.sourceVideoPath = null;
    this.projectId = nextUid('proj');
    this.projectName = name.trim() || 'Untitled Project';
    this.clips = [];
    this.transitions = [];
    this.audioClips = [];
    this.overlays = [];
    this.presetId = 'youtube_1080p';
    this.framingMode = 'letterbox';
    this.customExportEnabled = false;
    this.customExport = {
      container: 'mp4',
      video_codec: 'h264',
      width: null,
      height: null,
      fps: null,
      crf: null,
      video_bitrate_kbps: null,
      loudnorm: false,
    };
    this.selection = null;
    this.reelTime = 0;
    this.isPlaying = false;
    this.shuttleRate = 1;
    this.undoStack = [];
    this.redoStack = [];
    this.resetTransientState();
    this.isPersisted = false;
    this.saveReady = true;
    if (persist) {
      this.pendingProject = this.buildProjectPayload();
      this.latestProject = this.pendingProject;
      await this.flushSave();
    }
    await this.refreshProjects();
  }

  async duplicateCurrentProject(newName: string) {
    await this.flushSave();
    const payload = this.buildProjectPayload();
    payload.id = nextUid('proj');
    payload.name = newName.trim() || `${this.projectName} Copy`;
    const summary = await api.saveEditorProject(payload);
    this.projectId = summary.id;
    this.projectName = summary.name;
    this.isPersisted = true;
    await this.refreshProjects();
  }

  async renameCurrentProject(newName: string) {
    const trimmed = newName.trim();
    if (!trimmed) return;
    this.projectName = trimmed;
    this.pendingProject = this.buildProjectPayload();
    this.latestProject = this.pendingProject;
    await this.flushSave();
    await this.refreshProjects();
  }

  async deleteProject(projectId: string) {
    // Drain both the debounce payload and any in-flight write before deleting;
    // switchProject/createNewProject also flush and must never recreate this row.
    await this.flushSave();
    await api.deleteEditorProject(projectId);
    await this.refreshProjects();
    if (projectId === this.projectId) {
      if (this.projects.length > 0) {
        await this.switchProject(this.projects[0].id);
      } else {
        this.sourceVideoPath = null;
        await this.createNewProject('Highlight Project', false);
      }
    }
  }

  getEstimatedExportDimensions(): { width: number; height: number } {
    if (this.customExportEnabled && this.customExport.width && this.customExport.height) {
      return { width: this.customExport.width, height: this.customExport.height };
    }
    const preset = this.activePreset;
    if (preset?.width && preset?.height) {
      return { width: preset.width, height: preset.height };
    }
    const first = this.clips.find((c) => !c.clip.missing);
    if (first && first.clip.width > 0 && first.clip.height > 0) {
      const rot = ((first.rotation % 360) + 360) % 360;
      const quarterTurn = rot === 90 || rot === 270;
      let w = quarterTurn ? first.clip.height : first.clip.width;
      let h = quarterTurn ? first.clip.width : first.clip.height;
      const sar = first.clip.sample_aspect_ratio;
      if (sar && sar[0] > 0 && sar[1] > 0) {
        const ratio = quarterTurn ? sar[1] / sar[0] : sar[0] / sar[1];
        if (ratio > 1) w = Math.max(2, Math.round(w * ratio));
        else if (ratio < 1) h = Math.max(2, Math.round(h / ratio));
      }
      return {
        width: w % 2 === 0 ? w : w + 1,
        height: h % 2 === 0 ? h : h + 1,
      };
    }
    return { width: 1920, height: 1080 };
  }

  getEstimatedExportFps(): number {
    const presetCap = this.activePreset?.max_fps ??
      (['instagram_square', 'instagram_portrait', 'twitter_x'].includes(this.presetId) ? 30 : 60);
    return resolveTimelineFps(this.clips, presetCap, this.customExportEnabled ? this.customExport.fps : null);
  }

  getClipDuration(item: NleTimelineItem): number {
    return clipEffectiveDuration(item, this.getEstimatedExportFps());
  }
}
