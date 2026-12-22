import type { OutputImageType } from '../image-compression/types';
import { encodeCanvas, loadImageElement, probeCanvasFormats } from '../media/canvas';
import {
  canvasFontSpec,
  createTileOrigins,
  degreesToRadians,
  expandTimeTemplate,
  previewScale,
  splitWatermarkLines,
} from './model';
import type { TextStyle, WatermarkSettings } from './model';

export { loadImageElement };

export type WatermarkRenderResult = {
  readonly blob: Blob;
  readonly height: number;
  readonly mimeType: OutputImageType;
  readonly width: number;
};

export type WatermarkRenderInput = {
  readonly source: HTMLImageElement;
  /** 预览模式下预缩放缓存的底图画布，避免每秒时钟刷新重复高画质重采样完整原图。 */
  readonly previewBase?: HTMLCanvasElement | null;
  /** 复用的目标画布，避免每次重绘重建 DOM 与 GPU 纹理。 */
  readonly targetCanvas?: HTMLCanvasElement | null;
  readonly watermarkImage: HTMLImageElement | null;
  readonly settings: WatermarkSettings;
  readonly now: Date;
  /** true 时按预览分辨率上限缩放；false 时使用原图分辨率。 */
  readonly preview: boolean;
};

const TEXT_LINE_HEIGHT_RATIO = 1.2;
const TEXT_OUTLINE_WIDTH_RATIO = 0.08;
const TEXT_SHADOW_BLUR_RATIO = 0.25;
const MAX_TEXT_BLOCK_DIMENSION = 4096;
/** 预览时间戳每秒刷新即可，模板展开精度为秒。 */
export const PREVIEW_CLOCK_TICK_MS = 1000;

/** 预生成预览分辨率下的底图画布，避免拖拽参数或每秒刷新时间模板时反复缩放 24MP+ 原图。 */
export function buildPreviewBaseCanvas(source: HTMLImageElement): HTMLCanvasElement {
  const scale = previewScale(source.naturalWidth, source.naturalHeight);
  const width = Math.max(1, Math.round(source.naturalWidth * scale));
  const height = Math.max(1, Math.round(source.naturalHeight * scale));
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext('2d');
  if (context === null) throw new Error('errors.canvasUnavailable');
  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = 'high';
  context.drawImage(source, 0, 0, width, height);
  return canvas;
}

/** 同步绘制水印并返回画布；预览直接复用画布，导出或复制原图时再编码成 blob。 */
export function composeWatermark(input: WatermarkRenderInput): HTMLCanvasElement {
  const { source, previewBase, targetCanvas, watermarkImage, settings, now, preview } = input;
  const scale = preview ? previewScale(source.naturalWidth, source.naturalHeight) : 1;
  const width = Math.max(1, Math.round(source.naturalWidth * scale));
  const height = Math.max(1, Math.round(source.naturalHeight * scale));

  const canvas = targetCanvas ?? document.createElement('canvas');
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  const context = canvas.getContext('2d');
  if (context === null) throw new Error('errors.canvasUnavailable');

  context.clearRect(0, 0, width, height);
  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = 'high';
  if (settings.outputType === 'image/jpeg') {
    // JPEG 无透明通道，透明原图直接编码会得到黑底，先垫白。
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, width, height);
  }
  if (preview && previewBase !== undefined && previewBase !== null) {
    context.drawImage(previewBase, 0, 0, width, height);
  } else {
    context.drawImage(source, 0, 0, width, height);
  }

  if (settings.mode === 'text') {
    drawTextWatermarks(context, width, height, settings, now, scale);
  } else if (watermarkImage !== null) {
    drawImageWatermarks(context, width, height, watermarkImage, settings, scale);
  }
  return canvas;
}

export async function renderWatermark(input: WatermarkRenderInput): Promise<WatermarkRenderResult> {
  const { settings } = input;
  const canvas = composeWatermark(input);
  const blob = await encodeCanvas(
    canvas,
    settings.outputType,
    settings.outputType === 'image/png' ? undefined : settings.quality,
  );
  return { blob, mimeType: settings.outputType, width: canvas.width, height: canvas.height };
}

function drawTextWatermarks(
  context: CanvasRenderingContext2D,
  width: number,
  height: number,
  settings: WatermarkSettings,
  now: Date,
  scale: number,
): void {
  const expanded = expandTimeTemplate(settings.text, now);
  const lines = splitWatermarkLines(expanded);
  if (lines.length === 0) return;

  const block = buildTextBlock(lines, settings.textStyle, scale * settings.scale);
  const origins = createTileOrigins(
    width,
    height,
    block.width,
    block.height,
    settings.gapX * scale,
    settings.gapY * scale,
    settings.offsetX * scale,
    settings.offsetY * scale,
    scale,
  );

  context.save();
  context.translate(width / 2, height / 2);
  context.rotate(degreesToRadians(settings.angle));
  context.globalAlpha = settings.opacity;
  for (const { x, y } of origins) {
    context.drawImage(
      block.canvas,
      x - block.width / 2,
      y - block.height / 2,
      block.width,
      block.height,
    );
  }
  context.restore();
}

/** 水印块离屏画布：平铺时按 (x - width/2, y - height/2) 以中心定位。 */
type TextBlock = {
  readonly canvas: HTMLCanvasElement;
  readonly width: number;
  readonly height: number;
};

function buildTextBlock(lines: readonly string[], style: TextStyle, scale: number): TextBlock {
  const fontSize = Math.max(1, style.fontSize * scale);
  const lineHeight = fontSize * TEXT_LINE_HEIGHT_RATIO;
  const measure = document.createElement('canvas').getContext('2d');
  const font = canvasFontSpec(style, fontSize);
  if (measure !== null) {
    measure.font = font;
  }
  const lineWidths = lines.map((line) =>
    measure === null ? fontSize * 0.6 * line.length : measure.measureText(line).width,
  );
  const textWidth = Math.max(1, ...lineWidths);
  const strokeWidth = Math.max(1, fontSize * TEXT_OUTLINE_WIDTH_RATIO);
  const shadowPad = style.shadow ? fontSize * TEXT_SHADOW_BLUR_RATIO * 1.5 : 0;
  const strokePad = style.outline ? strokeWidth : 0;
  const italicPad = style.italic ? fontSize * 0.2 : 0;
  const padX = Math.ceil(shadowPad + strokePad + italicPad + 2);
  const padY = Math.ceil(shadowPad + strokePad + 2);

  const logicalWidth = Math.ceil(textWidth + padX * 2);
  const logicalHeight = Math.ceil(lineHeight * lines.length + padY * 2);
  // 限制离屏文字画布单边上限，防止极大字号 + 长文本超出浏览器 Canvas 纹理上限绘空或 OOM。
  const longest = Math.max(logicalWidth, logicalHeight);
  const renderRatio = longest > MAX_TEXT_BLOCK_DIMENSION ? MAX_TEXT_BLOCK_DIMENSION / longest : 1;

  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, Math.round(logicalWidth * renderRatio));
  canvas.height = Math.max(1, Math.round(logicalHeight * renderRatio));
  const context = canvas.getContext('2d');
  if (context === null) throw new Error('errors.canvasUnavailable');

  if (renderRatio < 1) {
    context.scale(renderRatio, renderRatio);
  }
  context.font = font;
  context.textBaseline = 'middle';
  context.textAlign = style.center ? 'center' : 'left';
  if (style.shadow) {
    context.shadowColor = style.shadowColor;
    context.shadowBlur = fontSize * TEXT_SHADOW_BLUR_RATIO;
  }
  lines.forEach((line, index) => {
    const y = padY + lineHeight * index + lineHeight / 2;
    const x = style.center ? logicalWidth / 2 : padX;
    if (style.outline) {
      context.lineWidth = strokeWidth;
      context.strokeStyle = style.textColor;
      context.strokeText(line, x, y);
    } else {
      context.fillStyle = style.textColor;
      context.fillText(line, x, y);
    }
  });
  return { canvas, width: logicalWidth, height: logicalHeight };
}

function drawImageWatermarks(
  context: CanvasRenderingContext2D,
  width: number,
  height: number,
  watermarkImage: HTMLImageElement,
  settings: WatermarkSettings,
  scale: number,
): void {
  if (watermarkImage.naturalWidth <= 0 || watermarkImage.naturalHeight <= 0) return;
  const markWidth = Math.max(1, watermarkImage.naturalWidth * settings.scale * scale);
  const markHeight = Math.max(
    1,
    (markWidth * watermarkImage.naturalHeight) / watermarkImage.naturalWidth,
  );
  const origins = createTileOrigins(
    width,
    height,
    markWidth,
    markHeight,
    settings.gapX * scale,
    settings.gapY * scale,
    settings.offsetX * scale,
    settings.offsetY * scale,
    scale,
  );

  if (settings.keepImageVisible) {
    drawMaskedWatermarks(
      context,
      width,
      height,
      watermarkImage,
      origins,
      settings.angle,
      settings.opacity,
      markWidth,
      markHeight,
    );
    return;
  }

  context.save();
  context.translate(width / 2, height / 2);
  context.rotate(degreesToRadians(settings.angle));
  context.globalAlpha = settings.opacity;
  for (const { x, y } of origins) {
    context.drawImage(watermarkImage, x - markWidth / 2, y - markHeight / 2, markWidth, markHeight);
  }
  context.restore();
}

/** 「水印图片不遮原图」：按当前不透明度盖遮罩，再在旋转平铺位置挖洞透出原图。 */
function drawMaskedWatermarks(
  context: CanvasRenderingContext2D,
  width: number,
  height: number,
  watermarkImage: HTMLImageElement,
  origins: readonly { readonly x: number; readonly y: number }[],
  angle: number,
  opacity: number,
  markWidth: number,
  markHeight: number,
): void {
  const mask = document.createElement('canvas');
  mask.width = width;
  mask.height = height;
  const maskContext = mask.getContext('2d');
  if (maskContext === null) throw new Error('errors.canvasUnavailable');

  const maskAlpha = Math.min(1, Math.max(0, opacity));
  maskContext.fillStyle = `rgba(0, 0, 0, ${String(maskAlpha)})`;
  maskContext.fillRect(0, 0, width, height);
  maskContext.translate(width / 2, height / 2);
  maskContext.rotate(degreesToRadians(angle));
  maskContext.globalCompositeOperation = 'destination-out';
  for (const { x, y } of origins) {
    maskContext.drawImage(
      watermarkImage,
      x - markWidth / 2,
      y - markHeight / 2,
      markWidth,
      markHeight,
    );
  }
  context.drawImage(mask, 0, 0);
}

/** 探测当前 WebView 实际支持的编码格式；WebKitGTK 可能缺少 WebP 编码。 */
export function probeOutputSupport(types: readonly OutputImageType[]): Promise<OutputImageType[]> {
  return probeCanvasFormats(types);
}
