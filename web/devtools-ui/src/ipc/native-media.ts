import { createNativeChannel } from './native-channel';
import type { MediaProcessResultDetail } from './types';
import { parseBarcodeResult, parseOcrResult } from '../tools/media/result';
import type {
  BarcodeRecognitionResult,
  MediaProcessingRequest,
  OcrResult,
} from '../tools/media/types';

const mediaChannel = createNativeChannel<MediaProcessResultDetail, unknown>({
  eventName: 'devtools:media-process-result',
  idPrefix: 'media',
  timeoutMs: 45_000,
  timeoutErrorKey: 'ipc.errors.mediaTimeout',
  unavailableErrorKey: 'ipc.errors.mediaUnavailable',
  isDetail: isMediaResult,
  handleDetail(detail, resolve, reject) {
    if (detail.error !== null) reject(new Error(detail.error));
    else if (detail.result !== null) resolve(detail.result);
    else reject(new Error('ipc.errors.mediaEmptyResult'));
  },
});

export async function executeOcr(
  request: MediaProcessingRequest & { readonly operation: 'ocr' },
): Promise<OcrResult> {
  return parseOcrResult(await executeMediaProcessing(request));
}

export async function executeBarcode(
  request: MediaProcessingRequest & { readonly operation: 'barcode' },
): Promise<BarcodeRecognitionResult> {
  return parseBarcodeResult(await executeMediaProcessing(request));
}

function executeMediaProcessing(request: MediaProcessingRequest): Promise<unknown> {
  return mediaChannel.send((requestId) => ({
    type: 'mediaProcess',
    requestId,
    operation: request.operation,
    imageBase64: request.imageBase64,
    mimeType: request.mimeType,
    options: request.options,
  }));
}

function isMediaResult(detail: unknown): detail is MediaProcessResultDetail {
  if (typeof detail !== 'object' || detail === null) return false;
  const candidate = detail as Record<string, unknown>;
  return (
    typeof candidate['requestId'] === 'string' &&
    (candidate['result'] === null || typeof candidate['result'] === 'object') &&
    (candidate['error'] === null || typeof candidate['error'] === 'string')
  );
}
