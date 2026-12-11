<script setup lang="ts">
import { ref, watch } from 'vue'
import { Api } from './api.ts'
import type { SessionState } from './api.ts'
import ConsoleWorkspace from './ConsoleWorkspace.vue'
type Page = 'Routing' | 'Profiles' | 'Inspect' | 'Processing'
const props = defineProps<{ api?: Api }>()
const emit = defineEmits<{ 'session-state': [state: SessionState] }>()
// The host may supply an already trusted transport to its own local service.
const api = props.api ?? new Api()
const workspace = ref<InstanceType<typeof ConsoleWorkspace> | null>(null)
watch(() => [api.epoch, api.connected] as const, () => {
  emit('session-state', { connected: api.connected, epoch: api.epoch })
}, { immediate: true, flush: 'sync' })
defineExpose({ navigate: (page: Page) => workspace.value?.navigate(page), hasUnsavedDrafts: () => workspace.value?.hasUnsavedDrafts() ?? false })
</script>
<template>
  <ConsoleWorkspace ref="workspace" :api="api" />
</template>
