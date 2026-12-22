<script setup lang="ts">
import type { CSSProperties } from 'vue';
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import {
  NAlert,
  NButton,
  NCard,
  NEmpty,
  NInputNumber,
  NSelect,
  NSlider,
  NSpin,
  NStatistic,
  NTag,
  useMessage,
} from 'naive-ui';

import { useI18n } from '../i18n/runtime';
import { errorMessage, probeCanvasFormats } from '../tools/media/canvas';
import { downloadBlob } from '../tools/media/download';
import { firstImageFile } from '../tools/media/image';
import { compressImage, inspectImage } from '../tools/image-compression/compressor';
import {
  MAX_OUTPUT_DIMENSION,
  defaultOutputType,
  formatFileSize,
  initialTargetDimensions,
  outputFilename,
  sizeDelta,
  validateCompressionFileMetadata,
} from '../tools/image-compression/model';
import type {
  CompressionResult,
  ImageDimensions,
  OutputImageType,
} from '../tools/image-compression/types';
import { COMPRESSION_IMAGE_TYPES, OUTPUT_IMAGE_TYPES } from '../tools/image-compression/types';

defineOptions({ name: 'ImageCompressionView' });

const message = useMessage();
const { t } = useI18n();
const fileInput = ref<HTMLInputElement | null>(null);
const selectedFile = ref<File | null>(null);
const sourceDimensions = ref<ImageDimensions | null>(null);
const outputResult = ref<CompressionResult | null>(null);
const originalUrl = ref<string | null>(null);
const outputUrl = ref<string | null>(null);
const supportedTypes = ref<readonly OutputImageType[]>([...OUTPUT_IMAGE_TYPES]);
const outputType = ref<OutputImageType>('image/webp');
const qualityPercent = ref<number>(82);
const maxWidth = ref<number | null>(null);
const maxHeight = ref<number | null>(null);
const comparisonPosition = ref<number>(50);
const busy = ref<boolean>(false);
const error = ref<string | null>(null);

let disposed = false;
let taskSequence = 0;
let recompressTimer: number | null = null;

const outputTypeOptions = computed<{ readonly label: string; readonly value: OutputImageType }[]>(
  () =>
    supportedTypes.value.map((value) => ({
      label:
        value === 'image/webp'
          ? 'WebP'
          : value === 'image/jpeg'
            ? 'JPEG'
            : t('imageCompression.pngLosslessLabel'),
      value,
    })),
);
const qualityDisabled = computed(() => outputType.value === 'image/png');
const originalClipStyle = computed<CSSProperties>(() => ({
  // 与压缩图互补裁切，保证透明图片左右互斥显示而不双层叠加。
  clipPath: `inset(0 0 0 ${String(comparisonPosition.value)}%)`,
}));
const comparisonClipStyle = computed<CSSProperties>(() => ({
  clipPath: `inset(0 ${String(100 - comparisonPosition.value)}% 0 0)`,
}));
const comparisonDividerStyle = computed<CSSProperties>(() => ({
  left: `${String(comparisonPosition.value)}%`,
}));
const originalSizeLabel = computed(() =>
  selectedFile.value === null ? '—' : formatFileSize(selectedFile.value.size),
);
const outputSizeLabel = computed(() =>
  outputResult.value === null ? '—' : formatFileSize(outputResult.value.blob.size),
);
const deltaLabel = computed(() => {
  if (selectedFile.value === null || outputResult.value === null) return '—';
  const delta = sizeDelta(selectedFile.value.size, outputResult.value.blob.size);
  if (delta === null) return '—';
  return t(delta.smaller ? 'ui.percentageSmaller' : 'ui.percentageLarger', {
    percentage: delta.percentage,
  });
});
const outputDimensionsLabel = computed(() =>
  outputResult.value === null
    ? '—'
    : `${String(outputResult.value.width)} × ${String(outputResult.value.height)}`,
);

onMounted(() => {
  window.addEventListener('paste', handlePaste);
  void detectSupportedFormats();
});

onBeforeUnmount(() => {
  disposed = true;
  if (recompressTimer !== null) window.clearTimeout(recompressTimer);
  window.removeEventListener('paste', handlePaste);
  releaseOriginalUrl();
  releaseOutputUrl();
});

let suppressAutoRecompressCount = 0;
let activeStagePointerId: number | null = null;

// 参数变化时自动防抖重压，对齐 Squoosh 实时反馈体验。
watch([outputType, qualityPercent, maxWidth, maxHeight], () => {
  if (
    suppressAutoRecompressCount > 0 ||
    selectedFile.value === null ||
    maxWidth.value === null ||
    maxHeight.value === null
  ) {
    return;
  }
  if (recompressTimer !== null) window.clearTimeout(recompressTimer);
  recompressTimer = window.setTimeout(() => {
    void runCompression();
  }, 220);
});

async function detectSupportedFormats(): Promise<void> {
  const supported = await probeCanvasFormats([...OUTPUT_IMAGE_TYPES]);
  if (disposed || supported.length === 0) return;
  supportedTypes.value = supported;
  if (!supported.includes(outputType.value)) {
    outputType.value = defaultOutputType(selectedFile.value?.type ?? 'image/png', supported);
  }
}

function openFilePicker(): void {
  fileInput.value?.click();
}

function handleFileInput(event: Event): void {
  const input = event.target;
  if (!(input instanceof HTMLInputElement) || input.files === null) return;
  const file = firstImageFile(input.files);
  if (file !== null) void selectFile(file);
  input.value = '';
}

function handlePaste(event: ClipboardEvent): void {
  if (event.clipboardData === null) return;
  const file = firstImageFile(event.clipboardData.files);
  if (file === null) return;
  event.preventDefault();
  void selectFile(file);
}

function handleDrop(event: DragEvent): void {
  const file = event.dataTransfer === null ? null : firstImageFile(event.dataTransfer.files);
  if (file !== null) void selectFile(file);
}

function handleStagePointerDown(event: PointerEvent): void {
  if (event.button !== 0 || outputUrl.value === null) return;
  activeStagePointerId = event.pointerId;
  const stage = event.currentTarget;
  if (stage instanceof HTMLElement && typeof stage.setPointerCapture === 'function') {
    try {
      stage.setPointerCapture(event.pointerId);
    } catch {
      // 合成指针或已失活指针可能抛错，继续更新对比位置即可。
    }
  }
  updateComparisonFromPointer(event);
}

function handleStagePointerMove(event: PointerEvent): void {
  if (
    activeStagePointerId === null ||
    event.pointerId !== activeStagePointerId ||
    outputUrl.value === null
  ) {
    return;
  }
  updateComparisonFromPointer(event);
}

function handleStagePointerEnd(event: PointerEvent): void {
  if (activeStagePointerId !== event.pointerId) return;
  activeStagePointerId = null;
}

function updateComparisonFromPointer(event: PointerEvent): void {
  const stage = event.currentTarget;
  if (!(stage instanceof HTMLElement)) return;
  const bounds = stage.getBoundingClientRect();
  if (bounds.width <= 0) return;
  const ratio = Math.min(1, Math.max(0, (event.clientX - bounds.left) / bounds.width));
  comparisonPosition.value = Math.round(ratio * 100);
}

function isStaleTask(sequence: number): boolean {
  return disposed || sequence !== taskSequence;
}

async function selectFile(file: File): Promise<void> {
  const validationError = validateCompressionFileMetadata(file.type, file.size);
  if (validationError !== null) {
    error.value = t(validationError);
    return;
  }

  if (recompressTimer !== null) {
    window.clearTimeout(recompressTimer);
    recompressTimer = null;
  }
  const sequence = (taskSequence += 1);
  busy.value = true;
  error.value = null;
  let suppressed = false;
  try {
    const dimensions = await inspectImage(file);
    if (isStaleTask(sequence)) return;
    const target = initialTargetDimensions(dimensions.width, dimensions.height);
    releaseOriginalUrl();
    releaseOutputUrl();
    suppressAutoRecompressCount += 1;
    suppressed = true;
    selectedFile.value = file;
    sourceDimensions.value = dimensions;
    originalUrl.value = URL.createObjectURL(file);
    outputType.value = defaultOutputType(file.type, supportedTypes.value);
    maxWidth.value = target.width;
    maxHeight.value = target.height;
    outputResult.value = null;
    // 等 Vue 微任务队列中的 flush:'pre' watch 跳过后再恢复自动重压，避免每次选图双重压缩。
    await nextTick();
  } catch (caught: unknown) {
    if (!isStaleTask(sequence)) {
      error.value = t(errorMessage(caught));
    }
    return;
  } finally {
    if (suppressed) {
      suppressAutoRecompressCount = Math.max(0, suppressAutoRecompressCount - 1);
    }
    if (!isStaleTask(sequence)) {
      busy.value = false;
    }
  }
  // nextTick 微任务期间可能已发起新的选图或组件卸载，必须复检序号再触发压缩。
  if (isStaleTask(sequence)) return;
  clearRecompressTimer();
  await runCompression();
}

function clearRecompressTimer(): void {
  if (recompressTimer !== null) {
    window.clearTimeout(recompressTimer);
    recompressTimer = null;
  }
}

async function runCompression(): Promise<void> {
  clearRecompressTimer();
  if (selectedFile.value === null || maxWidth.value === null || maxHeight.value === null) {
    message.warning(t('ui.chooseAnImageAndSetValidOutputDimensionsFirst'));
    return;
  }

  const sequence = (taskSequence += 1);
  busy.value = true;
  error.value = null;
  try {
    const result = await compressImage(selectedFile.value, {
      mimeType: outputType.value,
      qualityPercent: qualityPercent.value,
      maxWidth: maxWidth.value,
      maxHeight: maxHeight.value,
    });
    if (isStaleTask(sequence)) return;
    releaseOutputUrl();
    outputResult.value = result;
    outputUrl.value = URL.createObjectURL(result.blob);
  } catch (caught: unknown) {
    if (!isStaleTask(sequence)) {
      error.value = t(errorMessage(caught));
    }
  } finally {
    if (!isStaleTask(sequence)) {
      busy.value = false;
    }
  }
}

function downloadOutput(): void {
  if (selectedFile.value === null || outputResult.value === null) return;
  downloadBlob(
    outputResult.value.blob,
    outputFilename(selectedFile.value.name, outputResult.value.mimeType),
  );
}

function releaseOriginalUrl(): void {
  if (originalUrl.value !== null) URL.revokeObjectURL(originalUrl.value);
  originalUrl.value = null;
}

function releaseOutputUrl(): void {
  if (outputUrl.value !== null) URL.revokeObjectURL(outputUrl.value);
  outputUrl.value = null;
}
</script>

<template>
  <main class="image-compression" @dragover.prevent @drop.prevent="handleDrop">
    <header class="image-compression__header">
      <div>
        <h1>{{ t('ui.imageCompression') }}</h1>
        <p>{{ t('ui.squooshInspiredLocalProcessingAndComparisonImagesAreNeverSent') }}</p>
      </div>
      <NTag :bordered="false" size="small" type="success">
        {{ t('ui.frontendOnlyLocalProcessing') }}
      </NTag>
    </header>

    <NAlert v-if="error !== null" closable type="error" @close="error = null">
      {{ error }}
    </NAlert>
    <NAlert v-if="selectedFile?.type === 'image/gif'" type="warning">
      {{ t('ui.gifInputIsCompressedAsAStaticImageAnimationIs') }}
    </NAlert>

    <input
      ref="fileInput"
      class="image-compression__file-input"
      type="file"
      :accept="COMPRESSION_IMAGE_TYPES.join(',')"
      @change="handleFileInput"
    />

    <section class="image-compression__workspace">
      <NCard
        class="image-compression__settings"
        :title="t('ui.compressionSettings')"
        :bordered="false"
      >
        <div class="image-compression__form">
          <NButton block @click="openFilePicker">{{ t('ui.chooseImage') }}</NButton>

          <label class="image-compression__field">
            <span>{{ t('ui.outputFormat') }}</span>
            <NSelect v-model:value="outputType" :options="outputTypeOptions" />
          </label>

          <label class="image-compression__field">
            <span>
              {{
                qualityDisabled
                  ? t('imageCompression.qualityNotApplicable')
                  : `${t('ui.quality')} ${String(qualityPercent)}%`
              }}
            </span>
            <NSlider
              v-model:value="qualityPercent"
              :disabled="qualityDisabled"
              :max="100"
              :min="1"
              :step="1"
            />
          </label>

          <div class="image-compression__dimensions">
            <label class="image-compression__field">
              <span>{{ t('ui.maximumWidth') }}</span>
              <NInputNumber
                v-model:value="maxWidth"
                :max="MAX_OUTPUT_DIMENSION"
                :min="1"
                :precision="0"
              />
            </label>
            <label class="image-compression__field">
              <span>{{ t('ui.maximumHeight') }}</span>
              <NInputNumber
                v-model:value="maxHeight"
                :max="MAX_OUTPUT_DIMENSION"
                :min="1"
                :precision="0"
              />
            </label>
          </div>
          <p class="image-compression__hint">
            {{
              t('ui.fitsWithinTheseBoundsWithoutUpscalingMaximumSideIsSize', {
                size: MAX_OUTPUT_DIMENSION,
              })
            }}
          </p>

          <NButton
            block
            :disabled="selectedFile === null || maxWidth === null || maxHeight === null"
            :loading="busy"
            type="primary"
            @click="runCompression"
          >
            {{ t('ui.applyCompression') }}
          </NButton>
          <NButton block :disabled="outputResult === null" @click="downloadOutput">
            {{ t('ui.downloadCompressedImage') }}
          </NButton>
        </div>
      </NCard>

      <NCard class="image-compression__preview-card" :bordered="false">
        <NSpin :show="busy">
          <div
            v-if="originalUrl === null"
            class="image-compression__drop-zone"
            role="button"
            tabindex="0"
            @click="openFilePicker"
            @keydown.enter="openFilePicker"
            @keydown.space.prevent="openFilePicker"
          >
            <NEmpty :description="t('ui.dropClickToChooseOrPressCtrlVToPaste')" />
          </div>

          <div v-else class="image-compression__preview">
            <div
              class="image-compression__compare-stage"
              @lostpointercapture="handleStagePointerEnd"
              @pointercancel="handleStagePointerEnd"
              @pointerdown="handleStagePointerDown"
              @pointermove="handleStagePointerMove"
              @pointerup="handleStagePointerEnd"
            >
              <!-- 原图与压缩图均以 absolute inset:0 叠加，确保两者像素框严格一致不错位。 -->
              <img
                class="image-compression__layer-image"
                :src="originalUrl"
                :style="outputUrl !== null ? originalClipStyle : undefined"
                :alt="t('ui.originalImagePreview')"
                draggable="false"
              />
              <img
                v-if="outputUrl !== null"
                class="image-compression__layer-image"
                :src="outputUrl"
                :style="comparisonClipStyle"
                :alt="t('ui.compressedImagePreview')"
                draggable="false"
              />
              <span class="image-compression__label image-compression__label--original">
                {{ t('ui.original') }}
              </span>
              <span class="image-compression__label image-compression__label--output">
                {{ t('ui.compressed') }}
              </span>
              <span
                v-if="outputUrl !== null"
                class="image-compression__divider"
                :style="comparisonDividerStyle"
              >
                <span class="image-compression__divider-handle" aria-hidden="true">⇄</span>
              </span>
            </div>
            <NSlider
              v-model:value="comparisonPosition"
              :aria-label="t('imageCompression.compareSliderAria')"
              :max="100"
              :min="0"
              :step="1"
            />
          </div>
        </NSpin>
      </NCard>
    </section>

    <section class="image-compression__stats">
      <NCard :bordered="false">
        <NStatistic :label="t('ui.originalSize')" :value="originalSizeLabel" />
      </NCard>
      <NCard :bordered="false">
        <NStatistic :label="t('ui.compressedSize')" :value="outputSizeLabel" />
      </NCard>
      <NCard :bordered="false">
        <NStatistic :label="t('ui.sizeChange')" :value="deltaLabel" />
      </NCard>
      <NCard :bordered="false">
        <NStatistic :label="t('ui.outputDimensions')" :value="outputDimensionsLabel" />
      </NCard>
    </section>

    <p v-if="sourceDimensions !== null" class="image-compression__source-meta">
      {{ selectedFile?.name }} · {{ t('ui.originalDimensions') }} {{ sourceDimensions.width }} ×
      {{ sourceDimensions.height }}
    </p>
    <footer class="open-source-attribution">
      <span>{{ t('opensource.featureInspiredBy') }}</span>
      <a
        href="https://github.com/GoogleChromeLabs/squoosh"
        target="_blank"
        rel="noopener noreferrer"
      >
        Squoosh · {{ t('opensource.openOriginalProject') }}
      </a>
    </footer>
  </main>
</template>

<style scoped lang="scss">
.image-compression {
  display: flex;
  flex-direction: column;
  gap: var(--page-gap);
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: auto;
  padding: var(--page-padding);

  > * {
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
    gap: 1rem;
    grid-template-columns: minmax(17rem, 20rem) minmax(0, 1fr);
    min-height: 0;
  }

  &__settings,
  &__preview-card,
  &__stats :deep(.n-card) {
    background: var(--panel-color);
  }

  &__form,
  &__field {
    display: grid;
    gap: 0.65rem;
  }

  &__field {
    color: var(--muted-color);
    font-size: 0.875rem;
  }

  &__dimensions {
    display: grid;
    gap: 0.75rem;
    grid-template-columns: 1fr 1fr;
  }

  &__hint,
  &__source-meta {
    color: var(--muted-color);
    font-size: 0.8rem;
    margin: 0;
  }

  &__drop-zone {
    cursor: pointer;
    display: grid;
    min-height: clamp(18rem, 56vh, 34rem);
    outline: none;
    place-items: center;
  }

  &__preview {
    display: grid;
    gap: 0.85rem;
  }

  &__compare-stage {
    background: repeating-conic-gradient(var(--checker-color-a) 0 25%, var(--checker-color-b) 0 50%)
      50% / 1rem 1rem;
    border-radius: 0.5rem;
    cursor: ew-resize;
    height: clamp(18rem, 54vh, 34rem);
    overflow: hidden;
    position: relative;
    touch-action: none;
    user-select: none;
  }

  &__layer-image {
    display: block;
    height: 100%;
    inset: 0;
    object-fit: contain;
    pointer-events: none;
    position: absolute;
    width: 100%;
  }

  &__label {
    background: rgb(15 23 42 / 72%);
    border-radius: 999px;
    color: #fff;
    font-size: 0.75rem;
    padding: 0.25rem 0.55rem;
    pointer-events: none;
    position: absolute;
    top: 0.75rem;
    z-index: 2;

    &--original {
      right: 0.75rem;
    }

    &--output {
      left: 0.75rem;
    }
  }

  &__divider {
    background: #fff;
    bottom: 0;
    box-shadow: 0 0 0 1px rgb(15 23 42 / 40%);
    pointer-events: none;
    position: absolute;
    top: 0;
    transform: translateX(-1px);
    width: 2px;
    z-index: 2;
  }

  &__divider-handle {
    align-items: center;
    background: #fff;
    border: 1px solid rgb(15 23 42 / 30%);
    border-radius: 999px;
    box-shadow: 0 2px 6px rgb(15 23 42 / 30%);
    color: #0f172a;
    display: flex;
    font-size: 0.75rem;
    font-weight: 700;
    height: 1.75rem;
    justify-content: center;
    left: 50%;
    position: absolute;
    top: 50%;
    transform: translate(-50%, -50%);
    width: 1.75rem;
  }

  &__stats {
    display: grid;
    gap: 1rem;
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
}

@media (width <= 820px) {
  .image-compression {
    &__header {
      align-items: flex-start;
      flex-direction: column;
      gap: 0.75rem;
    }

    &__workspace {
      grid-template-columns: 1fr;
    }
  }
}

@media (width <= 900px) {
  .image-compression__stats {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (width <= 520px) {
  .image-compression {
    &__dimensions,
    &__stats {
      grid-template-columns: 1fr;
    }
  }
}
</style>
