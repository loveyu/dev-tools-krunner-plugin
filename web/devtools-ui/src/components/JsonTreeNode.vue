<script setup lang="ts">
import { computed, ref, watch } from 'vue';

import type { JsonTreeNode } from '../tools/json/model';

defineOptions({ name: 'JsonTreeNode' });

const DEFAULT_EXPAND_DEPTH = 2;

const props = withDefaults(
  defineProps<{
    readonly node: JsonTreeNode;
    readonly depth?: number;
    readonly forceOpen?: boolean;
  }>(),
  {
    depth: 0,
    forceOpen: false,
  },
);

const isBranch = computed<boolean>(() => props.node.type !== 'primitive');
const expanded = ref<boolean>(props.forceOpen || props.depth < DEFAULT_EXPAND_DEPTH);

watch(
  () => props.forceOpen,
  (force) => {
    if (force) {
      expanded.value = true;
    } else {
      expanded.value = props.depth < DEFAULT_EXPAND_DEPTH;
    }
  },
);

function handleToggle(event: Event): void {
  const details = event.currentTarget;
  if (details instanceof HTMLDetailsElement) {
    expanded.value = details.open;
  }
}
</script>

<template>
  <li class="json-node">
    <details v-if="isBranch" class="json-node__branch" :open="expanded" @toggle="handleToggle">
      <summary>
        <span class="json-node__key">{{ node.key }}</span>
        <span class="json-node__preview">{{ node.preview }}</span>
      </summary>
      <!-- 懒渲染子节点，避免 1-2 MiB 大 JSON 一次性挂载数万个 DOM 节点造成卡顿。 -->
      <ul v-if="expanded" class="json-node__children">
        <JsonTreeNode
          v-for="child in node.children"
          :key="child.id"
          :depth="depth + 1"
          :force-open="forceOpen"
          :node="child"
        />
      </ul>
    </details>
    <div v-else class="json-node__leaf">
      <span class="json-node__key">{{ node.key }}</span>
      <span class="json-node__separator">:</span>
      <span class="json-node__value">{{ node.preview }}</span>
    </div>
  </li>
</template>

<style scoped lang="scss">
.json-node {
  font-family: var(--font-code);
  line-height: 1.8;
  list-style: none;

  &__branch > summary {
    cursor: pointer;
    user-select: none;
  }

  &__children {
    border-left: 1px solid var(--border-color);
    margin: 0 0 0 0.45rem;
    padding-left: 1rem;
  }

  &__key {
    color: var(--key-color);
    font-weight: 650;
  }

  &__preview,
  &__separator {
    color: var(--muted-color);
    margin-left: 0.45rem;
  }

  &__value {
    color: var(--value-color);
    margin-left: 0.45rem;
    overflow-wrap: anywhere;
  }
}
</style>
