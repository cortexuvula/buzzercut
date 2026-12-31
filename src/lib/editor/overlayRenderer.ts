import type { EditorOverlayItem, ExportOverlaySpec } from '$lib/types';

function wrapLines(
  ctx: CanvasRenderingContext2D,
  text: string,
  maxWidth: number
): string[] {
  const paragraphs = text.split('\n');
  const lines: string[] = [];

  for (const para of paragraphs) {
    const words = para.split(/\s+/).filter(Boolean);
    if (words.length === 0) {
      lines.push('');
      continue;
    }
    let current = words[0];
    for (let i = 1; i < words.length; i++) {
      const candidate = `${current} ${words[i]}`;
      if (ctx.measureText(candidate).width <= maxWidth) {
        current = candidate;
      } else {
        lines.push(current);
        current = words[i];
      }
    }
    lines.push(current);
  }
  return lines;
}

function drawRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number
) {
  const radius = Math.min(r, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.lineTo(x + w - radius, y);
  ctx.quadraticCurveTo(x + w, y, x + w, y + radius);
  ctx.lineTo(x + w, y + h - radius);
  ctx.quadraticCurveTo(x + w, y + h, x + w - radius, y + h);
  ctx.lineTo(x + radius, y + h);
  ctx.quadraticCurveTo(x, y + h, x, y + h - radius);
  ctx.lineTo(x, y + radius);
  ctx.quadraticCurveTo(x, y, x + radius, y);
  ctx.closePath();
}

let scratchCanvas: HTMLCanvasElement | null = null;

function getScratchContext(
  width: number,
  height: number
): { canvas: HTMLCanvasElement; ctx: CanvasRenderingContext2D } | null {
  if (typeof document === 'undefined') return null;
  if (!scratchCanvas) {
    scratchCanvas = document.createElement('canvas');
  }
  if (scratchCanvas.width !== width || scratchCanvas.height !== height) {
    scratchCanvas.width = width;
    scratchCanvas.height = height;
  }
  const ctx = scratchCanvas.getContext('2d');
  if (!ctx) return null;
  ctx.clearRect(0, 0, width, height);
  return { canvas: scratchCanvas, ctx };
}

/**
 * Render a single overlay onto a 2D canvas context. Used identically for both
 * live stage preview and export-resolution PNG rasterization (`3A`, `GE5`).
 */
export function renderOverlayToContext(
  ctx: CanvasRenderingContext2D,
  overlay: EditorOverlayItem,
  canvasWidth: number,
  canvasHeight: number,
  options?: {
    applyOpacity?: boolean;
    loadedImage?: HTMLImageElement | null;
  }
) {
  const applyOpacity = options?.applyOpacity ?? true;
  const clampedOpacity = Math.max(0, Math.min(1, overlay.opacity));

  // For multi-layer graphic overlays (`text`, `lower_third`, `scoreboard`) with
  // `opacity < 1`, render at full opacity onto an isolated scratch canvas first
  // and composite once with `globalAlpha`, matching FFmpeg's uniform
  // `colorchannelmixer=aa={opacity}` without intra-overlay double-blending.
  if (applyOpacity && clampedOpacity < 1 - 1e-4 && overlay.kind !== 'image') {
    const scratch = getScratchContext(canvasWidth, canvasHeight);
    if (scratch) {
      renderOverlayToContext(scratch.ctx, overlay, canvasWidth, canvasHeight, {
        ...options,
        applyOpacity: false,
      });
      ctx.save();
      ctx.globalAlpha = clampedOpacity;
      ctx.drawImage(scratch.canvas, 0, 0);
      ctx.restore();
      return;
    }
  }

  const x = overlay.x * canvasWidth;
  const y = overlay.y * canvasHeight;
  const w = Math.max(8, overlay.width * canvasWidth);
  const h = Math.max(8, overlay.height * canvasHeight);
  // Scale typography and chrome against the smaller of 1280px width / 720px height
  // so 16:9 stays identical while narrow 9:16, 1:1, and 4:5 canvases never oversize text.
  const scaleFactor = Math.min(canvasWidth / 1280, canvasHeight / 720);
  const fontFamily =
    overlay.font_family?.trim() ||
    'system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif';

  ctx.save();
  if (applyOpacity) {
    ctx.globalAlpha = clampedOpacity;
  }

  if (overlay.kind === 'image') {
    const img = options?.loadedImage;
    if (img && img.complete && img.naturalWidth > 0) {
      ctx.drawImage(img, x, y, w, h);
    } else if (overlay.image_asset?.missing) {
      ctx.fillStyle = 'rgba(185, 28, 28, 0.78)';
      drawRoundedRect(ctx, x, y, w, h, 6 * scaleFactor);
      ctx.fill();
      ctx.fillStyle = '#ffffff';
      ctx.font = `700 ${Math.max(10, Math.round(16 * scaleFactor))}px ${fontFamily}`;
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText('Missing Image', x + w / 2, y + h / 2, Math.max(16, w - 8));
    }
    ctx.restore();
    return;
  }

  if (overlay.kind === 'text') {
    const padX = Math.max(6, 16 * scaleFactor);
    const padY = Math.max(4, 10 * scaleFactor);
    const radius = 8 * scaleFactor;
    if (overlay.background_color && overlay.background_color !== 'transparent') {
      ctx.fillStyle = overlay.background_color;
      drawRoundedRect(ctx, x, y, w, h, radius);
      ctx.fill();
    }

    // Clip text inside the overlay box so multi-line or oversized text never spills out.
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.clip();

    const fontSize = Math.max(10, Math.round((overlay.font_size || 42) * scaleFactor));
    ctx.font = `800 ${fontSize}px ${fontFamily}`;
    ctx.fillStyle = overlay.color || '#ffffff';
    const ctm = typeof ctx.getTransform === 'function' ? ctx.getTransform() : null;
    const shadowScaleX = ctm ? Math.hypot(ctm.a, ctm.b) || 1 : 1;
    const shadowScaleY = ctm ? Math.hypot(ctm.c, ctm.d) || 1 : 1;
    const shadowScale = (shadowScaleX + shadowScaleY) / 2;
    ctx.shadowColor = 'rgba(0, 0, 0, 0.72)';
    ctx.shadowBlur = 8 * scaleFactor * shadowScale;
    ctx.shadowOffsetY = 2 * scaleFactor * shadowScaleY;

    const align =
      overlay.text_align === 'left' || overlay.text_align === 'right'
        ? overlay.text_align
        : 'center';
    ctx.textAlign = align;
    ctx.textBaseline = 'middle';

    const maxTextW = Math.max(16, w - padX * 2);
    const lines = wrapLines(ctx, overlay.text || 'Highlight Title', maxTextW);
    const lineHeight = fontSize * 1.2;
    const totalTextH = lines.length * lineHeight;
    const centeredStartY = y + h / 2 - totalTextH / 2 + lineHeight / 2;
    const paddedTopY = y + padY + lineHeight / 2;
    const startY = totalTextH > Math.max(0, h - padY * 2) ? paddedTopY : centeredStartY;
    const anchorX =
      align === 'left' ? x + padX : align === 'right' ? x + w - padX : x + w / 2;

    for (let i = 0; i < lines.length; i++) {
      ctx.fillText(lines[i], anchorX, startY + i * lineHeight, maxTextW);
    }
    ctx.restore();
    return;
  }

  if (overlay.kind === 'lower_third') {
    const accentW = Math.max(4, 8 * scaleFactor);
    const radius = 8 * scaleFactor;

    ctx.fillStyle = overlay.background_color || 'rgba(14, 12, 10, 0.86)';
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.fill();

    // Clip accent bar and typography cleanly to the rounded box.
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.clip();

    ctx.fillStyle = overlay.accent_color || '#ff6b1a';
    drawRoundedRect(ctx, x, y, accentW, h, radius / 2);
    ctx.fill();

    const titleSize = Math.max(10, Math.round((overlay.font_size || 30) * scaleFactor));
    const subSize = Math.max(8, Math.round(titleSize * 0.62));
    const textX = x + accentW + Math.max(6, 14 * scaleFactor);
    const maxW = Math.max(16, w - accentW - Math.max(12, 26 * scaleFactor));

    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.fillStyle = overlay.color || '#f5efe6';
    ctx.font = `800 ${titleSize}px ${fontFamily}`;
    const hasSub = Boolean(overlay.subtitle?.trim());
    const titleY = hasSub ? y + h * 0.37 : y + h * 0.5;
    ctx.fillText(overlay.text || 'PLAYER NAME', textX, titleY, maxW);

    if (hasSub) {
      ctx.fillStyle = '#d6ccc0';
      ctx.font = `600 ${subSize}px ${fontFamily}`;
      ctx.fillText(overlay.subtitle, textX, y + h * 0.72, maxW);
    }
    ctx.restore();
    return;
  }

  if (overlay.kind === 'scoreboard') {
    const radius = 8 * scaleFactor;
    const bg = overlay.background_color || 'rgba(14, 12, 10, 0.9)';
    const accent = overlay.accent_color || '#ff6b1a';
    const fg = overlay.color || '#f5efe6';

    ctx.fillStyle = bg;
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.fill();

    ctx.save();
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.clip();

    const baseSize = Math.max(9, Math.round((overlay.font_size || 24) * scaleFactor));
    const teamFont = `800 ${baseSize}px ${fontFamily}`;
    const scoreFont = `900 ${Math.round(baseSize * 1.15)}px ${fontFamily}`;
    const periodFont = `700 ${Math.max(8, Math.round(baseSize * 0.72))}px ${fontFamily}`;

    const midY = y + h / 2;
    const hasPeriod = Boolean(overlay.period_label?.trim());
    const periodW = hasPeriod ? w * 0.22 : 0;
    const matchW = w - periodW;
    const halfMatch = matchW / 2;
    const pad = Math.max(4, 10 * scaleFactor);
    const gap = Math.max(4, 6 * scaleFactor);
    const innerHalf = Math.max(16, halfMatch - pad * 2 - gap);
    const scoreMaxW = Math.max(10, innerHalf * 0.38);

    ctx.textBaseline = 'middle';

    // Home score width reservation -> team label never collides with score
    const homeScore = overlay.home_score || '0';
    ctx.font = scoreFont;
    const homeScoreW = Math.min(scoreMaxW, ctx.measureText(homeScore).width);
    const homeTeamMaxW = Math.max(10, innerHalf - homeScoreW);

    ctx.fillStyle = fg;
    ctx.font = teamFont;
    ctx.textAlign = 'left';
    ctx.fillText(overlay.home_team || 'HOME', x + pad, midY, homeTeamMaxW);

    ctx.fillStyle = accent;
    ctx.font = scoreFont;
    ctx.textAlign = 'right';
    ctx.fillText(homeScore, x + halfMatch - pad, midY, scoreMaxW);

    // Scale-aware divider
    const dividerW = Math.max(1, 2 * scaleFactor);
    ctx.fillStyle = 'rgba(255, 255, 255, 0.22)';
    ctx.fillRect(x + halfMatch - dividerW / 2, y + h * 0.2, dividerW, h * 0.6);

    // Away team & score
    const awayScore = overlay.away_score || '0';
    ctx.font = scoreFont;
    const awayScoreW = Math.min(scoreMaxW, ctx.measureText(awayScore).width);
    const awayTeamMaxW = Math.max(10, innerHalf - awayScoreW);

    ctx.fillStyle = fg;
    ctx.font = teamFont;
    ctx.textAlign = 'left';
    ctx.fillText(overlay.away_team || 'AWAY', x + halfMatch + pad, midY, awayTeamMaxW);

    ctx.fillStyle = accent;
    ctx.font = scoreFont;
    ctx.textAlign = 'right';
    ctx.fillText(awayScore, x + matchW - pad, midY, scoreMaxW);

    // Period / clock badge
    if (hasPeriod) {
      const badgeInset = Math.max(2, 3 * scaleFactor);
      const badgeW = Math.max(8, periodW - badgeInset);
      ctx.fillStyle = accent;
      drawRoundedRect(
        ctx,
        x + matchW,
        y + badgeInset,
        badgeW,
        Math.max(4, h - badgeInset * 2),
        5 * scaleFactor
      );
      ctx.fill();
      ctx.fillStyle = '#120b06';
      ctx.font = periodFont;
      ctx.textAlign = 'center';
      ctx.fillText(
        overlay.period_label,
        x + matchW + badgeW / 2,
        midY,
        Math.max(8, badgeW - Math.max(4, 6 * scaleFactor))
      );
    }

    ctx.restore();

    ctx.strokeStyle = accent;
    ctx.lineWidth = Math.max(1.5, 2 * scaleFactor);
    drawRoundedRect(ctx, x, y, w, h, radius);
    ctx.stroke();

    ctx.restore();
  }
}

/**
 * Convert editor overlays into backend `ExportOverlaySpec[]`.
 * - Text / Lower-Third / Scoreboard overlays are rasterized on an offscreen HTML5 canvas
 *   at exact `(targetWidth, targetHeight)` export resolution into PNG base64 (`3A`, `GE5`).
 * - Image / Logo overlays reference their backend-authoritative `asset_id` directly.
 */
export async function buildExportOverlaySpecs(
  overlays: EditorOverlayItem[],
  targetWidth: number,
  targetHeight: number
): Promise<ExportOverlaySpec[]> {
  const specs: ExportOverlaySpec[] = [];
  const safeW = Math.max(16, Math.round(targetWidth));
  const safeH = Math.max(16, Math.round(targetHeight));

  for (const overlay of overlays) {
    if (overlay.end_time <= overlay.start_time + 1e-4) continue;

    if (overlay.kind === 'image') {
      if (!overlay.image_asset || overlay.image_asset.missing) {
        throw new Error(`Overlay image "${overlay.image_path ?? overlay.id}" is missing from disk.`);
      }
      specs.push({
        kind: 'image_asset',
        asset_id: overlay.image_asset.asset_id,
        start_time: overlay.start_time,
        end_time: overlay.end_time,
        x: overlay.x,
        y: overlay.y,
        width: overlay.width,
        height: overlay.height,
        opacity: overlay.opacity,
      });
      continue;
    }

    const canvas = document.createElement('canvas');
    canvas.width = safeW;
    canvas.height = safeH;
    const ctx = canvas.getContext('2d');
    if (!ctx) {
      throw new Error('Could not acquire 2D canvas context for overlay rasterization.');
    }

    // Draw at full opacity into transparent PNG; FFmpeg applies `overlay.opacity` via `colorchannelmixer`.
    renderOverlayToContext(ctx, overlay, safeW, safeH, { applyOpacity: false });
    const dataUrl = canvas.toDataURL('image/png');
    specs.push({
      kind: 'rasterized_png',
      start_time: overlay.start_time,
      end_time: overlay.end_time,
      opacity: overlay.opacity,
      png_base64: dataUrl,
    });
  }

  return specs;
}
