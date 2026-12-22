import { postRequest } from './bridge';
import type { WebRequest } from './types';

type PendingEntry<T> = {
  readonly resolve: (value: T) => void;
  readonly reject: (reason: Error) => void;
  readonly timeout: number | null;
};

type NativeChannelOptions<TDetail, TResult> = {
  readonly eventName: string;
  readonly idPrefix: string;
  readonly timeoutMs: number | null;
  readonly timeoutErrorKey: string;
  readonly unavailableErrorKey: string;
  readonly isDetail: (detail: unknown) => detail is TDetail & { readonly requestId: string };
  readonly handleDetail: (
    detail: TDetail,
    resolve: (value: TResult) => void,
    reject: (reason: Error) => void,
  ) => void;
};

export type NativeChannel<TResult> = {
  readonly send: (
    createRequest: (requestId: string) => WebRequest,
    timeoutMsOverride?: number | null,
  ) => Promise<TResult>;
};

/**
 * 创建统一的请求-响应型原生 IPC 通道，懒注册 window 事件监听以便 Node 环境下可安全导入与测试。
 */
export function createNativeChannel<TDetail, TResult>(
  options: NativeChannelOptions<TDetail, TResult>,
): NativeChannel<TResult> {
  const pending = new Map<string, PendingEntry<TResult>>();
  let nextRequestId = 0;
  let listenerRegistered = false;

  function ensureListener(): void {
    if (listenerRegistered || typeof window === 'undefined') return;
    window.addEventListener(options.eventName, handleEvent);
    listenerRegistered = true;
  }

  function handleEvent(event: Event): void {
    if (!(event instanceof CustomEvent)) return;
    const detail: unknown = event.detail;
    if (
      detail === null ||
      typeof detail !== 'object' ||
      !('requestId' in detail) ||
      typeof (detail as { readonly requestId: unknown }).requestId !== 'string'
    ) {
      return;
    }
    const requestId = (detail as { readonly requestId: string }).requestId;
    const entry = pending.get(requestId);
    if (entry === undefined) return;
    if (entry.timeout !== null) window.clearTimeout(entry.timeout);
    pending.delete(requestId);
    if (!options.isDetail(detail)) {
      entry.reject(new Error(options.unavailableErrorKey));
      return;
    }
    options.handleDetail(detail, entry.resolve, entry.reject);
  }

  function send(
    createRequest: (requestId: string) => WebRequest,
    timeoutMsOverride?: number | null,
  ): Promise<TResult> {
    ensureListener();
    const effectiveTimeout =
      timeoutMsOverride === undefined ? options.timeoutMs : timeoutMsOverride;
    return new Promise<TResult>((resolve, reject) => {
      const requestId = `${options.idPrefix}-${String(nextRequestId)}`;
      nextRequestId += 1;
      const timeout =
        effectiveTimeout === null
          ? null
          : window.setTimeout(() => {
              pending.delete(requestId);
              reject(new Error(options.timeoutErrorKey));
            }, effectiveTimeout);
      pending.set(requestId, { resolve, reject, timeout });
      try {
        if (!postRequest(createRequest(requestId))) {
          if (timeout !== null) window.clearTimeout(timeout);
          pending.delete(requestId);
          reject(new Error(options.unavailableErrorKey));
        }
      } catch (caught: unknown) {
        if (timeout !== null) window.clearTimeout(timeout);
        pending.delete(requestId);
        reject(caught instanceof Error ? caught : new Error(String(caught)));
      }
    });
  }

  return { send };
}
