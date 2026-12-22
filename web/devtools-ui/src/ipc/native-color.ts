import { createNativeChannel } from './native-channel';
import type { ColorPickResultDetail } from './types';
import type { PickedColor } from '../tools/color/model';

const colorChannel = createNativeChannel<ColorPickResultDetail, PickedColor | null>({
  eventName: 'devtools:color-pick-result',
  idPrefix: 'color',
  timeoutMs: 120_000,
  timeoutErrorKey: 'ipc.errors.colorPickTimeout',
  unavailableErrorKey: 'ipc.errors.colorPickUnavailable',
  isDetail: isColorResult,
  handleDetail(detail, resolve, reject) {
    if (detail.error !== null) reject(new Error(detail.error));
    else resolve(detail.cancelled ? null : detail.color);
  },
});

export function pickScreenColor(): Promise<PickedColor | null> {
  return colorChannel.send((requestId) => ({ type: 'colorPick', requestId }));
}

function isPickedColor(value: unknown): value is PickedColor {
  if (typeof value !== 'object' || value === null) return false;
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate['red'] === 'number' &&
    typeof candidate['green'] === 'number' &&
    typeof candidate['blue'] === 'number'
  );
}

function isColorResult(detail: unknown): detail is ColorPickResultDetail {
  if (typeof detail !== 'object' || detail === null) return false;
  const candidate = detail as Record<string, unknown>;
  return (
    typeof candidate['requestId'] === 'string' &&
    (candidate['color'] === null || isPickedColor(candidate['color'])) &&
    typeof candidate['cancelled'] === 'boolean' &&
    (candidate['error'] === null || typeof candidate['error'] === 'string')
  );
}
