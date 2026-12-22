/** 统一提取异常消息，供视图层走 i18n 翻译或展示。 */
export function errorMessage(caught: unknown): string {
  return caught instanceof Error ? caught.message : String(caught);
}

/** 将本地图片 File 解码为 HTMLImageElement，并及时回收临时 ObjectURL。 */
export function loadImageElement(file: File): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(file);
    const image = new Image();
    image.onload = (): void => {
      URL.revokeObjectURL(url);
      resolve(image);
    };
    image.onerror = (): void => {
      URL.revokeObjectURL(url);
      reject(new Error('errors.imageDecodeFailed'));
    };
    image.src = url;
  });
}

/** 将离屏或可见 canvas 编码为指定 MIME 的 Blob；浏览器静默回退为其他 MIME 时明确报错。 */
export function encodeCanvas(
  canvas: HTMLCanvasElement,
  mimeType: string,
  quality?: number,
): Promise<Blob> {
  return new Promise((resolve, reject) => {
    canvas.toBlob(
      (blob) => {
        if (blob === null) {
          reject(new Error('errors.imageEncodeFailed'));
          return;
        }
        if (blob.type !== '' && blob.type !== mimeType) {
          reject(new Error('errors.outputFormatUnavailable'));
          return;
        }
        resolve(blob);
      },
      mimeType,
      quality,
    );
  });
}

/**
 * 探测当前 WebView 真正支持的 Canvas 编码格式（如 Linux WebKitGTK 可能缺 WebP 编码器）。
 * 每个候选格式独立 try/catch，避免单一格式返回 null 中断其余探测。
 */
export async function probeCanvasFormats<T extends string>(candidates: readonly T[]): Promise<T[]> {
  const probe = document.createElement('canvas');
  probe.width = 2;
  probe.height = 2;
  const supported: T[] = [];
  for (const mime of candidates) {
    try {
      const blob = await encodeCanvas(probe, mime, 0.8);
      if (blob.type === mime) {
        supported.push(mime);
      }
    } catch {
      // 该格式在当前 WebView 不可用，跳过。
    }
  }
  return supported;
}
