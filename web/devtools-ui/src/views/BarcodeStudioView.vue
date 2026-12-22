<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import { toCanvas } from '@bwip-js/browser';
import {
  NAlert,
  NButton,
  NCard,
  NCode,
  NEmpty,
  NInputNumber,
  NSelect,
  NSpace,
  NSpin,
  NTabPane,
  NTabs,
  NTag,
  useMessage,
} from 'naive-ui';

import CodeEditor from '../components/CodeEditor.vue';
import { postRequest } from '../ipc/bridge';
import { copyImageBlob, copyText } from '../ipc/clipboard';
import { useI18n } from '../i18n/runtime';
import { executeBarcode } from '../ipc/native-media';
import {
  buildBarcodeOptions,
  MAX_LINEAR_BARCODE_LENGTH,
  MAX_QRCODE_BYTES,
} from '../tools/media/barcode-generator';
import { encodeCanvas, errorMessage } from '../tools/media/canvas';
import {
  firstImageFile,
  prepareImage,
  SUPPORTED_IMAGE_TYPES,
  validateImageMetadata,
} from '../tools/media/image';
import { downloadBlob } from '../tools/media/download';
import type {
  BarcodeCapability,
  BarcodeFormat,
  BarcodeRecognitionResult,
  PreparedImage,
} from '../tools/media/types';

defineOptions({ name: 'BarcodeStudioView' });

const props = defineProps<{
  readonly capability: BarcodeCapability;
}>();

type TabName = 'generate' | 'recognize';

const message = useMessage();
const { t } = useI18n();
const activeTab = ref<TabName>('recognize');
const fileInput = ref<HTMLInputElement | null>(null);
const selectedImage = ref<PreparedImage | null>(null);
const previewUrl = ref<string | null>(null);
const recognitionResult = ref<BarcodeRecognitionResult | null>(null);
const recognitionBusy = ref<boolean>(false);
const recognitionError = ref<string | null>(null);
const canvas = ref<HTMLCanvasElement | null>(null);
const generationFormat = ref<BarcodeFormat>('qrcode');
const generatedFormat = ref<BarcodeFormat>('qrcode');
const generationText = ref<string>('https://example.com');
const generationScale = ref<number | null>(4);
const generationError = ref<string | null>(null);
const generated = ref<boolean>(false);

let disposed = false;
let selectSequence = 0;

const formatOptions = computed<{ readonly label: string; readonly value: BarcodeFormat }[]>(() => [
  { label: t('ui.qrCode'), value: 'qrcode' },
  { label: 'Code 128', value: 'code128' },
  { label: 'Code 39', value: 'code39' },
  { label: 'EAN-13', value: 'ean13' },
]);

onMounted(() => {
  window.addEventListener('paste', handlePaste);
});
onBeforeUnmount(() => {
  disposed = true;
  selectSequence += 1;
  window.removeEventListener('paste', handlePaste);
  releasePreview();
});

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
  if (activeTab.value !== 'recognize' || event.clipboardData === null) return;
  const file = firstImageFile(event.clipboardData.files);
  if (file === null) return;
  event.preventDefault();
  void selectFile(file);
}

function handleDrop(event: DragEvent): void {
  if (activeTab.value !== 'recognize') return;
  const file = event.dataTransfer === null ? null : firstImageFile(event.dataTransfer.files);
  if (file !== null) void selectFile(file);
}

async function selectFile(file: File): Promise<void> {
  // 先同步校验元信息，避免非法文件抢占序列号取消正在进行的合法图片识别。
  const validationError = validateImageMetadata(file.type, file.size);
  if (validationError !== null) {
    recognitionError.value = t(validationError);
    return;
  }
  const sequence = (selectSequence += 1);
  recognitionBusy.value = true;
  recognitionError.value = null;
  try {
    const prepared = await prepareImage(file);
    if (disposed || sequence !== selectSequence) return;
    releasePreview();
    previewUrl.value = URL.createObjectURL(file);
    selectedImage.value = prepared;
    recognitionResult.value = null;
    if (props.capability.available) await recognize(sequence);
  } catch (caught: unknown) {
    if (!disposed && sequence === selectSequence) {
      recognitionError.value = t(errorMessage(caught));
    }
  } finally {
    if (!disposed && sequence === selectSequence) {
      recognitionBusy.value = false;
    }
  }
}

async function recognize(existingSequence?: number): Promise<void> {
  if (selectedImage.value === null) {
    message.warning(t('ui.chooseOrPasteAnImageFirst'));
    return;
  }
  if (!props.capability.available) {
    message.error(t('ui.zbarBarcodeRecognitionIsUnavailableOnThisSystem'));
    return;
  }
  if (existingSequence === undefined && recognitionBusy.value) {
    return;
  }
  const sequence = existingSequence ?? (selectSequence += 1);
  recognitionBusy.value = true;
  recognitionError.value = null;
  try {
    const result = await executeBarcode({
      ...selectedImage.value,
      operation: 'barcode',
      options: {},
    });
    if (!disposed && sequence === selectSequence) recognitionResult.value = result;
  } catch (caught: unknown) {
    if (!disposed && sequence === selectSequence) {
      recognitionError.value = t(errorMessage(caught));
    }
  } finally {
    if (!disposed && sequence === selectSequence) recognitionBusy.value = false;
  }
}

function isHttpUrl(value: string): boolean {
  try {
    const parsed = new URL(value.trim());
    return parsed.protocol === 'http:' || parsed.protocol === 'https:';
  } catch {
    return false;
  }
}

function openCodeLink(url: string): void {
  const trimmed = url.trim();
  if (!isHttpUrl(trimmed)) return;
  if (!postRequest({ type: 'openExternal', url: trimmed })) {
    window.open(trimmed, '_blank', 'noopener,noreferrer');
  }
}

async function copyCode(data: string): Promise<void> {
  if (await copyText(data)) {
    message.success(t('ui.recognizedContentCopied'));
  } else {
    message.error(t('ui.clipboardIpcIsUnavailable'));
  }
}

function clearCanvas(): void {
  const element = canvas.value;
  if (element === null) return;
  const context = element.getContext('2d');
  if (context !== null) {
    context.clearRect(0, 0, element.width, element.height);
  }
}

async function generate(): Promise<void> {
  generationError.value = null;
  generated.value = false;
  await nextTick();
  if (canvas.value === null) {
    generationError.value = t('ui.theCanvasIsNotReady');
    return;
  }
  try {
    const options = buildBarcodeOptions({
      format: generationFormat.value,
      text: generationText.value,
      scale: generationScale.value ?? 4,
    });
    toCanvas(canvas.value, options);
    generatedFormat.value = generationFormat.value;
    generated.value = true;
  } catch (caught: unknown) {
    clearCanvas();
    const raw = errorMessage(caught);
    const max = generationFormat.value === 'qrcode' ? MAX_QRCODE_BYTES : MAX_LINEAR_BARCODE_LENGTH;
    generationError.value = raw === 'barcode.errors.textTooLong' ? t(raw, { max }) : t(raw);
  }
}

async function copyPng(): Promise<void> {
  if (canvas.value === null || !generated.value) return;
  try {
    const blob = await encodeCanvas(canvas.value, 'image/png');
    await copyImageBlob(blob);
    message.success(t('barcode.messages.pngCopied'));
  } catch (caught: unknown) {
    generationError.value = t(errorMessage(caught));
  }
}

function savePng(): void {
  if (canvas.value === null || !generated.value) return;
  canvas.value.toBlob((blob) => {
    if (blob === null) {
      generationError.value = t('ui.unableToExportPng');
      return;
    }
    downloadBlob(blob, `${generatedFormat.value}.png`);
  }, 'image/png');
}

function releasePreview(): void {
  if (previewUrl.value !== null) URL.revokeObjectURL(previewUrl.value);
  previewUrl.value = null;
}
</script>

<template>
  <main class="barcode-studio" @dragover.prevent @drop.prevent="handleDrop">
    <header class="barcode-studio__header">
      <div>
        <h1>{{ t('ui.barcodeAndQrCode') }}</h1>
        <p>{{ t('ui.recognitionUsesLocalZbarGenerationRunsEntirelyInTheWebview') }}</p>
      </div>
      <NTag :bordered="false" size="small">
        {{ capability.version ?? t('ui.zbarIsNotInstalled') }}
      </NTag>
    </header>

    <!-- display-directive="show" 保留生成 Tab 的 canvas 内容，避免切 Tab 后画面变空并导出空白 PNG。 -->
    <NTabs v-model:value="activeTab" animated display-directive="show" type="line">
      <NTabPane name="recognize" :tab="t('ui.recognize2')">
        <section class="barcode-studio__section">
          <NAlert v-if="!capability.available" type="warning">
            {{ t('barcode.missingHint') }}
          </NAlert>
          <NAlert
            v-if="recognitionError !== null"
            closable
            type="error"
            @close="recognitionError = null"
          >
            {{ recognitionError }}
          </NAlert>
          <input
            ref="fileInput"
            class="barcode-studio__file-input"
            type="file"
            :accept="SUPPORTED_IMAGE_TYPES.join(',')"
            @change="handleFileInput"
          />
          <div class="barcode-studio__actions">
            <NButton @click="openFilePicker">{{ t('ui.chooseImage') }}</NButton>
            <NButton
              :disabled="selectedImage === null || !capability.available"
              :loading="recognitionBusy"
              type="primary"
              @click="() => recognize()"
            >
              {{ t('ui.recognizeCode') }}
            </NButton>
          </div>
          <section class="barcode-studio__recognition-grid">
            <NCard class="barcode-studio__panel" :title="t('ui.imagePreview')" :bordered="false">
              <NSpin :show="recognitionBusy">
                <div class="barcode-studio__drop-zone" @click="openFilePicker">
                  <img
                    v-if="previewUrl !== null"
                    :src="previewUrl"
                    :alt="t('ui.imageToRecognize')"
                  />
                  <NEmpty v-else :description="t('ui.dropAnImageOrPressCtrlVToPaste')" />
                </div>
              </NSpin>
            </NCard>
            <NCard
              class="barcode-studio__panel"
              :title="t('ui.recognitionResult')"
              :bordered="false"
            >
              <div
                v-if="recognitionResult !== null && recognitionResult.codes.length > 0"
                class="barcode-studio__codes"
              >
                <article
                  v-for="(code, index) in recognitionResult.codes"
                  :key="`${String(index)}-${code.codeType}-${code.data}`"
                  class="barcode-studio__code"
                >
                  <div class="barcode-studio__code-header">
                    <NTag size="small">{{ code.codeType }}</NTag>
                    <NSpace size="small">
                      <NButton
                        v-if="isHttpUrl(code.data)"
                        size="small"
                        secondary
                        @click="openCodeLink(code.data)"
                      >
                        {{ t('barcode.actions.openLink') }}
                      </NButton>
                      <NButton size="small" @click="copyCode(code.data)">{{
                        t('ui.copy')
                      }}</NButton>
                    </NSpace>
                  </div>
                  <NCode :code="code.data" word-wrap />
                </article>
              </div>
              <NEmpty
                v-else
                :description="
                  recognitionResult === null
                    ? t('ui.waitingForRecognition')
                    : t('ui.noBarcodeOrQrCodeFound')
                "
              />
            </NCard>
          </section>
        </section>
      </NTabPane>

      <NTabPane name="generate" :tab="t('ui.generate')">
        <section class="barcode-studio__section">
          <NAlert
            v-if="generationError !== null"
            closable
            type="error"
            @close="generationError = null"
          >
            {{ generationError }}
          </NAlert>
          <section class="barcode-studio__generate-grid">
            <NCard class="barcode-studio__panel" :bordered="false">
              <div class="barcode-studio__generator-form">
                <label class="barcode-studio__field">
                  <span>{{ t('ui.outputFormat') }}</span>
                  <NSelect v-model:value="generationFormat" :options="formatOptions" />
                </label>
                <CodeEditor
                  v-model="generationText"
                  max-height="14rem"
                  min-height="6rem"
                  :placeholder="t('ui.enterTextOrDigitsToEncode')"
                />
                <label class="barcode-studio__field">
                  <span>{{ t('barcode.fields.scaleLabel') }}</span>
                  <NInputNumber v-model:value="generationScale" :max="8" :min="1" :precision="0" />
                </label>
                <div class="barcode-studio__actions">
                  <NButton type="primary" @click="generate">{{ t('ui.generate') }}</NButton>
                  <NButton :disabled="!generated" @click="copyPng">
                    {{ t('barcode.actions.copyPng') }}
                  </NButton>
                  <NButton :disabled="!generated" @click="savePng">{{ t('ui.savePng') }}</NButton>
                </div>
              </div>
            </NCard>
            <NCard
              class="barcode-studio__panel"
              :title="t('ui.generatedPreview')"
              :bordered="false"
            >
              <div class="barcode-studio__canvas-wrap">
                <canvas v-show="generated" ref="canvas" />
                <NEmpty v-if="!generated" :description="t('ui.setTheContentAndClickGenerate')" />
              </div>
            </NCard>
          </section>
        </section>
      </NTabPane>
    </NTabs>
  </main>
</template>

<style scoped lang="scss">
.barcode-studio {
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

  &__header,
  &__actions,
  &__code-header {
    align-items: center;
    display: flex;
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

  &__section {
    display: grid;
    gap: 1rem;
  }

  &__actions,
  &__code-header {
    flex-wrap: wrap;
  }

  &__file-input {
    display: none;
  }

  &__recognition-grid,
  &__generate-grid {
    display: grid;
    gap: 1rem;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    min-height: 0;
  }

  &__panel {
    background: var(--panel-color);
  }

  &__drop-zone {
    cursor: pointer;
    display: grid;
    min-height: clamp(18rem, 54vh, 30rem);
    place-items: center;

    img {
      display: block;
      max-height: 62vh;
      max-width: 100%;
    }
  }

  &__codes {
    display: grid;
    gap: 0.75rem;
  }

  &__code {
    border: 1px solid var(--border-color);
    border-radius: 0.5rem;
    display: grid;
    gap: 0.75rem;
    padding: 0.75rem;
  }

  &__code-header {
    justify-content: space-between;
  }

  &__generator-form,
  &__field {
    display: grid;
    gap: 0.65rem;
  }

  &__field {
    color: var(--muted-color);
    font-size: 0.85rem;
  }

  &__canvas-wrap {
    display: grid;
    min-height: clamp(16rem, 48vh, 26rem);
    overflow: auto;
    place-items: center;

    canvas {
      max-width: 100%;
    }
  }
}

@media (width <= 900px) {
  .barcode-studio {
    &__header {
      align-items: flex-start;
      flex-direction: column;
    }

    &__recognition-grid,
    &__generate-grid {
      grid-template-columns: 1fr;
    }
  }
}
</style>
