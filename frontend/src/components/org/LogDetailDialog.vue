<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import PxButton from '@/components/ui/PxButton.vue'
import PxCopyButton from '@/components/ui/PxCopyButton.vue'
import PxDialog from '@/components/ui/PxDialog.vue'
import PxStatusBadge from '@/components/ui/PxStatusBadge.vue'
import { useFormatters } from '@/composables/useFormatters'
import type { LogEntry } from '@/lib/org-api'

const props = defineProps<{
  log: LogEntry | null
}>()

const open = defineModel<boolean>('open', { default: false })
const { t } = useI18n()
const { formatDateTime, formatLatency } = useFormatters()

const displayUpstream = computed(() => props.log?.upstream || t('traffic.table.noValue'))
const displayRule = computed(() => props.log?.rule || t('traffic.table.noValue'))
</script>

<template>
  <PxDialog
    v-model:open="open"
    :title="t('traffic.detail.title')"
    :description="t('traffic.detail.description')"
    size="lg"
    :close-label="t('traffic.detail.close')"
  >
    <dl v-if="props.log" class="px-definition-list">
      <dt>{{ t('traffic.detail.time') }}</dt>
      <dd>
        <time :datetime="props.log.timestamp">{{ formatDateTime(props.log.timestamp) }}</time>
      </dd>

      <dt>{{ t('traffic.detail.method') }}</dt>
      <dd class="traffic-detail__mono">{{ props.log.method }}</dd>

      <dt>{{ t('traffic.detail.path') }}</dt>
      <dd>
        <span class="traffic-detail__copyable">
          <code class="traffic-detail__path">{{ props.log.path }}</code>
          <PxCopyButton :value="props.log.path" :label="t('traffic.detail.copyPath')" />
        </span>
      </dd>

      <dt>{{ t('traffic.detail.status') }}</dt>
      <dd class="traffic-detail__mono">{{ props.log.status }}</dd>

      <dt>{{ t('traffic.detail.action') }}</dt>
      <dd><PxStatusBadge kind="log" :value="props.log.action" /></dd>

      <dt>{{ t('traffic.detail.latency') }}</dt>
      <dd class="traffic-detail__mono">{{ formatLatency(props.log.latency_ms) }}</dd>

      <dt>{{ t('traffic.detail.clientIp') }}</dt>
      <dd>
        <span class="traffic-detail__copyable">
          <code class="traffic-detail__mono">{{ props.log.client_ip }}</code>
          <PxCopyButton :value="props.log.client_ip" :label="t('traffic.detail.copyIp')" />
        </span>
      </dd>

      <dt>{{ t('traffic.detail.upstream') }}</dt>
      <dd>{{ displayUpstream }}</dd>

      <dt>{{ t('traffic.detail.rule') }}</dt>
      <dd>{{ displayRule }}</dd>

      <dt>{{ t('traffic.detail.configVersion') }}</dt>
      <dd class="traffic-detail__mono">v{{ props.log.config_version }}</dd>

      <dt>{{ t('traffic.detail.id') }}</dt>
      <dd>
        <span class="traffic-detail__copyable">
          <code class="traffic-detail__mono">{{ props.log.id }}</code>
          <PxCopyButton :value="props.log.id" :label="t('traffic.detail.copyId')" />
        </span>
      </dd>
    </dl>

    <template #footer>
      <PxButton variant="secondary" @click="open = false">
        {{ t('common.close') }}
      </PxButton>
    </template>
  </PxDialog>
</template>

<style scoped>
.traffic-detail__copyable {
  display: inline-flex;
  max-width: 100%;
  align-items: center;
  gap: var(--px-space-1);
}

.traffic-detail__mono {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
}

.traffic-detail__path {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  overflow-wrap: anywhere;
  white-space: pre-wrap;
}
</style>
