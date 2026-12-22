import { encodeCanvas, loadImageElement } from '../media/canvas';
import { containedDimensions, encoderQuality, validateCompressionFileMetadata } from './model';
import type { CompressionOptions, CompressionResult, ImageDimensions } from './types';

export async function inspectImage(file: File): Promise<ImageDimensions> {
  const image = await loadImageElement(file);
  return { width: image.naturalWidth, height: image.naturalHeight };
}

export async function compressImage(
  file: File,
  options: CompressionOptions,
): Promise<CompressionResult> {
  const validationError = validateCompressionFileMetadata(file.type, file.size);
  if (validationError !== null) throw new Error(validationError);

  const image = await loadImageElement(file);
  const dimensions = containedDimensions(
    image.naturalWidth,
    image.naturalHeight,
    options.maxWidth,
    options.maxHeight,
  );
  const canvas = document.createElement('canvas');
  canvas.width = dimensions.width;
  canvas.height = dimensions.height;
  const context = canvas.getContext('2d');
  if (context === null) throw new Error('errors.canvasUnavailable');

  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = 'high';
  if (options.mimeType === 'image/jpeg') {
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, canvas.width, canvas.height);
  }
  context.drawImage(image, 0, 0, canvas.width, canvas.height);

  const blob = await encodeCanvas(
    canvas,
    options.mimeType,
    options.mimeType === 'image/png' ? undefined : encoderQuality(options.qualityPercent),
  );
  return { blob, mimeType: options.mimeType, ...dimensions };
}
