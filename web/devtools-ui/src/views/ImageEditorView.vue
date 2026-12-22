<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { NAlert, NButton, NInputNumber, NSelect, NTag, useMessage } from 'naive-ui';
import ImageEditor from 'tui-image-editor';
import 'tui-image-editor/dist/tui-image-editor.css';

import { useI18n } from '../i18n/runtime';
import { copyImageBlob } from '../ipc/clipboard';
import { toastEditorLocale, TOAST_EDITOR_THEME } from '../tools/image-editor/config';
import {
  dataUrlToBlob,
  editedImageFilename,
  normalizeExportQuality,
} from '../tools/image-editor/export';
import type { EditorExportFormat } from '../tools/image-editor/export';
import { validateCompressionFileMetadata } from '../tools/image-compression/model';
import { COMPRESSION_IMAGE_TYPES } from '../tools/image-compression/types';
import { encodeCanvas, errorMessage } from '../tools/media/canvas';
import { firstImageFile } from '../tools/media/image';
import { downloadBlob } from '../tools/media/download';

defineOptions({ name: 'ImageEditorView' });

type ImageEditorOptions = NonNullable<ConstructorParameters<typeof ImageEditor>[1]>;
type IncludeUiOptions = NonNullable<ImageEditorOptions['includeUI']> & {
  readonly locale: Readonly<Record<string, string>>;
};

const message = useMessage();
const { locale, t } = useI18n();
const editorMount = ref<HTMLDivElement | null>(null);
const fileInput = ref<HTMLInputElement | null>(null);
const imageLoaded = ref<boolean>(false);
const sourceName = ref<string>('');
const busy = ref<boolean>(false);
const error = ref<string | null>(null);
const exportFormat = ref<EditorExportFormat>('png');
const exportQuality = ref<number | null>(92);
let editor: ImageEditor | null = null;
let resizeObserver: ResizeObserver | null = null;
let loadSequence = 0;

const exportFormatOptions: { readonly label: string; readonly value: EditorExportFormat }[] = [
  { label: 'PNG', value: 'png' },
  { label: 'JPEG', value: 'jpeg' },
];

function createEditorInstance(mount: HTMLDivElement): ImageEditor {
  const includeUiOptions: IncludeUiOptions = {
    theme: TOAST_EDITOR_THEME,
    locale: toastEditorLocale(locale.value),
    menu: ['resize', 'crop', 'flip', 'rotate', 'draw', 'shape', 'icon', 'text', 'filter'],
    initMenu: 'crop',
    uiSize: { width: '100%', height: '100%' },
    menuBarPosition: 'bottom',
    usageStatistics: false,
  };
  return new ImageEditor(mount, {
    includeUI: includeUiOptions,
    cssMaxWidth: 1400,
    cssMaxHeight: 900,
    usageStatistics: false,
  });
}

onMounted(() => {
  const mount = editorMount.value;
  if (mount === null) {
    error.value = t('ui.theImageEditorContainerIsNotReady');
    return;
  }
  editor = createEditorInstance(mount);
  window.addEventListener('paste', handlePaste);
  window.addEventListener('resize', handleResize);
  if (typeof ResizeObserver !== 'undefined') {
    resizeObserver = new ResizeObserver(() => {
      handleResize();
    });
    resizeObserver.observe(mount);
  }
});

let exporting = false;
let disposed = false;

// 语言通过设置事件实时切换时，重建编辑器以同步菜单文案，并保留当前编辑画面。
watch(locale, () => {
  const mount = editorMount.value;
  if (mount === null || editor === null) return;
  const snapshotDataUrl = imageLoaded.value ? editor.toDataURL({ format: 'png' }) : null;
  // 若有并发加载在途，先复位 busy 避免旧 loadFile 退出条件不匹配导致按钮永久转圈。
  busy.value = false;
  editor.destroy();
  editor = createEditorInstance(mount);
  if (snapshotDataUrl !== null) {
    const activeEditor = editor;
    const sequence = (loadSequence += 1);
    void activeEditor
      .loadImageFromURL(snapshotDataUrl, sourceName.value || 'image.png')
      .then(async (dimensions) => {
        if (editor !== activeEditor || sequence !== loadSequence) return;
        await activeEditor.ui.resizeEditor({ imageSize: dimensions });
        if (editor !== activeEditor || sequence !== loadSequence) return;
        // 清除恢复快照产生的 LOAD_IMAGE 撤销记录，防止按一次“撤销”把整图撤白。
        activeEditor.clearUndoStack();
        activeEditor.clearRedoStack();
      })
      .catch((caught: unknown) => {
        if (editor !== activeEditor || sequence !== loadSequence) return;
        imageLoaded.value = false;
        error.value = t(errorMessage(caught));
      });
  }
});

onBeforeUnmount(() => {
  disposed = true;
  loadSequence += 1;
  window.removeEventListener('paste', handlePaste);
  window.removeEventListener('resize', handleResize);
  resizeObserver?.disconnect();
  resizeObserver = null;
  editor?.destroy();
  editor = null;
});

function openFilePicker(): void {
  fileInput.value?.click();
}

function handleFileInput(event: Event): void {
  const input = event.target;
  if (!(input instanceof HTMLInputElement) || input.files === null) return;
  const file = firstImageFile(input.files);
  if (file !== null) void loadFile(file);
  input.value = '';
}

function handlePaste(event: ClipboardEvent): void {
  if (event.clipboardData === null) return;
  const file = firstImageFile(event.clipboardData.files);
  if (file === null) return;
  event.preventDefault();
  void loadFile(file);
}

function handleDrop(event: DragEvent): void {
  const file = event.dataTransfer === null ? null : firstImageFile(event.dataTransfer.files);
  if (file !== null) void loadFile(file);
}

function handleResize(): void {
  if (editor !== null) void editor.ui.resizeEditor({});
}

async function loadFile(file: File): Promise<void> {
  const currentEditor = editor;
  if (currentEditor === null) return;
  const validationError = validateCompressionFileMetadata(file.type, file.size);
  if (validationError !== null) {
    error.value = t(validationError);
    return;
  }

  const sequence = (loadSequence += 1);
  busy.value = true;
  error.value = null;
  // 绕过 tui-image-editor@3.15.3 loadImageFromFile 上游 Bug（其误传 File 给 revokeObjectURL 导致泄漏）。
  const objectUrl = URL.createObjectURL(file);
  try {
    const dimensions = await currentEditor.loadImageFromURL(objectUrl, file.name);
    if (editor !== currentEditor || sequence !== loadSequence) return;
    await currentEditor.ui.resizeEditor({ imageSize: dimensions });
    if (editor !== currentEditor || sequence !== loadSequence) return;
    currentEditor.clearUndoStack();
    currentEditor.clearRedoStack();
    sourceName.value = file.name;
    imageLoaded.value = true;
  } catch (caught: unknown) {
    if (editor === currentEditor && sequence === loadSequence) {
      error.value = t(errorMessage(caught));
    }
  } finally {
    URL.revokeObjectURL(objectUrl);
    if (editor === currentEditor && sequence === loadSequence) {
      busy.value = false;
    }
  }
}

async function copyEditedImage(): Promise<void> {
  if (exporting || !imageLoaded.value || editor === null) return;
  exporting = true;
  try {
    const blob = dataUrlToBlob(editor.toDataURL({ format: 'png' }));
    await copyImageBlob(blob);
    if (!disposed) message.success(t('ui.pngImageCopied'));
  } catch (caught: unknown) {
    if (disposed) return;
    const raw = errorMessage(caught);
    error.value =
      raw === 'ui.thisWebviewDoesNotSupportImageClipboardAccess'
        ? t(raw)
        : t('ui.failedToCopyImageError', { error: t(raw) });
  } finally {
    exporting = false;
  }
}

/** 导出 JPEG 时为透明像素垫白，避免透明 PNG 编辑后导出变黑底。 */
async function renderJpegWithWhiteBackground(pngDataUrl: string, quality: number): Promise<Blob> {
  const image = await new Promise<HTMLImageElement>((resolve, reject) => {
    const element = new Image();
    element.onload = (): void => {
      resolve(element);
    };
    element.onerror = (): void => {
      reject(new Error('errors.imageDecodeFailed'));
    };
    element.src = pngDataUrl;
  });
  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, image.naturalWidth);
  canvas.height = Math.max(1, image.naturalHeight);
  const context = canvas.getContext('2d');
  if (context === null) throw new Error('errors.canvasUnavailable');
  context.fillStyle = '#ffffff';
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.drawImage(image, 0, 0);
  return encodeCanvas(canvas, 'image/jpeg', quality);
}

async function exportEditedImage(): Promise<void> {
  if (exporting || !imageLoaded.value || editor === null) return;
  exporting = true;
  try {
    const format = exportFormat.value;
    const quality = normalizeExportQuality(exportQuality.value ?? 92);
    const blob =
      format === 'jpeg'
        ? await renderJpegWithWhiteBackground(editor.toDataURL({ format: 'png' }), quality)
        : dataUrlToBlob(editor.toDataURL({ format: 'png' }));
    if (disposed) return;
    downloadBlob(blob, editedImageFilename(sourceName.value, format));
    message.success(t('ui.exportedFormat', { format: format === 'jpeg' ? 'JPEG' : 'PNG' }));
  } catch (caught: unknown) {
    if (!disposed) error.value = t(errorMessage(caught));
  } finally {
    exporting = false;
  }
}
</script>

<template>
  <main class="image-editor-view" @dragover.prevent @drop.prevent="handleDrop">
    <header class="image-editor-view__header">
      <div>
        <h1>{{ t('ui.imageEditor') }}</h1>
        <p>TOAST UI Image Editor · {{ t('ui.cropResizeFlipRotateDrawAddShapesAndTextAnd') }}</p>
      </div>
      <NTag :bordered="false" size="small" type="success">
        {{ t('ui.frontendOnlyTelemetryDisabled') }}
      </NTag>
    </header>

    <NAlert v-if="error !== null" closable type="error" @close="error = null">
      {{ error }}
    </NAlert>

    <input
      ref="fileInput"
      class="image-editor-view__file-input"
      type="file"
      :accept="COMPRESSION_IMAGE_TYPES.join(',')"
      @change="handleFileInput"
    />

    <section class="image-editor-view__toolbar">
      <NButton :loading="busy" @click="openFilePicker">{{ t('ui.chooseImage') }}</NButton>
      <NButton :disabled="!imageLoaded" @click="copyEditedImage">{{ t('ui.copyPng') }}</NButton>
      <NSelect
        v-model:value="exportFormat"
        class="image-editor-view__format"
        :options="exportFormatOptions"
      />
      <NInputNumber
        v-model:value="exportQuality"
        class="image-editor-view__quality"
        :disabled="exportFormat === 'png'"
        :max="100"
        :min="1"
        :precision="0"
        :placeholder="t('ui.jpegQuality')"
      />
      <NButton :disabled="!imageLoaded" type="primary" @click="exportEditedImage">
        {{ t('ui.exportImage') }}
      </NButton>
      <span v-if="imageLoaded" class="image-editor-view__filename">{{ sourceName }}</span>
    </section>

    <section class="image-editor-view__editor-shell">
      <div ref="editorMount" class="image-editor-view__mount" />
      <button
        v-if="!imageLoaded"
        class="image-editor-view__empty"
        type="button"
        @click="openFilePicker"
      >
        <strong>{{ t('ui.chooseDropOrPasteAnImageToStartEditing') }}</strong>
        <span>{{ t('ui.supportsPngJpegWebpBmpAndGifUpTo25') }}</span>
      </button>
    </section>
    <footer class="open-source-attribution">
      <span>{{ t('opensource.featureInspiredBy') }}</span>
      <a href="https://github.com/nhn/tui.image-editor" target="_blank" rel="noopener noreferrer">
        TOAST UI Image Editor · {{ t('opensource.openOriginalProject') }}
      </a>
    </footer>
  </main>
</template>

<style scoped lang="scss">
.image-editor-view {
  display: flex;
  flex-direction: column;
  gap: var(--page-gap);
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: auto;
  padding: var(--page-padding);

  > header,
  > :deep(.n-alert),
  > .image-editor-view__toolbar,
  > footer {
    flex: 0 0 auto;
  }

  &__header,
  &__toolbar {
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
      margin-top: 0.2rem;
    }
  }

  &__file-input {
    display: none;
  }

  &__toolbar {
    flex-wrap: wrap;
  }

  &__format {
    width: 7rem;
  }

  &__quality {
    width: 9rem;
  }

  &__filename {
    color: var(--muted-color);
    margin-left: auto;
    max-width: 20rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  &__editor-shell {
    border: 1px solid var(--border-color);
    border-radius: 0.65rem;
    flex: 1 1 auto;
    min-height: clamp(24rem, 62vh, 42rem);
    overflow: hidden;
    position: relative;
  }

  &__mount {
    height: 100%;
    min-height: clamp(24rem, 62vh, 42rem);
    width: 100%;

    :deep(.tui-image-editor-header) {
      display: none;
    }

    :deep(.tui-image-editor-main) {
      top: 0;
    }

    :deep(.tui-image-editor-container) {
      background-color: var(--editor-background);
      font-family: Inter, 'Noto Sans', system-ui, sans-serif;
    }

    :deep(.tui-image-editor-main),
    :deep(.tui-image-editor-main-container),
    :deep(.tui-image-editor-wrap) {
      background-color: var(--editor-background);
    }

    // 让底部主工具栏与顶部辅助工具栏跟随亮/暗主题表面色，消除亮色模式纯黑底栏的割裂。
    :deep(.tui-image-editor-controls) {
      background-color: var(--editor-surface);
      border-top: 1px solid var(--editor-border);
      overflow-x: auto;
    }

    :deep(.tui-image-editor-menu) {
      background-color: var(--editor-surface);
      max-width: 100%;
      overflow-x: auto;
      white-space: nowrap;
    }

    :deep(.tui-image-editor-help-menu.top) {
      background-color: var(--editor-surface);
      border: 1px solid var(--editor-border);
      display: flex;
      max-width: calc(100% - 1rem);
      overflow-x: auto;
      white-space: nowrap;
      width: auto;
    }
  }

  &__empty {
    align-items: center;
    background: rgb(15 23 42 / 48%);
    border: 1px dashed rgb(255 255 255 / 45%);
    border-radius: 0.75rem;
    color: #fff;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
    inset: 15% 18%;
    justify-content: center;
    position: absolute;
    z-index: 4;

    span {
      color: rgb(255 255 255 / 72%);
      font-size: 0.85rem;
    }
  }
}

@media (width <= 820px) {
  .image-editor-view {
    &__header {
      align-items: flex-start;
      flex-direction: column;
    }

    &__filename {
      margin-left: 0;
      max-width: 100%;
      width: 100%;
    }

    &__empty {
      inset: 12% 8%;
    }
  }
}

@media (width <= 560px) {
  .image-editor-view {
    &__toolbar {
      align-items: stretch;
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }

    &__format,
    &__quality {
      width: 100%;
    }

    &__filename {
      grid-column: 1 / -1;
    }

    &__mount {
      :deep(.tui-image-editor-help-menu.top .tui-image-editor-item) {
        padding: 4px;
      }
    }
  }
}

@media (height <= 620px) {
  .image-editor-view {
    &__editor-shell,
    &__mount {
      min-height: 22rem;
    }
  }
}
</style>
