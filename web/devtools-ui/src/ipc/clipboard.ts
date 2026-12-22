import { postRequest } from './bridge';

/**
 * 写入系统剪贴板文本；若 WebView IPC 不可用，浏览器调试环境回退到 navigator.clipboard。
 */
export async function copyText(text: string): Promise<boolean> {
  if (postRequest({ type: 'clipboardWrite', text })) {
    return true;
  }
  const clipboard = Reflect.get(navigator, 'clipboard') as Clipboard | undefined;
  if (clipboard !== undefined && typeof clipboard.writeText === 'function') {
    try {
      await clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }
  return false;
}

/** 将 PNG 等图片 Blob 写入浏览器/WebView 剪贴板。 */
export async function copyImageBlob(blob: Blob): Promise<void> {
  const clipboard = Reflect.get(navigator, 'clipboard') as Clipboard | undefined;
  const ClipboardItemConstructor = Reflect.get(globalThis, 'ClipboardItem') as
    typeof ClipboardItem | undefined;
  if (clipboard === undefined || ClipboardItemConstructor === undefined) {
    throw new Error('ui.thisWebviewDoesNotSupportImageClipboardAccess');
  }
  await clipboard.write([new ClipboardItemConstructor({ [blob.type]: blob })]);
}
