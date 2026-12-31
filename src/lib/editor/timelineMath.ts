import type {
  BoundaryTransition,
  NleTimelineItem,
  TransitionKind,
} from '$lib/types';

export const MIN_CLIP_DURATION = 0.1;
export const MIN_OVERLAY_DURATION = 0.1;
export const MIN_CLIP_SPEED = 0.25;
export const MAX_CLIP_SPEED = 4.0;

export interface ClipSegment {
  index: number;
  uid: string;
  startTime: number;
  endTime: number;
  duration: number;
  speed: number;
  trimStart: number;
  trimEnd: number;
  missing: boolean;
}

export interface EffectiveTransition {
  boundaryIndex: number;
  kind: TransitionKind;
  duration: number;
  startTime: number;
  endTime: number;
  outgoingIndex: number;
  incomingIndex: number;
}

export interface TimelineLayout {
  segments: ClipSegment[];
  transitions: EffectiveTransition[];
  totalDuration: number;
}

export interface ResolvedReelState {
  primarySegment: ClipSegment | null;
  primaryClipTime: number;
  activeTransition: {
    transition: EffectiveTransition;
    progress: number;
    outgoingSegment: ClipSegment;
    outgoingClipTime: number;
    incomingSegment: ClipSegment;
    incomingClipTime: number;
  } | null;
}

export function clampSpeed(speed: number): number {
  if (!Number.isFinite(speed)) return 1.0;
  return Math.min(MAX_CLIP_SPEED, Math.max(MIN_CLIP_SPEED, speed));
}

export function resolveTimelineFps(
  items: NleTimelineItem[],
  maxFps = 60,
  customFps: number | null = null
): number {
  if (customFps !== null && Number.isFinite(customFps) && customFps >= 1 && customFps <= 120) {
    return Math.round(customFps * 1000) / 1000;
  }
  const highest = items.reduce((fps, item) => {
    const rate = item.clip.fps;
    return Number.isFinite(rate) && rate >= 1 && rate <= 240 ? Math.max(fps, rate) : fps;
  }, 0);
  return Math.round(Math.min(highest || 30, maxFps) * 1000) / 1000;
}

export function clipEffectiveDuration(item: NleTimelineItem, targetFps?: number): number {
  if (item.clip.missing) return 0;
  const raw = Math.max(0, item.trim_end - item.trim_start);
  const duration = raw / clampSpeed(item.speed);
  return targetFps ? Math.max(1, Math.round(duration * targetFps)) / targetFps : duration;
}

/**
 * Compute per-boundary effective transitions mirrored from Rust's
 * `compute_effective_boundary_transitions` (`GE1`).
 */
export function computeTimelineLayout(
  items: NleTimelineItem[],
  transitions: BoundaryTransition[],
  targetFps = resolveTimelineFps(items)
): TimelineLayout {
  if (items.length === 0) {
    return { segments: [], transitions: [], totalDuration: 0 };
  }

  const durations = items.map((item) => clipEffectiveDuration(item, targetFps));

  const effectiveTrans: EffectiveTransition[] = [];
  const segments: ClipSegment[] = [];

  let cursor = 0;
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const dur = durations[i];
    let overlap = 0;

    if (i > 0) {
      const bIdx = i - 1;
      const req = transitions[bIdx] ?? { kind: 'cut' as TransitionKind, duration: 0 };
      const prevDur = durations[i - 1];
      let eff = 0;
      let kind: TransitionKind = 'cut';

      if (
        !items[i - 1].clip.missing &&
        !item.clip.missing &&
        req.kind !== 'cut' &&
        Number.isFinite(req.duration) &&
        req.duration >= 0.1
      ) {
        const maxAllowed = Math.min(prevDur * 0.4, dur * 0.4);
        const clamped = Math.min(req.duration, maxAllowed);
        if (clamped + 1e-9 >= 0.1) {
          // A transition must occupy whole output frames without exceeding the
          // requested duration or 40% clip-length clamp (matches `filter_graph.rs`).
          const roundedMs = Math.round(clamped * 1000) / 1000;
          const frames = Math.floor(roundedMs * targetFps);
          eff = frames >= 1 ? frames / targetFps : 0;
          kind = eff > 0 ? req.kind : 'cut';
        }
      }

      overlap = eff;
      const transStart = overlap > 0
        ? Math.max(0, Math.round((cursor - overlap) * targetFps) / targetFps)
        : cursor;
      effectiveTrans.push({
        boundaryIndex: bIdx,
        kind,
        duration: eff,
        startTime: transStart,
        endTime: transStart + eff,
        outgoingIndex: i - 1,
        incomingIndex: i,
      });
    }

    const segStart = i > 0 ? effectiveTrans[i - 1].startTime : 0;
    const segEnd = segStart + dur;
    segments.push({
      index: i,
      uid: item.uid,
      startTime: segStart,
      endTime: segEnd,
      duration: dur,
      speed: clampSpeed(item.speed),
      trimStart: item.trim_start,
      trimEnd: item.trim_end,
      missing: item.clip.missing,
    });
    cursor = segEnd;
  }

  return {
    segments,
    transitions: effectiveTrans,
    totalDuration: Math.max(0, cursor),
  };
}

export function segmentClipTimeAtReelTime(segment: ClipSegment, reelTime: number): number {
  const local = Math.max(0, Math.min(segment.duration, reelTime - segment.startTime));
  const src = segment.trimStart + local * segment.speed;
  return Math.max(segment.trimStart, Math.min(segment.trimEnd, src));
}

export function resolveReelTime(layout: TimelineLayout, reelTime: number): ResolvedReelState {
  if (layout.segments.length === 0) {
    return { primarySegment: null, primaryClipTime: 0, activeTransition: null };
  }

  const clamped = Math.max(0, Math.min(layout.totalDuration, Number.isFinite(reelTime) ? reelTime : 0));

  // Check if `clamped` falls inside an active overlapping transition window.
  for (const tr of layout.transitions) {
    if (tr.kind !== 'cut' && tr.duration > 0 && clamped >= tr.startTime && clamped < tr.endTime) {
      const outSeg = layout.segments[tr.outgoingIndex];
      const inSeg = layout.segments[tr.incomingIndex];
      if (outSeg && inSeg && !outSeg.missing && !inSeg.missing) {
        const progress = Math.max(0, Math.min(1, (clamped - tr.startTime) / tr.duration));
        return {
          primarySegment: outSeg,
          primaryClipTime: segmentClipTimeAtReelTime(outSeg, clamped),
          activeTransition: {
            transition: tr,
            progress,
            outgoingSegment: outSeg,
            outgoingClipTime: segmentClipTimeAtReelTime(outSeg, clamped),
            incomingSegment: inSeg,
            incomingClipTime: segmentClipTimeAtReelTime(inSeg, clamped),
          },
        };
      }
    }
  }

  // Otherwise locate the active non-overlapping segment (prefer latest segment at exact boundary).
  let chosen: ClipSegment | null = null;
  for (const seg of layout.segments) {
    if (seg.missing) continue;
    if (clamped >= seg.startTime - 1e-6 && clamped <= seg.endTime + 1e-6) {
      chosen = seg;
    }
  }

  if (!chosen) {
    chosen = layout.segments.find((s) => !s.missing) ?? layout.segments[0];
  }

  return {
    primarySegment: chosen,
    primaryClipTime: chosen ? segmentClipTimeAtReelTime(chosen, clamped) : 0,
    activeTransition: null,
  };
}

/**
 * Determine whether a clip can be cleanly split at `reelTime`, enforcing
 * `>= MIN_CLIP_DURATION` (0.1s) on both resulting halves (`GE8`).
 */
export function computeSplitPoint(
  layout: TimelineLayout,
  item: NleTimelineItem,
  reelTime: number
): number | null {
  if (item.clip.missing) return null;
  const seg = layout.segments.find((s) => s.uid === item.uid);
  if (!seg || seg.duration <= 0) return null;
  if (reelTime <= seg.startTime || reelTime >= seg.endTime) return null;

  const sourceTime = segmentClipTimeAtReelTime(seg, reelTime);
  const leftSourceDur = sourceTime - item.trim_start;
  const rightSourceDur = item.trim_end - sourceTime;
  const leftEffDur = leftSourceDur / seg.speed;
  const rightEffDur = rightSourceDur / seg.speed;

  if (
    leftSourceDur + 1e-9 < MIN_CLIP_DURATION ||
    rightSourceDur + 1e-9 < MIN_CLIP_DURATION ||
    leftEffDur + 1e-9 < MIN_CLIP_DURATION ||
    rightEffDur + 1e-9 < MIN_CLIP_DURATION
  ) {
    return null;
  }

  const minSourceDuration = MIN_CLIP_DURATION * Math.max(1, seg.speed);
  return Math.max(
    item.trim_start + minSourceDuration,
    Math.min(item.trim_end - minSourceDuration, Math.round(sourceTime * 1000) / 1000)
  );
}

/**
 * Round a trim end timestamp to 0.01s, or snap to exact `duration` when within 5ms
 * of the end so full-length clips keep exact `probe.duration` parity.
 */
export function snapEndToDuration(value: number, duration: number): number {
  if (!Number.isFinite(duration) || duration <= 0) return 0;
  if (!Number.isFinite(value)) return duration;
  if (value >= duration - 0.005) return duration;
  return Math.max(0, Math.min(duration, Math.round(value * 100) / 100));
}

/**
 * Clamp trim edits against the original, unrounded bounds, enforcing a speed-adjusted
 * minimum source duration (`MIN_CLIP_DURATION * max(1, speed)`) clamped to `duration`.
 */
export function clampTrimEdit(
  start: number,
  end: number,
  duration: number,
  editingStart: boolean,
  speed = 1
): { trim_start: number; trim_end: number } {
  if (!Number.isFinite(duration) || duration <= 0) {
    return { trim_start: 0, trim_end: 0 };
  }
  const minSource = MIN_CLIP_DURATION * Math.max(1, clampSpeed(speed));
  const minimum = Math.min(minSource, duration);
  const rawEnd = Number.isFinite(end) ? end : duration;
  const rawStart = Number.isFinite(start) ? start : 0;
  const safeEnd = Math.max(minimum, Math.min(duration, rawEnd));
  const safeStart = Math.max(0, Math.min(duration - minimum, rawStart));
  return editingStart
    ? { trim_start: Math.min(safeStart, safeEnd - minimum), trim_end: safeEnd }
    : { trim_start: safeStart, trim_end: Math.max(safeEnd, safeStart + minimum) };
}

/**
 * Snap a timeline timestamp to the nearest candidate within `thresholdSecs`.
 */
export function snapTime(
  targetTime: number,
  candidates: number[],
  thresholdSecs: number
): number {
  let best = targetTime;
  let bestDist = thresholdSecs;
  for (const c of candidates) {
    const dist = Math.abs(targetTime - c);
    if (dist <= bestDist) {
      bestDist = dist;
      best = c;
    }
  }
  return Math.max(0, best);
}

export function formatTimecode(secs: number): string {
  const safe = Number.isFinite(secs) && secs >= 0 ? secs : 0;
  const m = Math.floor(safe / 60);
  const s = safe % 60;
  return `${m}:${s.toFixed(1).padStart(4, '0')}`;
}
