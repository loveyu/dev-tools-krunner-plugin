import type { NativeConversionRequest, NativeExecutor } from '../tools/converter/types';
import { createNativeChannel } from './native-channel';
import type { NativeConvertResultDetail } from './types';

const converterChannel = createNativeChannel<NativeConvertResultDetail, string>({
  eventName: 'devtools:native-convert-result',
  idPrefix: 'native',
  timeoutMs: 10_000,
  timeoutErrorKey: 'ipc.errors.nativeConvertTimeout',
  unavailableErrorKey: 'ipc.errors.nativeConvertUnavailable',
  isDetail: isNativeResult,
  handleDetail(detail, resolve, reject) {
    if (detail.error !== null) reject(new Error(detail.error));
    else if (detail.result !== null) resolve(detail.result);
    else reject(new Error('ipc.errors.nativeConvertEmptyResult'));
  },
});

export const executeNativeConversion: NativeExecutor = (
  request: NativeConversionRequest,
): Promise<string> =>
  converterChannel.send((requestId) => ({
    type: 'nativeConvert',
    requestId,
    format: request.format,
    direction: request.direction,
    payload: request.payload,
  }));

function isNativeResult(detail: unknown): detail is NativeConvertResultDetail {
  if (typeof detail !== 'object' || detail === null) return false;
  const candidate = detail as Record<string, unknown>;
  return (
    typeof candidate['requestId'] === 'string' &&
    (candidate['result'] === null || typeof candidate['result'] === 'string') &&
    (candidate['error'] === null || typeof candidate['error'] === 'string')
  );
}
