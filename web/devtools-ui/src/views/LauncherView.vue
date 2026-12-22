<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { NEmpty, NInput, NList, NListItem, NTag } from 'naive-ui';

import { useI18n } from '../i18n/runtime';
import { matchLauncherQuery, type LauncherAction } from '../tools/launcher/model';

defineOptions({ name: 'LauncherView' });

const props = defineProps<{ readonly activation: number }>();
const emit = defineEmits<{
  activate: [action: LauncherAction];
  close: [];
}>();
const { t } = useI18n();
const query = ref('');
const selected = ref(0);
const input = ref<InstanceType<typeof NInput> | null>(null);
const resultsContainer = ref<HTMLElement | null>(null);
const matches = computed(() => matchLauncherQuery(query.value, (key) => t(key)));

watch(
  () => props.activation,
  () => {
    query.value = '';
    selected.value = 0;
    void nextTick(() => input.value?.focus());
  },
);
watch(query, () => {
  selected.value = 0;
});
watch(selected, (index) => {
  void nextTick(() => {
    const items = resultsContainer.value?.querySelectorAll('[role="option"]');
    const active = items?.[index];
    if (active instanceof HTMLElement) {
      active.scrollIntoView({ block: 'nearest' });
    }
  });
});

function handleKeydown(event: KeyboardEvent): void {
  // 忽略输入法组合阶段（如拼音选词）的 Enter / Esc / 方向键。
  if (event.isComposing || event.key === 'Process') {
    return;
  }
  if (event.key === 'Escape') {
    event.preventDefault();
    emit('close');
    return;
  }
  if (event.key === 'ArrowDown') {
    event.preventDefault();
    const maxIndex = Math.max(0, matches.value.length - 1);
    selected.value = Math.min(selected.value + 1, maxIndex);
    return;
  }
  if (event.key === 'ArrowUp') {
    event.preventDefault();
    selected.value = Math.max(selected.value - 1, 0);
    return;
  }
  if (event.key === 'Enter') {
    event.preventDefault();
    const match = matches.value[selected.value];
    if (match !== undefined) emit('activate', match.action);
  }
}

onMounted(() => {
  window.addEventListener('keydown', handleKeydown);
  input.value?.focus();
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', handleKeydown);
});
</script>

<template>
  <main class="launcher-view">
    <NInput
      ref="input"
      v-model:value="query"
      autofocus
      clearable
      size="large"
      :placeholder="t('ui.enterACommandSearchToolsOrPasteJsonDirectly')"
    />

    <div
      v-if="matches.length > 0"
      ref="resultsContainer"
      class="launcher-view__results"
      role="listbox"
    >
      <NList hoverable clickable>
        <NListItem
          v-for="(match, index) in matches"
          :key="match.id"
          role="option"
          :aria-selected="selected === index"
          :class="{ 'launcher-view__result--selected': selected === index }"
          @click="emit('activate', match.action)"
          @mouseenter="selected = index"
        >
          <div class="launcher-view__result">
            <div>
              <strong>{{ t(match.title) }}</strong>
              <p>{{ t(match.description) }}</p>
            </div>
            <NTag :bordered="false" size="small">{{ match.keywords[0] }}</NTag>
          </div>
        </NListItem>
      </NList>
    </div>
    <NEmpty v-else :description="t('ui.noMatchingTools')" />

    <footer>
      {{ t('ui.selectEnterOpenEscCloseDirectJsonInputIsDetected') }}
    </footer>
  </main>
</template>

<style scoped lang="scss">
.launcher-view {
  display: grid;
  gap: var(--page-gap);
  grid-template-rows: auto minmax(0, 1fr) auto;
  height: var(--app-viewport-height);
  min-height: 0;
  overflow: hidden;
  padding: var(--page-padding);
  padding-inline: max(var(--page-padding), calc((100% - 48rem) / 2));

  &__results {
    min-height: 0;
    overflow: auto;
  }

  &__result {
    align-items: center;
    display: flex;
    gap: 1rem;
    justify-content: space-between;
    width: 100%;

    p {
      color: var(--muted-color);
      font-size: 0.78rem;
      margin: 0.2rem 0 0;
    }

    &--selected {
      background: color-mix(in srgb, var(--key-color) 13%, transparent);
    }
  }

  footer {
    color: var(--muted-color);
    font-size: 0.8rem;
    text-align: center;
  }
}

@media (width <= 520px), (height <= 420px) {
  .launcher-view {
    &__result {
      p {
        display: none;
      }

      :deep(.n-tag) {
        display: none;
      }
    }

    footer {
      display: none;
    }
  }
}
</style>
