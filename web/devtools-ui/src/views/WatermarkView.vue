<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, provide, reactive, ref, watch } from 'vue';
import { NAlert, NCard, NEmpty, NTag, useMessage } from 'naive-ui';

import WatermarkSettingsPanel from '../components/WatermarkSettingsPanel.vue';
import { useI18n } from '../i18n/runtime';
import { copyImageBlob } from '../ipc/clipboard';
import { validateCompressionFileMetadata } from '../tools/image-compression/model';
import { COMPRESSION_IMAGE_TYPES } from '../tools/image-compression/types';
import { encodeCanvas, errorMessage } from '../tools/media/canvas';
import { downloadBlob } from '../tools/media/download';
import { firstImageFile } from '../tools/media/image';
import {
  DEFAULT_TIME_TEMPLATE,
  WATERMARKER_PROJECT_URL,
  WATERMARK_SETTINGS_KEY,
  createDefaultWatermarkSettings,
  watermarkedFilename,
} from '../tools/watermark/model';
import {
  buildPreviewBaseCanvas,
  composeWatermark,
  loadImageElement,
  PREVIEW_CLOCK_TICK_MS,
  renderWatermark,
} from '../tools/watermark/renderer';

defineOptions({ name: 'WatermarkView' });

const message = useMessage();
const { t } = useI18n();

const sourceInput = ref<HTMLInputElement | null>(null);
const watermarkInput = ref<HTMLInputElement | null>(null);
const sourceFile = ref<File | null>(null);
const sourceImage = ref<HTMLImageElement | null>(null);
const watermarkFile = ref<File | null>(null);
const watermarkImage = ref<HTMLImageElement | null>(null);
const previewCanvasHost = ref<HTMLElement | null>(null);
const hasPreview = ref(false);
const saving = ref(false);
const error = ref<string | null>(null);

let sourceSequence = 0;
let watermarkSequence = 0;
let disposed = false;

/** 默认文案对齐原项目：两行说明 + 一行时间模板。 */
function defaultWatermarkText(): string {
  return `${t('watermark.defaults.line1')}\n${t('watermark.defaults.line2')}\n${DEFAULT_TIME_TEMPLATE}`;
}

const settings = reactive(createDefaultWatermarkSettings(defaultWatermarkText()));
// 设置面板通过 inject 直接修改该对象，驱动实时预览。
provide(WATERMARK_SETTINGS_KEY, settings);

const hasActiveTimeTemplate = computed(
  () =>
    sourceImage.value !== null && settings.mode === 'text' && /\{[YMDhms]\}/.test(settings.text),
);
const canSave = computed(() => {
  if (sourceImage.value === null) return false;
  return settings.mode === 'text' ? settings.text.trim() !== '' : watermarkImage.value !== null;
});

let previewTimer: number | null = null;
let clockTimer: number | null = null;
let previewBaseCanvas: HTMLCanvasElement | null = null;
let previewCanvasEl: HTMLCanvasElement | null = null;

onMounted(() => {
  window.addEventListener('paste', handlePaste);
  schedulePreview();
});

onBeforeUnmount(() => {
  disposed = true;
  previewBaseCanvas = null;
  previewCanvasEl = null;
  window.removeEventListener('paste', handlePaste);
  if (previewTimer !== null) window.clearTimeout(previewTimer);
  if (clockTimer !== null) window.clearInterval(clockTimer);
});

// 仅在存在原图、处于文字模式且包含时间占位符时按秒刷新预览，避免无原图或图片模式空转。
watch(
  hasActiveTimeTemplate,
  (active) => {
    startClock(active);
  },
  { immediate: true },
);

watch(
  settings,
  () => {
    schedulePreview();
  },
  { deep: true },
);

function startClock(active: boolean): void {
  if (clockTimer !== null) {
    window.clearInterval(clockTimer);
    clockTimer = null;
  }
  if (active) {
    clockTimer = window.setInterval(() => {
      schedulePreview();
    }, PREVIEW_CLOCK_TICK_MS);
  }
}

function schedulePreview(): void {
  if (sourceImage.value === null) return;
  if (previewTimer !== null) window.clearTimeout(previewTimer);
  previewTimer = window.setTimeout(() => {
    renderPreview();
  }, 120);
}

/** 预览直接复用单个 canvas 与预缩放底图，避免每秒刷新重建 DOM 并重复重采样完整原图。 */
function renderPreview(): void {
  const source = sourceImage.value;
  const host = previewCanvasHost.value;
  if (source === null || host === null) return;
  try {
    if (previewCanvasEl === null) {
      previewCanvasEl = document.createElement('canvas');
      previewCanvasEl.className = 'watermark-view__preview-canvas';
    }
    composeWatermark({
      source,
      previewBase: previewBaseCanvas,
      targetCanvas: previewCanvasEl,
      watermarkImage: watermarkImage.value,
      settings: { ...settings, textStyle: { ...settings.textStyle } },
      now: new Date(),
      preview: true,
    });
    if (previewCanvasEl.parentElement !== host) {
      host.replaceChildren(previewCanvasEl);
    }
    hasPreview.value = true;
    error.value = null;
  } catch (caught: unknown) {
    error.value = t(errorMessage(caught));
  }
}

function openSourcePicker(): void {
  sourceInput.value?.click();
}

function openWatermarkPicker(): void {
  watermarkInput.value?.click();
}

function handleSourceInput(event: Event): void {
  const input = event.target;
  if (!(input instanceof HTMLInputElement) || input.files === null) return;
  const file = firstImageFile(input.files);
  if (file !== null) void selectSource(file);
  input.value = '';
}

function handleWatermarkInput(event: Event): void {
  const input = event.target;
  if (!(input instanceof HTMLInputElement) || input.files === null) return;
  const file = firstImageFile(input.files);
  if (file !== null) void selectWatermark(file);
  input.value = '';
}

function handleDrop(event: DragEvent): void {
  const file = event.dataTransfer === null ? null : firstImageFile(event.dataTransfer.files);
  if (file !== null) void selectSource(file);
}

function handlePaste(event: ClipboardEvent): void {
  // 编辑文字弹窗等输入控件获得焦点时，不抢占剪贴板事件覆盖原图。
  const target = event.target;
  if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) return;
  if (event.clipboardData === null) return;
  const file = firstImageFile(event.clipboardData.files);
  if (file === null) return;
  event.preventDefault();
  void selectSource(file);
}

async function selectSource(file: File): Promise<void> {
  const validationError = validateCompressionFileMetadata(file.type, file.size);
  if (validationError !== null) {
    error.value = t(validationError);
    return;
  }
  const sequence = (sourceSequence += 1);
  try {
    const image = await loadImageElement(file);
    if (disposed || sequence !== sourceSequence) return;
    previewBaseCanvas = buildPreviewBaseCanvas(image);
    sourceFile.value = file;
    sourceImage.value = image;
    error.value = null;
    schedulePreview();
  } catch (caught: unknown) {
    if (!disposed && sequence === sourceSequence) {
      error.value = t(errorMessage(caught));
    }
  }
}

async function selectWatermark(file: File): Promise<void> {
  const validationError = validateCompressionFileMetadata(file.type, file.size);
  if (validationError !== null) {
    error.value = t(validationError);
    return;
  }
  const sequence = (watermarkSequence += 1);
  try {
    const image = await loadImageElement(file);
    if (disposed || sequence !== watermarkSequence) return;
    watermarkFile.value = file;
    watermarkImage.value = image;
    error.value = null;
    schedulePreview();
  } catch (caught: unknown) {
    if (!disposed && sequence === watermarkSequence) {
      error.value = t(errorMessage(caught));
    }
  }
}

function resetSettings(): void {
  const defaults = createDefaultWatermarkSettings(defaultWatermarkText());
  Object.assign(settings, {
    ...defaults,
    outputType: settings.outputType,
    textStyle: { ...defaults.textStyle },
  });
}

function validateBeforeExport(): boolean {
  if (sourceImage.value === null) {
    error.value = t('watermark.errors.noSource');
    return false;
  }
  if (settings.mode === 'text' && settings.text.trim() === '') {
    error.value = t('watermark.errors.missingSourceOrContent');
    return false;
  }
  if (settings.mode === 'image' && watermarkImage.value === null) {
    error.value = t('watermark.errors.noWatermarkImage');
    return false;
  }
  return true;
}

async function saveImage(): Promise<void> {
  if (saving.value || !validateBeforeExport() || sourceImage.value === null) return;
  saving.value = true;
  error.value = null;
  try {
    const result = await renderWatermark({
      source: sourceImage.value,
      watermarkImage: watermarkImage.value,
      settings: { ...settings, textStyle: { ...settings.textStyle } },
      now: new Date(),
      preview: false,
    });
    downloadBlob(result.blob, watermarkedFilename(sourceFile.value?.name ?? '', result.mimeType));
    message.success(t('watermark.messages.imageSaved'));
  } catch (caught: unknown) {
    error.value = t(errorMessage(caught));
  } finally {
    saving.value = false;
  }
}

async function copyFullResolution(): Promise<void> {
  if (saving.value || !validateBeforeExport() || sourceImage.value === null) return;
  saving.value = true;
  error.value = null;
  try {
    // 始终按原图分辨率实时合成再复制 PNG，避免复制低清预览或防抖前的旧状态。
    const canvas = composeWatermark({
      source: sourceImage.value,
      watermarkImage: watermarkImage.value,
      settings: {
        ...settings,
        outputType: 'image/png',
        textStyle: { ...settings.textStyle },
      },
      now: new Date(),
      preview: false,
    });
    const blob = await encodeCanvas(canvas, 'image/png');
    await copyImageBlob(blob);
    message.success(t('watermark.messages.imageCopied'));
  } catch (caught: unknown) {
    error.value = t(errorMessage(caught));
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <main class="watermark-view" @dragover.prevent @drop.prevent="handleDrop">
    <header class="watermark-view__header">
      <div>
        <h1>{{ t('watermark.title') }}</h1>
        <p>{{ t('watermark.description') }}</p>
      </div>
      <NTag :bordered="false" size="small" type="success">
        {{ t('ui.frontendOnlyLocalProcessing') }}
      </NTag>
    </header>

    <NAlert v-if="error !== null" closable type="error" @close="error = null">
      {{ error }}
    </NAlert>

    <input
      ref="sourceInput"
      class="watermark-view__file-input"
      type="file"
      :accept="COMPRESSION_IMAGE_TYPES.join(',')"
      @change="handleSourceInput"
    />
    <input
      ref="watermarkInput"
      class="watermark-view__file-input"
      type="file"
      :accept="COMPRESSION_IMAGE_TYPES.join(',')"
      @change="handleWatermarkInput"
    />

    <section class="watermark-view__workspace">
      <NCard :bordered="false" class="watermark-view__preview-card" content-style="height: 100%">
        <button
          v-if="sourceImage === null"
          class="watermark-view__empty"
          type="button"
          @click="openSourcePicker"
        >
          <NEmpty :description="t('watermark.empty.chooseDropOrPaste')" />
        </button>
        <div
          v-else
          ref="previewCanvasHost"
          class="watermark-view__preview"
          :aria-label="t('watermark.preview.alt')"
          role="img"
        />
      </NCard>

      <NCard :bordered="false" :title="t('watermark.settings.title')" class="watermark-view__panel">
        <WatermarkSettingsPanel
          :watermark-file-name="watermarkFile?.name ?? null"
          :can-save="canSave"
          :saving="saving"
          :copy-enabled="canSave && hasPreview"
          @choose-source="openSourcePicker"
          @choose-watermark="openWatermarkPicker"
          @reset="resetSettings"
          @save="saveImage"
          @copy="copyFullResolution"
        />
      </NCard>
    </section>

    <footer class="open-source-attribution">
      <span>{{ t('opensource.featureInspiredBy') }}</span>
      <a :href="WATERMARKER_PROJECT_URL" target="_blank" rel="noopener noreferrer">
        TransparentLC/watermarker · {{ t('opensource.openOriginalProject') }}
      </a>
    </footer>
  </main>
</template>

<style scoped lang="scss">
.watermark-view {
  display: flex;
  flex-direction: column;
  gap: var(--page-gap);
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: auto;
  padding: var(--page-padding);

  > header,
  > :deep(.n-alert),
  > footer {
    flex: 0 0 auto;
  }

  &__header {
    align-items: center;
    display: flex;
    flex-wrap: wrap;
    gap: 0.75rem;
    justify-content: space-between;

    h1,
    p {
      margin: 0;
    }

    p {
      color: var(--muted-color);
      margin-top: 0.25rem;
    }
  }

  &__file-input {
    display: none;
  }

  &__workspace {
    display: grid;
    flex: 1 1 auto;
    gap: 1rem;
    grid-template-columns: minmax(0, 1fr) minmax(19rem, 23rem);
    min-height: 20rem;
  }

  &__preview-card {
    background: var(--panel-color);
    min-height: 0;

    :deep(.n-card-content) {
      display: grid;
      min-height: 0;
    }
  }

  &__empty {
    background: transparent;
    border: 0;
    cursor: pointer;
    display: grid;
    min-height: 100%;
    place-items: center;
    width: 100%;
  }

  &__preview {
    background: repeating-conic-gradient(var(--checker-color-a) 0 25%, var(--checker-color-b) 0 50%)
      50% / 1rem 1rem;
    border-radius: 0.5rem;
    display: grid;
    height: 100%;
    min-height: 0;
    overflow: hidden;
    place-items: center;
    width: 100%;

    // 预览画布由脚本插入（renderPreview），保持与容器等比缩放。
    :deep(canvas) {
      display: block;
      height: 100%;
      max-height: 100%;
      max-width: 100%;
      object-fit: contain;
      width: 100%;
    }
  }

  &__panel {
    background: var(--panel-color);
    min-height: 0;
    overflow: hidden;

    :deep(.n-card-content) {
      flex: 1 1 auto;
      min-height: 0;
      overflow: auto;
    }
  }
}

@media (width <= 900px) {
  .watermark-view {
    &__header {
      align-items: flex-start;
      flex-direction: column;
      gap: 0.75rem;
    }

    &__workspace {
      flex: 0 0 auto;
      grid-template-columns: 1fr;
      grid-template-rows: minmax(16rem, 48vh) auto;
    }
  }
}
</style>
