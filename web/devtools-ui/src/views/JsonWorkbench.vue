<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { NAlert, NButton, NButtonGroup, NCard, NEmpty, NInput, NTag, useMessage } from 'naive-ui';

import CodeEditor from '../components/CodeEditor.vue';
import JsonTreeNode from '../components/JsonTreeNode.vue';
import { useI18n } from '../i18n/runtime';
import { copyText } from '../ipc/clipboard';
import type { JsonValue } from '../tools/json/model';
import {
  buildJsonTree,
  countMatches,
  filterJsonTree,
  formatJson,
  minifyJson,
  parseJson,
} from '../tools/json/model';

defineOptions({ name: 'JsonWorkbench' });

const props = defineProps<{
  readonly payload: string;
}>();

const emit = defineEmits<{
  convert: [payload: string];
}>();

type OutputMode = 'formatted' | 'minified';

const message = useMessage();
const { t } = useI18n();
const search = ref<string>('');
const debouncedSearch = ref<string>('');
const outputMode = ref<OutputMode>('formatted');
const payloadVersion = ref<number>(0);
const MAX_AUTO_EXPAND_MATCHES = 200;
let searchTimer: number | null = null;

watch(search, (next) => {
  if (searchTimer !== null) window.clearTimeout(searchTimer);
  if (next.trim() === '') {
    debouncedSearch.value = '';
    return;
  }
  searchTimer = window.setTimeout(() => {
    debouncedSearch.value = next;
  }, 180);
});

onBeforeUnmount(() => {
  if (searchTimer !== null) window.clearTimeout(searchTimer);
});

// OpenTool 是 session 总线公开接口，payload 可能不是合法 JSON；
// computed 求值抛错会打断渲染，这里兜底为 null 并单独提示。
const value = computed<{ readonly data: JsonValue | null; readonly error: string | null }>(() => {
  try {
    return { data: parseJson(props.payload), error: null };
  } catch {
    return { data: null, error: 'ui.invalidJsonPayload' };
  }
});
const tree = computed(() => (value.value.data === null ? null : buildJsonTree(value.value.data)));
const filteredTree = computed(() =>
  tree.value === null ? null : filterJsonTree(tree.value, debouncedSearch.value),
);
const matchCount = computed(() =>
  tree.value === null ? 0 : countMatches(tree.value, debouncedSearch.value),
);
// 避免在 1-2 MiB 大 JSON 上搜索 `$` 等广泛命中的关键字时一次性展开数万 DOM 节点造成卡顿。
const shouldForceOpen = computed(
  () => debouncedSearch.value.trim().length > 0 && matchCount.value <= MAX_AUTO_EXPAND_MATCHES,
);
const output = computed(() => {
  const data = value.value.data;
  if (data === null) return '';
  return outputMode.value === 'formatted' ? formatJson(data) : minifyJson(data);
});

watch(
  () => props.payload,
  () => {
    payloadVersion.value += 1;
    search.value = '';
    debouncedSearch.value = '';
    outputMode.value = 'formatted';
  },
);

async function copyOutput(): Promise<void> {
  if (value.value.data === null) return;
  if (await copyText(output.value)) {
    message.success(t('ui.currentJsonCopied'));
  } else {
    message.error(t('ui.clipboardIpcIsUnavailable'));
  }
}
</script>

<template>
  <main class="workbench">
    <header class="workbench__toolbar">
      <div>
        <h1>{{ t('ui.jsonWorkbench') }}</h1>
        <p>{{ t('ui.parsedLocallyClipboardContentIsNeverUploaded') }}</p>
      </div>
      <NButtonGroup>
        <NButton
          :disabled="value.data === null"
          :type="outputMode === 'formatted' ? 'primary' : 'default'"
          @click="outputMode = 'formatted'"
        >
          {{ t('ui.format') }}
        </NButton>
        <NButton
          :disabled="value.data === null"
          :type="outputMode === 'minified' ? 'primary' : 'default'"
          @click="outputMode = 'minified'"
        >
          {{ t('ui.minify') }}
        </NButton>
        <NButton :disabled="value.data === null" type="primary" secondary @click="copyOutput">
          {{ t('ui.copy') }}
        </NButton>
        <NButton :disabled="value.data === null" secondary @click="emit('convert', output)">
          {{ t('ui.dataConversion') }}
        </NButton>
      </NButtonGroup>
    </header>

    <NAlert v-if="value.error !== null" type="error">{{ t(value.error) }}</NAlert>

    <section class="workbench__search">
      <NInput v-model:value="search" clearable :placeholder="t('ui.searchKeysPathsOrValues')" />
      <NTag v-if="search.trim().length > 0" :bordered="false" size="small">
        {{ t('ui.countMatches', { count: matchCount }) }}
      </NTag>
    </section>

    <section class="workbench__content">
      <NCard class="workbench__panel" :title="t('ui.treeView')" :bordered="false">
        <ul v-if="filteredTree !== null" class="workbench__tree">
          <JsonTreeNode
            :key="payloadVersion"
            :depth="0"
            :force-open="shouldForceOpen"
            :node="filteredTree"
          />
        </ul>
        <NEmpty v-else :description="t('ui.noMatchingJsonNodes')" />
      </NCard>

      <NCard
        class="workbench__panel workbench__panel--text"
        :title="t('ui.textPreview')"
        :bordered="false"
      >
        <CodeEditor :model-value="output" language="json" readonly />
      </NCard>
    </section>
  </main>
</template>

<style scoped lang="scss">
.workbench {
  display: flex;
  flex-direction: column;
  gap: var(--page-gap);
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: auto;
  padding: var(--page-padding);

  &__toolbar,
  &__search {
    align-items: center;
    display: flex;
    flex-wrap: wrap;
    gap: 1rem;
    justify-content: space-between;
  }

  &__toolbar {
    h1,
    p {
      margin: 0;
    }

    p {
      color: var(--muted-color);
      margin-top: 0.25rem;
    }
  }

  &__toolbar :deep(.n-button-group) {
    max-width: 100%;
    overflow-x: auto;
  }

  &__search {
    :deep(.n-input) {
      flex: 1 1 20rem;
      max-width: 38rem;
      min-width: 12rem;
    }
  }

  &__content {
    display: grid;
    flex: 1 1 0;
    gap: 1rem;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    min-height: 0;
  }

  &__panel {
    background: var(--panel-color);
    min-height: clamp(18rem, 58vh, 34rem);

    :deep(.n-card-content) {
      overflow: auto;
    }
  }

  &__panel--text {
    :deep(.n-card-content) {
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }

    :deep(.code-editor) {
      flex: 1 1 auto;
    }
  }

  &__tree {
    margin: 0;
    padding: 0;
  }
}

@media (width <= 920px) {
  .workbench {
    &__toolbar {
      align-items: flex-start;
      flex-direction: column;

      :deep(.n-button-group) {
        width: 100%;
      }
    }

    &__content {
      grid-template-columns: 1fr;
    }
  }
}

@media (height <= 620px) and (width > 920px) {
  .workbench__panel {
    min-height: 17rem;
  }
}
</style>
