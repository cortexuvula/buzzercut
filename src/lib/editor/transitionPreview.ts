import type { TransitionKind } from '$lib/types';

export interface TransitionPreviewStyles {
  outStyle: string;
  inStyle: string;
  backgroundOffset: number;
}

function smoothstep(start: number, end: number, value: number): number {
  const t = Math.max(0, Math.min(1, (value - start) / (end - start)));
  return t * t * (3 - 2 * t);
}

/** Mirror FFmpeg's xfade curves; its progress parameter runs from 1 to 0. */
export function transitionPreviewStyles(
  kind: TransitionKind | null,
  progress: number,
  width: number,
  height: number
): TransitionPreviewStyles {
  const p = Math.max(0, Math.min(1, progress));
  const q = 1 - p;
  const styles = (outStyle: string, inStyle: string, backgroundOffset = 0) =>
    ({ outStyle, inStyle, backgroundOffset });
  switch (kind) {
    case 'fade':
      return styles('opacity: 1;', `opacity: ${p.toFixed(6)};`);
    case 'fade_black':
    case 'fade_white': {
      const outgoing = q * smoothstep(0.8, 1, q);
      const incoming = p * (1 - smoothstep(0.2, 1, q));
      const background = Math.max(0, 1 - outgoing - incoming);
      // xfade's YUV black/white are Y=0/255. The video bus uses TV range
      // (16..235), so account for the background's excursion after compositing.
      const backgroundOffset = background * (kind === 'fade_black' ? -16 / 219 : 20 / 219);
      return styles(
        `opacity: ${(incoming < 1 ? outgoing / (1 - incoming) : 0).toFixed(6)};`,
        `opacity: ${incoming.toFixed(6)};`,
        backgroundOffset
      );
    }
    case 'wipe_left':
      return styles('opacity: 1;', `opacity: 1; clip-path: inset(0 0 0 ${((1 - p) * 100).toFixed(4)}%);`);
    case 'wipe_right':
      return styles('opacity: 1;', `opacity: 1; clip-path: inset(0 ${((1 - p) * 100).toFixed(4)}% 0 0);`);
    case 'slide_left':
      return styles(`opacity: 1; transform: translateX(${(-p * 100).toFixed(4)}%);`,
        `opacity: 1; transform: translateX(${((1 - p) * 100).toFixed(4)}%);`);
    case 'slide_right':
      return styles(`opacity: 1; transform: translateX(${(p * 100).toFixed(4)}%);`,
        `opacity: 1; transform: translateX(${(-(1 - p) * 100).toFixed(4)}%);`);
    case 'zoom_in': {
      const zoom = smoothstep(0.5, 1, q);
      // At/after the midpoint FFmpeg samples the outgoing frame's center pixel.
      const scale = 1 / Math.max(zoom, 1 / Math.max(2, width, height));
      return styles(`opacity: 1; transform: scale(${scale.toFixed(6)});`,
        `opacity: ${(1 - smoothstep(0, 0.5, q)).toFixed(6)};`);
    }
    default:
      return styles('opacity: 1;', 'opacity: 0; pointer-events: none;');
  }
}
