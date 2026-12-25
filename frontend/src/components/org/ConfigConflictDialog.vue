<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import PxButton from '@/components/ui/PxButton.vue'
import PxDialog from '@/components/ui/PxDialog.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import type { OrgConfig } from '@/lib/org-api'

const props = defineProps<{
  baseVersion: number
  currentVersion: number
  draft: string
  latest: OrgConfig | null
  loading: boolean
  loadError: boolean
  showComparison: boolean
}>()

const emit = defineEmits<{
  review: []
  reload: []
}>()

const open = defineModel<boolean>('open', { default: false })
const { t } = useI18n()

const latestText = computed(() =>
  props.latest ? JSON.stringify(props.latest.config, null, 2) : '',
)

function onReload() {
  if (!props.loading) {
    emit('reload')
  }
}
</script>

<template>
  <PxDialog
    v-model:open="open"
    :title="t('routes.conflict.title')"
    :description="
      t('routes.conflict.description', {
        base: props.baseVersion,
        current: props.currentVersion,
      })
    "
    size="lg"
    :close-label="t('common.close')"
  >
    <div v-if="props.loading" class="conflict-dialog__loading" role="status">
      {{ t('routes.conflict.loading') }}
    </div>

    <PxNotice v-else-if="props.loadError" tone="danger" role="alert">
      <p>{{ t('routes.conflict.loadFailed') }}</p>
      <PxButton class="conflict-dialog__retry" variant="secondary" size="sm" @click="emit('review')">
        {{ t('common.retry') }}
      </PxButton>
    </PxNotice>

    <div
      v-if="props.showComparison && props.latest"
      class="conflict-dialog__compare"
    >
      <section class="conflict-dialog__panel" aria-labelledby="conflict-draft-title">
        <h3 id="conflict-draft-title" class="conflict-dialog__panel-title">
          {{ t('routes.conflict.draftLabel', { version: props.baseVersion }) }}
        </h3>
        <pre class="conflict-dialog__code" tabindex="0">{{ props.draft }}</pre>
      </section>
      <section class="conflict-dialog__panel" aria-labelledby="conflict-latest-title">
        <h3 id="conflict-latest-title" class="conflict-dialog__panel-title">
          {{ t('routes.conflict.latestLabel', { version: props.latest.version }) }}
        </h3>
        <pre class="conflict-dialog__code" tabindex="0">{{ latestText }}</pre>
      </section>
    </div>

    <p class="conflict-dialog__warning">
      {{ t('routes.conflict.reloadWarning', { version: props.latest?.version ?? props.currentVersion }) }}
    </p>

    <template #footer>
      <PxButton variant="ghost" @click="open = false">
        {{ t('routes.conflict.keepEditing') }}
      </PxButton>
      <PxButton variant="secondary" :disabled="props.loading" @click="emit('review')">
        {{ t('routes.conflict.review') }}
      </PxButton>
      <PxButton :loading="props.loading" :disabled="props.loading" @click="onReload">
        {{ t('routes.conflict.reload') }}
      </PxButton>
    </template>
  </PxDialog>
</template>

<style scoped>
.conflict-dialog__loading {
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-small);
}

.conflict-dialog__retry {
  margin-block-start: var(--px-space-3);
}

.conflict-dialog__compare {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--px-space-4);
}

.conflict-dialog__panel {
  min-width: 0;
}

.conflict-dialog__panel-title {
  margin-block-end: var(--px-space-2);
  color: var(--px-color-text-primary);
  font-size: var(--px-font-size-small-strong);
  font-weight: var(--px-font-weight-semibold);
  line-height: var(--px-line-compact);
}

.conflict-dialog__code {
  max-height: 360px;
  margin: 0;
  overflow: auto;
  padding: var(--px-space-3);
  border: var(--px-border-width) solid var(--px-color-border-subtle);
  border-radius: var(--px-radius-control);
  background: var(--px-color-surface-subtle);
  color: var(--px-color-text-primary);
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  line-height: var(--px-line-body);
  white-space: pre;
}

.conflict-dialog__warning {
  margin-block-start: var(--px-space-4);
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-caption);
  line-height: var(--px-line-compact);
}

@media (max-width: 767px) {
  .conflict-dialog__compare {
    grid-template-columns: minmax(0, 1fr);
  }
}
</style>
