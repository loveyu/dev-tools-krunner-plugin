<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import {
  darkTheme,
  enUS,
  NConfigProvider,
  NMessageProvider,
  useOsTheme,
  zhCN,
  zhTW,
} from 'naive-ui';

import {
  detectLocale,
  initialSystemLocale,
  provideI18n,
  resolveLocale,
  translate,
} from './i18n/runtime';
import { postRequest } from './ipc/bridge';
import { setEffectiveTheme } from './theme/runtime';
import type {
  InputMethodOption,
  OpenConvertDetail,
  OpenJsonDetail,
  Settings,
  SettingsDetail,
} from './ipc/types';
import type { FormatId } from './tools/converter/types';
import type { LauncherAction, LauncherToolId } from './tools/launcher/model';
import BarcodeStudioView from './views/BarcodeStudioView.vue';
import ColorPickerView from './views/ColorPickerView.vue';
import CryptoView from './views/CryptoView.vue';
import DataConvertView from './views/DataConvertView.vue';
import ImageCompressionView from './views/ImageCompressionView.vue';
import ImageEditorView from './views/ImageEditorView.vue';
import JsonWorkbench from './views/JsonWorkbench.vue';
import LauncherView from './views/LauncherView.vue';
import OcrView from './views/OcrView.vue';
import MetadataView from './views/MetadataView.vue';
import SettingsView from './views/SettingsView.vue';
import WatermarkView from './views/WatermarkView.vue';

defineOptions({ name: 'App' });

type View =
  | 'barcode'
  | 'convert'
  | 'color'
  | 'crypto'
  | 'idle'
  | 'image-compress'
  | 'image-editor'
  | 'json'
  | 'launcher'
  | 'ocr'
  | 'metadata'
  | 'settings'
  | 'watermark';

const nativeInitialState = window.__DEVTOOLS_INITIAL_STATE__;
const initialState = nativeInitialState ?? {
  version: 'development',
  settings: {
    showTray: true,
    autostart: false,
    globalShortcutEnabled: false,
    globalShortcut: 'Ctrl+Alt+Space',
    quickInputEnabled: false,
    quickInputShortcut: 'Ctrl+Alt+KeyI',
    quickInputWidth: 560,
    quickInputHeight: 56,
    quickInputIm: '',
    theme: 'system',
    language: 'system',
    metadataBackend: 'builtin',
  },
  systemLocale: detectLocale(navigator.languages),
  converterCapabilities: { nativeFormats: [], phpVersion: null },
  mediaCapabilities: {
    ocr: { available: false, version: null, languages: [] },
    barcode: { available: false, version: null },
  },
  metadataCapabilities: {
    builtinVersion: 'revelo 0.5.5',
    externalAvailable: false,
    externalVersion: null,
  },
  inputMethods: [],
};
const settings = ref<Settings>(initialState.settings);
const inputMethods = ref<readonly InputMethodOption[]>(initialState.inputMethods);
const systemLocale = ref(
  initialSystemLocale(nativeInitialState?.systemLocale, navigator.languages),
);
const locale = computed(() => resolveLocale(settings.value.language, systemLocale.value));
provideI18n(locale);
const osTheme = useOsTheme();
const theme = computed(() => {
  const mode = settings.value.theme;
  return mode === 'dark' || (mode === 'system' && osTheme.value === 'dark') ? darkTheme : null;
});
const naiveLocale = computed(() => {
  if (locale.value === 'zh-CN') return zhCN;
  if (locale.value === 'zh-TW') return zhTW;
  return enUS;
});
const view = ref<View>('idle');
const previousView = ref<View>('idle');
const hasOpenedJson = ref<boolean>(false);
const jsonPayload = ref<string>('');
const convertPayload = ref<string>('');
const convertSourceHint = ref<FormatId | null>(null);
const convertActivation = ref<number>(0);
const convertCanGoBack = ref<boolean>(false);
const settingsError = ref<string | null>(null);
const launcherActivation = ref(0);
const keepJsonMounted = computed(
  () => hasOpenedJson.value && (view.value === 'json' || view.value === 'convert'),
);

watch(
  () => settings.value.theme,
  (mode) => {
    document.documentElement.dataset['theme'] = mode;
  },
  { immediate: true },
);

// 同步生效主题给 Naive UI 之外的组件（CodeMirror 编辑器等）。
watch(
  theme,
  (value) => {
    setEffectiveTheme(value !== null);
  },
  { immediate: true },
);

function handleOpenJson(event: Event): void {
  if (!(event instanceof CustomEvent) || !isOpenJsonDetail(event.detail)) {
    return;
  }
  jsonPayload.value = event.detail.payload;
  hasOpenedJson.value = true;
  view.value = 'json';
}

function handleOpenSettings(): void {
  if (view.value !== 'settings') {
    previousView.value = view.value;
  }
  view.value = 'settings';
  postRequest({ type: 'settingsGet' });
}

function handleOpenLauncher(): void {
  launcherActivation.value += 1;
  view.value = 'launcher';
}

function handleOpenConvert(event: Event): void {
  if (!(event instanceof CustomEvent) || !isOpenConvertDetail(event.detail)) {
    return;
  }
  openConvert(event.detail.payload, null, false);
}

function handleOpenOcr(): void {
  view.value = 'ocr';
}

function handleOpenBarcode(): void {
  view.value = 'barcode';
}

function handleOpenImageCompress(): void {
  view.value = 'image-compress';
}

function handleOpenImageEditor(): void {
  view.value = 'image-editor';
}

function handleOpenWatermark(): void {
  view.value = 'watermark';
}

function handleOpenCrypto(): void {
  view.value = 'crypto';
}

function handleOpenMetadata(): void {
  view.value = 'metadata';
}

function handleOpenColor(): void {
  view.value = 'color';
}

function handleLanguageChange(): void {
  if (nativeInitialState === undefined) {
    systemLocale.value = detectLocale(navigator.languages);
  }
}

function syncViewportMetrics(): void {
  const viewport = window.visualViewport;
  const width = viewport?.width ?? window.innerWidth;
  const height = viewport?.height ?? window.innerHeight;
  document.documentElement.style.setProperty('--app-viewport-width', `${String(width)}px`);
  document.documentElement.style.setProperty('--app-viewport-height', `${String(height)}px`);
}

function t(key: string): string {
  return translate(locale.value, key);
}

function openConvert(payload: string, sourceHint: FormatId | null, canGoBack: boolean): void {
  convertPayload.value = payload;
  convertSourceHint.value = sourceHint;
  convertCanGoBack.value = canGoBack;
  convertActivation.value += 1;
  view.value = 'convert';
}

function openConvertFromJson(payload: string): void {
  openConvert(payload, 'json', true);
}

function backToJson(): void {
  view.value = 'json';
}

function handleSettings(event: Event): void {
  if (!(event instanceof CustomEvent) || !isSettingsDetail(event.detail)) {
    return;
  }
  settings.value = event.detail.settings;
  settingsError.value = event.detail.error;
  if (event.detail.inputMethods !== undefined) {
    inputMethods.value = event.detail.inputMethods;
  }
}

function hasNonShortcutChange(previous: Settings, next: Settings): boolean {
  return (
    previous.showTray !== next.showTray ||
    previous.autostart !== next.autostart ||
    previous.quickInputWidth !== next.quickInputWidth ||
    previous.quickInputHeight !== next.quickInputHeight ||
    previous.quickInputIm !== next.quickInputIm ||
    previous.theme !== next.theme ||
    previous.language !== next.language ||
    previous.metadataBackend !== next.metadataBackend
  );
}

function updateSettings(nextSettings: Settings): void {
  const previous = settings.value;
  settingsError.value = null;
  // 仅当非快捷键字段确有变更时才做即时乐观更新，纯快捷键变更保持 settings 引用不变
  // 等待后端确认或失败回滚，避免快捷键输入框提交瞬间被弹回旧值。
  if (hasNonShortcutChange(previous, nextSettings)) {
    settings.value = {
      ...nextSettings,
      globalShortcutEnabled: previous.globalShortcutEnabled,
      globalShortcut: previous.globalShortcut,
      quickInputEnabled: previous.quickInputEnabled,
      quickInputShortcut: previous.quickInputShortcut,
    };
  }
  if (!postRequest({ type: 'settingsUpdate', settings: nextSettings })) {
    settings.value = { ...previous };
    settingsError.value = t('settings.errors.ipcUnavailable');
  }
}

function activateLauncher(action: LauncherAction): void {
  if (action.type === 'open-settings') {
    handleOpenSettings();
    return;
  }
  openLauncherTool(action.tool, action.payload);
}

function openLauncherTool(tool: LauncherToolId, payload: string): void {
  switch (tool) {
    case 'json':
      jsonPayload.value = payload === '' ? '{}' : payload;
      hasOpenedJson.value = true;
      view.value = 'json';
      break;
    case 'convert':
      openConvert(payload, null, false);
      break;
    case 'ocr':
      handleOpenOcr();
      break;
    case 'barcode':
      handleOpenBarcode();
      break;
    case 'image-compress':
      handleOpenImageCompress();
      break;
    case 'image-editor':
      handleOpenImageEditor();
      break;
    case 'watermark':
      handleOpenWatermark();
      break;
    case 'crypto':
      handleOpenCrypto();
      break;
    case 'metadata':
      handleOpenMetadata();
      break;
    case 'color':
      handleOpenColor();
      break;
  }
}

function closeWindow(): void {
  postRequest({ type: 'windowHide' });
}

function goBack(): void {
  view.value = previousView.value === 'settings' ? 'idle' : previousView.value;
}

function isOpenJsonDetail(detail: unknown): detail is OpenJsonDetail {
  return isRecord(detail) && typeof detail['payload'] === 'string';
}

function isOpenConvertDetail(detail: unknown): detail is OpenConvertDetail {
  return isRecord(detail) && typeof detail['payload'] === 'string';
}

function isSettingsDetail(detail: unknown): detail is SettingsDetail {
  if (!isRecord(detail) || !isRecord(detail['settings'])) {
    return false;
  }
  const candidate = detail['settings'];
  const error = detail['error'];
  const methods = detail['inputMethods'];
  return (
    typeof candidate['showTray'] === 'boolean' &&
    typeof candidate['autostart'] === 'boolean' &&
    typeof candidate['globalShortcutEnabled'] === 'boolean' &&
    typeof candidate['globalShortcut'] === 'string' &&
    typeof candidate['quickInputEnabled'] === 'boolean' &&
    typeof candidate['quickInputShortcut'] === 'string' &&
    typeof candidate['quickInputWidth'] === 'number' &&
    typeof candidate['quickInputHeight'] === 'number' &&
    typeof candidate['quickInputIm'] === 'string' &&
    isThemeMode(candidate['theme']) &&
    isLanguageMode(candidate['language']) &&
    isMetadataBackend(candidate['metadataBackend']) &&
    (error === null || typeof error === 'string') &&
    (methods === undefined || isInputMethodOptions(methods))
  );
}

function isInputMethodOptions(value: unknown): value is readonly InputMethodOption[] {
  return (
    Array.isArray(value) &&
    value.every(
      (item) =>
        isRecord(item) && typeof item['id'] === 'string' && typeof item['label'] === 'string',
    )
  );
}

function isThemeMode(value: unknown): value is Settings['theme'] {
  return value === 'system' || value === 'light' || value === 'dark';
}

function isLanguageMode(value: unknown): value is Settings['language'] {
  return value === 'system' || value === 'zh-CN' || value === 'zh-TW' || value === 'en-US';
}

function isMetadataBackend(value: unknown): value is Settings['metadataBackend'] {
  return value === 'builtin' || value === 'external';
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

// WebView 内嵌 HTML 无法打开新窗口，外链统一经 IPC 交给系统：http(s) 走默认浏览器，
// mailto 交给系统默认邮件客户端。纯浏览器调试（无 window.ipc）时保持默认行为。
function handleExternalLinkClick(event: MouseEvent): void {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey) {
    return;
  }
  const anchor = event.target;
  if (!(anchor instanceof Element)) {
    return;
  }
  const link = anchor.closest('a[href]');
  if (!(link instanceof HTMLAnchorElement)) {
    return;
  }
  const href = link.getAttribute('href');
  if (href === null || !/^(https?|mailto):/i.test(href) || window.ipc === undefined) {
    return;
  }
  event.preventDefault();
  postRequest({ type: 'openExternal', url: link.href });
}

onMounted(() => {
  syncViewportMetrics();
  window.addEventListener('resize', syncViewportMetrics);
  window.visualViewport?.addEventListener('resize', syncViewportMetrics);
  window.addEventListener('devtools:open-json', handleOpenJson);
  window.addEventListener('devtools:open-convert', handleOpenConvert);
  window.addEventListener('devtools:open-ocr', handleOpenOcr);
  window.addEventListener('devtools:open-barcode', handleOpenBarcode);
  window.addEventListener('devtools:open-image-compress', handleOpenImageCompress);
  window.addEventListener('devtools:open-image-editor', handleOpenImageEditor);
  window.addEventListener('devtools:open-watermark', handleOpenWatermark);
  window.addEventListener('devtools:open-crypto', handleOpenCrypto);
  window.addEventListener('devtools:open-metadata', handleOpenMetadata);
  window.addEventListener('devtools:open-color', handleOpenColor);
  window.addEventListener('devtools:open-settings', handleOpenSettings);
  window.addEventListener('devtools:open-launcher', handleOpenLauncher);
  window.addEventListener('devtools:settings', handleSettings);
  window.addEventListener('languagechange', handleLanguageChange);
  document.addEventListener('click', handleExternalLinkClick, true);
});

onBeforeUnmount(() => {
  window.removeEventListener('resize', syncViewportMetrics);
  window.visualViewport?.removeEventListener('resize', syncViewportMetrics);
  window.removeEventListener('devtools:open-json', handleOpenJson);
  window.removeEventListener('devtools:open-convert', handleOpenConvert);
  window.removeEventListener('devtools:open-ocr', handleOpenOcr);
  window.removeEventListener('devtools:open-barcode', handleOpenBarcode);
  window.removeEventListener('devtools:open-image-compress', handleOpenImageCompress);
  window.removeEventListener('devtools:open-image-editor', handleOpenImageEditor);
  window.removeEventListener('devtools:open-watermark', handleOpenWatermark);
  window.removeEventListener('devtools:open-crypto', handleOpenCrypto);
  window.removeEventListener('devtools:open-metadata', handleOpenMetadata);
  window.removeEventListener('devtools:open-color', handleOpenColor);
  window.removeEventListener('devtools:open-settings', handleOpenSettings);
  window.removeEventListener('devtools:open-launcher', handleOpenLauncher);
  window.removeEventListener('devtools:settings', handleSettings);
  window.removeEventListener('languagechange', handleLanguageChange);
  document.removeEventListener('click', handleExternalLinkClick, true);
});
</script>

<template>
  <NConfigProvider :locale="naiveLocale" :theme="theme">
    <NMessageProvider>
      <JsonWorkbench
        v-if="keepJsonMounted"
        v-show="view === 'json'"
        :payload="jsonPayload"
        @convert="openConvertFromJson"
      />
      <DataConvertView
        v-if="view === 'convert'"
        :activation="convertActivation"
        :can-go-back="convertCanGoBack"
        :capabilities="initialState.converterCapabilities"
        :payload="convertPayload"
        :source-hint="convertSourceHint"
        @back="backToJson"
      />
      <OcrView v-if="view === 'ocr'" :capability="initialState.mediaCapabilities.ocr" />
      <BarcodeStudioView
        v-if="view === 'barcode'"
        :capability="initialState.mediaCapabilities.barcode"
      />
      <ImageCompressionView v-if="view === 'image-compress'" />
      <ImageEditorView v-if="view === 'image-editor'" />
      <WatermarkView v-if="view === 'watermark'" />
      <CryptoView v-if="view === 'crypto'" />
      <MetadataView v-if="view === 'metadata'" :capabilities="initialState.metadataCapabilities" />
      <ColorPickerView v-if="view === 'color'" />
      <LauncherView
        v-if="view === 'launcher'"
        :activation="launcherActivation"
        @activate="activateLauncher"
        @close="closeWindow"
      />
      <SettingsView
        v-if="view === 'settings'"
        :can-go-back="previousView !== 'idle' && previousView !== 'settings'"
        :error="settingsError"
        :input-methods="inputMethods"
        :settings="settings"
        :metadata-capabilities="initialState.metadataCapabilities"
        :version="initialState.version"
        @back="goBack"
        @update="updateSettings"
      />
      <main v-if="view === 'idle'" class="idle-view">
        <h1>DevTools Worker</h1>
        <p>
          {{ t('ui.openToolsFromLauncherOrKrunner') }}
        </p>
      </main>
    </NMessageProvider>
  </NConfigProvider>
</template>
