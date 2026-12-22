<script setup lang="ts">
import type { CSSProperties } from 'vue';
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import {
  NAlert,
  NButton,
  NCard,
  NEmpty,
  NInputNumber,
  NSelect,
  NSpin,
  NSwitch,
  NTag,
  useMessage,
} from 'naive-ui';

import CodeEditor from '../components/CodeEditor.vue';
import { copyText as writeClipboardText } from '../ipc/clipboard';
import { useI18n } from '../i18n/runtime';
import { executeOcr } from '../ipc/native-media';
import { errorMessage } from '../tools/media/canvas';
import {
  firstImageFile,
  prepareImage,
  SUPPORTED_IMAGE_TYPES,
  validateImageMetadata,
} from '../tools/media/image';
import type { OcrCapability, OcrResult, OcrWord, PreparedImage } from '../tools/media/types';

defineOptions({ name: 'OcrView' });

const props = defineProps<{
  readonly capability: OcrCapability;
}>();

const message = useMessage();
const { t } = useI18n();
const fileInput = ref<HTMLInputElement | null>(null);
const previewImage = ref<HTMLImageElement | null>(null);
const selectedImage = ref<PreparedImage | null>(null);
const previewUrl = ref<string | null>(null);
const imageWidth = ref<number>(0);
const imageHeight = ref<number>(0);
const renderedWidth = ref<number>(0);
const renderedHeight = ref<number>(0);
const language = ref<string | null>(defaultLanguage(props.capability.languages));
const pageSegmentationMode = ref<number | null>(3);
const minimumConfidence = ref<number | null>(40);
const showBoxes = ref<boolean>(true);
const busy = ref<boolean>(false);
const error = ref<string | null>(null);
const result = ref<OcrResult | null>(null);

let disposed = false;
let requestSequence = 0;
let imageResizeObserver: ResizeObserver | null = null;

const languageOptions = computed(() => {
  const options = props.capability.languages
    .filter((item) => item !== 'osd')
    .map((value) => ({ label: languageLabel(value), value }));
  if (
    props.capability.languages.includes('eng') &&
    props.capability.languages.includes('chi_sim')
  ) {
    options.unshift({ label: t('ui.simplifiedChineseEnglish'), value: 'chi_sim+eng' });
  }
  return options;
});
const psmOptions = computed(() => [
  { label: t('ui.automaticPageSegmentation'), value: 3 },
  { label: t('ui.singleTextColumn'), value: 4 },
  { label: t('ui.uniformTextBlock'), value: 6 },
  { label: t('ui.sparseText'), value: 11 },
  { label: t('ui.sparseTextWithOrientation'), value: 12 },
  { label: t('ui.singleTextLine'), value: 13 },
]);
const versionLabel = computed(() => props.capability.version ?? t('ui.tesseractIsNotInstalled'));
const overlayStyle = computed<CSSProperties>(() =>
  renderedWidth.value > 0 && renderedHeight.value > 0
    ? {
        width: `${String(renderedWidth.value)}px`,
        height: `${String(renderedHeight.value)}px`,
      }
    : {},
);

onMounted(() => {
  window.addEventListener('paste', handlePaste);
});

onBeforeUnmount(() => {
  disposed = true;
  requestSequence += 1;
  imageResizeObserver?.disconnect();
  imageResizeObserver = null;
  window.removeEventListener('paste', handlePaste);
  releasePreview();
});

function defaultLanguage(languages: readonly string[]): string | null {
  if (languages.includes('eng') && languages.includes('chi_sim')) return 'chi_sim+eng';
  if (languages.includes('chi_sim')) return 'chi_sim';
  if (languages.includes('eng')) return 'eng';
  return languages.find((item) => item !== 'osd') ?? null;
}

function languageLabel(value: string): string {
  if (value === 'chi_sim') return t('ui.simplifiedChinese');
  if (value === 'eng') return t('ui.english2');
  return value;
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

async function selectFile(file: File): Promise<void> {
  // 先同步校验元信息，避免非法文件抢占序列号取消正在进行的合法图片识别。
  const validationError = validateImageMetadata(file.type, file.size);
  if (validationError !== null) {
    error.value = t(validationError);
    return;
  }
  const sequence = (requestSequence += 1);
  busy.value = true;
  error.value = null;
  try {
    const prepared = await prepareImage(file);
    if (disposed || sequence !== requestSequence) return;
    releasePreview();
    previewUrl.value = URL.createObjectURL(file);
    selectedImage.value = prepared;
    result.value = null;
    imageWidth.value = 0;
    imageHeight.value = 0;
    renderedWidth.value = 0;
    renderedHeight.value = 0;
    // 对齐 tools-console 与 BarcodeStudioView：选图/粘贴后自动识别。
    if (props.capability.available) {
      await recognize(sequence);
    }
  } catch (caught: unknown) {
    if (!disposed && sequence === requestSequence) {
      error.value = t(errorMessage(caught));
    }
  } finally {
    if (!disposed && sequence === requestSequence) {
      busy.value = false;
    }
  }
}

async function recognize(existingSequence?: number): Promise<void> {
  if (selectedImage.value === null) {
    message.warning(t('ui.chooseOrPasteAnImageFirst'));
    return;
  }
  if (!props.capability.available) {
    message.error(t('ui.tesseractOcrIsUnavailableOnThisSystem'));
    return;
  }
  if (existingSequence === undefined && busy.value) {
    return;
  }
  const sequence = existingSequence ?? (requestSequence += 1);
  busy.value = true;
  error.value = null;
  try {
    const output = await executeOcr({
      ...selectedImage.value,
      operation: 'ocr',
      options: {
        language: language.value ?? 'eng',
        pageSegmentationMode: pageSegmentationMode.value ?? 3,
        minimumConfidence: minimumConfidence.value ?? 0,
      },
    });
    if (!disposed && sequence === requestSequence) {
      result.value = output;
    }
  } catch (caught: unknown) {
    if (!disposed && sequence === requestSequence) {
      error.value = t(errorMessage(caught));
    }
  } finally {
    if (!disposed && sequence === requestSequence) {
      busy.value = false;
    }
  }
}

function syncImageMetrics(): void {
  const image = previewImage.value;
  if (image === null) return;
  imageWidth.value = image.naturalWidth;
  imageHeight.value = image.naturalHeight;
  renderedWidth.value = image.clientWidth;
  renderedHeight.value = image.clientHeight;
}

function updateImageDimensions(): void {
  syncImageMetrics();
  const image = previewImage.value;
  if (image === null || typeof ResizeObserver === 'undefined') return;
  imageResizeObserver?.disconnect();
  imageResizeObserver = new ResizeObserver(() => {
    syncImageMetrics();
  });
  imageResizeObserver.observe(image);
}

function wordStyle(word: OcrWord): CSSProperties {
  if (imageWidth.value <= 0 || imageHeight.value <= 0) return {};
  return {
    height: `${String((word.height / imageHeight.value) * 100)}%`,
    left: `${String((word.left / imageWidth.value) * 100)}%`,
    top: `${String((word.top / imageHeight.value) * 100)}%`,
    width: `${String((word.width / imageWidth.value) * 100)}%`,
  };
}

async function copyWord(text: string): Promise<void> {
  if (text === '') return;
  if (await writeClipboardText(text)) {
    message.success(t('ocr.messages.wordCopied'));
  } else {
    message.error(t('ui.clipboardIpcIsUnavailable'));
  }
}

async function copyAllText(): Promise<void> {
  if (result.value === null || result.value.fullText === '') return;
  if (await writeClipboardText(result.value.fullText)) {
    message.success(t('ui.recognizedTextCopied'));
  } else {
    message.error(t('ui.clipboardIpcIsUnavailable'));
  }
}

function releasePreview(): void {
  if (previewUrl.value !== null) URL.revokeObjectURL(previewUrl.value);
  previewUrl.value = null;
}
</script>

<template>
  <main class="media-view" @dragover.prevent @drop.prevent="handleDrop">
    <header class="media-view__header">
      <div>
        <h1>{{ t('ui.ocrTextRecognition') }}</h1>
        <p>{{ t('ui.imagesStayOnThisMachineAndAreProcessedByTesseract') }}</p>
      </div>
      <NTag :bordered="false" size="small">{{ versionLabel }}</NTag>
    </header>

    <NAlert v-if="!capability.available" type="warning">
      {{ t('ocr.missingHint') }}
    </NAlert>
    <NAlert v-if="error !== null" closable type="error" @close="error = null">
      {{ error }}
    </NAlert>

    <section class="media-view__toolbar">
      <input
        ref="fileInput"
        class="media-view__file-input"
        type="file"
        :accept="SUPPORTED_IMAGE_TYPES.join(',')"
        @change="handleFileInput"
      />
      <NButton @click="openFilePicker">{{ t('ui.chooseImage') }}</NButton>
      <NSelect
        v-model:value="language"
        :options="languageOptions"
        :placeholder="t('ui.recognitionLanguage')"
      />
      <NSelect v-model:value="pageSegmentationMode" :options="psmOptions" />
      <label class="media-view__labeled-field">
        <span>{{ t('ui.minimumConfidence') }}</span>
        <NInputNumber v-model:value="minimumConfidence" :max="100" :min="0" />
      </label>
      <label class="media-view__switch-field">
        <span>{{ t('ocr.fields.showBoxes') }}</span>
        <NSwitch v-model:value="showBoxes" size="small" />
      </label>
      <NButton
        :disabled="selectedImage === null || !capability.available"
        :loading="busy"
        type="primary"
        @click="() => recognize()"
      >
        {{ t('ui.recognize') }}
      </NButton>
    </section>

    <section class="media-view__panels">
      <NCard class="media-view__panel" :title="t('ui.imagePreview')" :bordered="false">
        <NSpin :show="busy">
          <div class="media-view__drop-zone" @click="openFilePicker">
            <div v-if="previewUrl !== null" class="media-view__image-wrap">
              <img
                ref="previewImage"
                :src="previewUrl"
                :alt="t('ui.imageToRecognize2')"
                @load="updateImageDimensions"
              />
              <div
                v-if="
                  showBoxes &&
                  imageWidth > 0 &&
                  imageHeight > 0 &&
                  renderedWidth > 0 &&
                  renderedHeight > 0
                "
                class="media-view__overlay"
                :style="overlayStyle"
              >
                <button
                  v-for="(word, index) in result?.words ?? []"
                  :key="`${String(index)}-${word.text}`"
                  class="media-view__word-box"
                  type="button"
                  :style="wordStyle(word)"
                  :title="`${word.text} · ${word.confidence.toFixed(1)}%`"
                  @click.stop="copyWord(word.text)"
                />
              </div>
            </div>
            <NEmpty v-else :description="t('ui.dropAnImageOrPressCtrlVToPaste')" />
          </div>
        </NSpin>
      </NCard>

      <NCard class="media-view__panel" :bordered="false">
        <template #header>
          <div class="media-view__result-header">
            <strong>{{ t('ui.recognitionResult') }}</strong>
            <NTag v-if="result !== null" :bordered="false" size="small">
              {{
                t('ui.countWordsConfidenceAverage', {
                  count: result.words.length,
                  confidence: result.averageConfidence.toFixed(1),
                })
              }}
            </NTag>
            <NButton
              :disabled="result?.fullText === undefined || result.fullText === ''"
              @click="copyAllText"
            >
              {{ t('ui.copy') }}
            </NButton>
          </div>
        </template>
        <CodeEditor
          :model-value="result?.fullText ?? ''"
          class="media-view__output"
          min-height="clamp(18rem, 56vh, 31rem)"
          :placeholder="t('ui.recognizedTextAppearsHere')"
          readonly
        />
      </NCard>
    </section>
  </main>
</template>

<style scoped lang="scss">
.media-view {
  display: flex;
  flex-direction: column;
  gap: var(--page-gap);
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: auto;
  padding: var(--page-padding);

  &__header,
  &__toolbar,
  &__result-header {
    align-items: center;
    display: flex;
    flex-shrink: 0;
    gap: 0.75rem;
  }

  &__header {
    flex-wrap: wrap;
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

  &__toolbar {
    align-items: center;
    display: flex;
    flex-wrap: wrap;
    gap: 0.65rem;

    :deep(.n-select) {
      flex: 1 1 11rem;
      min-width: 10rem;
    }
  }

  &__labeled-field {
    align-items: center;
    color: var(--muted-color);
    display: inline-flex;
    font-size: 0.82rem;
    gap: 0.4rem;
    white-space: nowrap;

    :deep(.n-input-number) {
      width: 6.5rem;
    }
  }

  &__switch-field {
    align-items: center;
    color: var(--muted-color);
    display: inline-flex;
    font-size: 0.82rem;
    gap: 0.4rem;
    white-space: nowrap;
  }

  &__file-input {
    display: none;
  }

  &__panels {
    display: grid;
    flex: 1 1 auto;
    gap: 1rem;
    grid-template-columns: minmax(0, 1.1fr) minmax(0, 0.9fr);
    grid-template-rows: minmax(clamp(18rem, 56vh, 31rem), 1fr);
    min-height: 0;
  }

  &__panel {
    background: var(--panel-color);
    display: flex;
    flex-direction: column;
    min-width: 0;

    :deep(.n-card-content) {
      display: flex;
      flex: 1 1 auto;
      flex-direction: column;
      min-height: 0;
    }

    :deep(.n-spin-container),
    :deep(.n-spin-content) {
      display: flex;
      flex: 1 1 auto;
      flex-direction: column;
      min-height: 0;
    }
  }

  &__drop-zone {
    cursor: pointer;
    display: grid;
    flex: 1 1 auto;
    min-height: clamp(18rem, 56vh, 31rem);
    place-items: center;
  }

  &__image-wrap {
    justify-self: center;
    max-height: 66vh;
    max-width: 100%;
    position: relative;

    img {
      display: block;
      max-height: 66vh;
      max-width: 100%;
    }
  }

  &__overlay {
    left: 0;
    pointer-events: none;
    position: absolute;
    top: 0;
  }

  &__word-box {
    background: rgb(37 99 235 / 8%);
    border: 1px solid rgb(37 99 235 / 80%);
    cursor: pointer;
    padding: 0;
    pointer-events: auto;
    position: absolute;

    &:hover,
    &:focus-visible {
      background: rgb(37 99 235 / 22%);
      outline: none;
    }
  }

  &__result-header {
    flex-wrap: wrap;
    justify-content: space-between;
  }

  &__output {
    flex: 1 1 auto;
  }
}

@media (width <= 920px) {
  .media-view {
    &__panels {
      grid-template-columns: 1fr;
      grid-template-rows: none;
    }
  }
}

@media (width <= 600px) {
  .media-view {
    &__header {
      align-items: flex-start;
      flex-direction: column;
    }

    &__toolbar {
      align-items: stretch;
      flex-direction: column;

      :deep(.n-select) {
        width: 100%;
      }
    }
  }
}
</style>
