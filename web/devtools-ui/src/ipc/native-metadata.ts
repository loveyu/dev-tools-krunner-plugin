import { createNativeChannel } from './native-channel';
import type { MetadataProcessResultDetail } from './types';
import type { MetadataDocument } from '../tools/metadata/types';
import type { PreparedImage } from '../tools/media/types';

/** 用户主动取消（关闭文件选择框）；调用方应静默处理而不是报错。 */
export class MetadataCancelledError extends Error {
  constructor() {
    super('ipc.errors.metadataCancelled');
  }
}

const metadataChannel = createNativeChannel<MetadataProcessResultDetail, MetadataDocument>({
  eventName: 'devtools:metadata-process-result',
  idPrefix: 'metadata',
  timeoutMs: 45_000,
  timeoutErrorKey: 'ipc.errors.metadataTimeout',
  unavailableErrorKey: 'ipc.errors.metadataUnavailable',
  isDetail: isMetadataResult,
  handleDetail(detail, resolve, reject) {
    if (detail.cancelled) reject(new MetadataCancelledError());
    else if (detail.error !== null) reject(new Error(detail.error));
    else if (detail.result !== null) resolve(detail.result);
    else reject(new Error('ipc.errors.metadataEmptyResult'));
  },
});

export function pickAndReadMetadata(): Promise<MetadataDocument> {
  // 文件选择弹窗停留在用户操作阶段，不施加 45 秒短超时；解析阶段的 30 秒超时由 Rust 后端保障。
  return metadataChannel.send((requestId) => ({ type: 'metadataPick', requestId }), null);
}

export function readImageMetadata(image: PreparedImage): Promise<MetadataDocument> {
  return metadataChannel.send((requestId) => ({
    type: 'metadataImage',
    requestId,
    imageBase64: image.imageBase64,
    mimeType: image.mimeType,
  }));
}

function isMetadataDocument(value: unknown): value is MetadataDocument {
  if (typeof value !== 'object' || value === null) return false;
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate['fileName'] === 'string' &&
    (candidate['backend'] === 'builtin' || candidate['backend'] === 'external') &&
    Array.isArray(candidate['fields'])
  );
}

function isMetadataResult(detail: unknown): detail is MetadataProcessResultDetail {
  if (typeof detail !== 'object' || detail === null) return false;
  const candidate = detail as Record<string, unknown>;
  return (
    typeof candidate['requestId'] === 'string' &&
    (candidate['result'] === null || isMetadataDocument(candidate['result'])) &&
    (candidate['error'] === null || typeof candidate['error'] === 'string') &&
    typeof candidate['cancelled'] === 'boolean'
  );
}
