export type LauncherToolId =
  | 'barcode'
  | 'color'
  | 'convert'
  | 'crypto'
  | 'image-compress'
  | 'image-editor'
  | 'json'
  | 'metadata'
  | 'ocr'
  | 'watermark';

export type LauncherAction =
  | { readonly type: 'open-settings' }
  | { readonly type: 'open-tool'; readonly tool: LauncherToolId; readonly payload: string };

export type LauncherMatch = {
  readonly id: string;
  readonly title: string;
  readonly description: string;
  readonly keywords: readonly string[];
  readonly action: LauncherAction;
};

const JSON_TOOL: Omit<LauncherMatch, 'action'> = {
  id: 'json',
  title: 'ui.jsonWorkbench',
  description: 'ui.formatMinifySearchAndOpenDataConversion',
  keywords: ['json', 'j', 'json工作台', 'json工作臺', '工作台'],
};

const TOOLS: readonly Omit<LauncherMatch, 'action'>[] = [
  JSON_TOOL,
  {
    id: 'convert',
    title: 'ui.dataConversion',
    description: 'ui.convertBetweenJsonYamlXmlUrlJwtAndMore',
    keywords: ['convert', 'cv', 'co', '数据转换', '資料轉換', '转换', '轉換'],
  },
  {
    id: 'ocr',
    title: 'ui.ocrTextRecognition',
    description: 'ui.recognizeImageTextWithLocalTesseract',
    keywords: ['ocr', '文字识别', '文字辨識', '识别', '辨識'],
  },
  {
    id: 'barcode',
    title: 'ui.barcodeAndQrCode',
    description: 'ui.recognizeAndGenerateBarcodesAndQrCodes',
    keywords: ['barcode', 'bar', 'qr', 'qrcode', '条码', '條碼', '二维码', '二維碼'],
  },
  {
    id: 'image-compress',
    title: 'ui.imageCompression',
    description: 'ui.frontendOnlyCompressionWithBeforeAndAfterComparison',
    keywords: [
      'compress',
      'squoosh',
      'image-compress',
      'imgcompress',
      '图片压缩',
      '圖片壓縮',
      '压缩',
      '壓縮',
    ],
  },
  {
    id: 'image-editor',
    title: 'ui.imageEditor',
    description: 'ui.cropRotateDrawFilterCopyAndExport',
    keywords: [
      'editor',
      'image-editor',
      'edit-image',
      'imageedit',
      'imgedit',
      '图片编辑',
      '圖片編輯',
      '编辑',
      '編輯',
    ],
  },
  {
    id: 'watermark',
    title: 'watermark.title',
    description: 'watermark.launcherDescription',
    keywords: [
      'watermark',
      'wm',
      'image-watermark',
      'watermarker',
      '图片水印',
      '圖片浮水印',
      '水印',
      '浮水印',
    ],
  },
  {
    id: 'crypto',
    title: 'crypto.title',
    description: 'crypto.launcherDescription',
    keywords: ['crypto', 'encrypt', 'decrypt', 'cipher', 'aes', '加密', '解密', '加解密'],
  },
  {
    id: 'metadata',
    title: 'metadata.title',
    description: 'metadata.launcherDescription',
    keywords: ['exif', 'metadata', 'mediainfo', 'exiftool', '元数据', '中繼資料', '媒體資訊'],
  },
  {
    id: 'color',
    title: 'color.title',
    description: 'color.launcherDescription',
    keywords: ['color', 'colour', 'picker', 'eyedropper', '取色', '颜色', '顏色', '色板'],
  },
  {
    id: 'settings',
    title: 'ui.devtoolsSettings',
    description: 'ui.trayAutostartAppearanceLanguageAndGlobalShortcut',
    keywords: ['settings', 'setting', 'config', '设置', '設定'],
  },
];

export type LabelResolver = (key: string) => string;

export function matchLauncherQuery(
  query: string,
  resolveLabel?: LabelResolver,
): readonly LauncherMatch[] {
  const trimmed = query.trim();
  if (trimmed === '') {
    return TOOLS.map((tool) => toolMatch(tool, ''));
  }

  const directJson = parseDirectJson(trimmed);
  if (directJson !== null) {
    return [toolMatch(JSON_TOOL, directJson)];
  }

  const separatorIndex = trimmed.search(/\s/u);
  const command = separatorIndex === -1 ? trimmed : trimmed.slice(0, separatorIndex);
  // 保留载荷中的连续空格与换行，避免 `json {"msg":"a   b"}` 空白被折叠损坏。
  const payload = separatorIndex === -1 ? '' : trimmed.slice(separatorIndex).trimStart();
  const normalizedCommand = command.toLowerCase();
  const normalizedFull = trimmed.toLowerCase();

  const exact = TOOLS.find((tool) =>
    tool.keywords.some((keyword) => keyword.toLowerCase() === normalizedCommand),
  );
  if (exact !== undefined) {
    return [toolMatch(exact, payload)];
  }

  const scored = TOOLS.map((tool, index) => ({
    tool,
    index,
    score: scoreTool(tool, normalizedFull, resolveLabel),
  }))
    .filter((entry) => entry.score > 0)
    .sort((left, right) => right.score - left.score || left.index - right.index);

  return scored.map((entry) => toolMatch(entry.tool, ''));
}

function scoreTool(
  tool: Omit<LauncherMatch, 'action'>,
  normalizedQuery: string,
  resolveLabel: LabelResolver | undefined,
): number {
  const lowerKeywords = tool.keywords.map((keyword) => keyword.toLowerCase());
  if (lowerKeywords.some((keyword) => keyword.startsWith(normalizedQuery))) {
    return 3;
  }
  if (lowerKeywords.some((keyword) => keyword.includes(normalizedQuery))) {
    return 2;
  }
  if (resolveLabel !== undefined) {
    const label = resolveLabel(tool.title).toLowerCase();
    if (label.includes(normalizedQuery)) {
      return 1;
    }
  }
  return 0;
}

function parseDirectJson(query: string): string | null {
  if (!(query.startsWith('{') || query.startsWith('['))) {
    return null;
  }
  try {
    JSON.parse(query);
    return query;
  } catch {
    return null;
  }
}

function toolMatch(tool: Omit<LauncherMatch, 'action'>, payload: string): LauncherMatch {
  const action: LauncherAction =
    tool.id === 'settings'
      ? { type: 'open-settings' }
      : {
          type: 'open-tool',
          tool: tool.id as LauncherToolId,
          payload,
        };
  return { ...tool, action };
}
