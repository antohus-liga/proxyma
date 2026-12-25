<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute } from 'vue-router'
import { RefreshCw } from '@lucide/vue'
import PxButton from '@/components/ui/PxButton.vue'
import PxCopyButton from '@/components/ui/PxCopyButton.vue'
import PxEmptyState from '@/components/ui/PxEmptyState.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import PxPageHeader from '@/components/ui/PxPageHeader.vue'
import PxPanel from '@/components/ui/PxPanel.vue'
import PxSkeleton from '@/components/ui/PxSkeleton.vue'
import PxStatusBadge from '@/components/ui/PxStatusBadge.vue'
import { useFormatters } from '@/composables/useFormatters'
import { asApiError, type ApiError } from '@/lib/api'
import { orgApi, type LogEntry, type OrgConfig } from '@/lib/org-api'
import { useOrganisationsStore } from '@/stores/organisations'
import { useOrgStreamStore } from '@/stores/org-stream'

type Notice = {
  tone: 'success' | 'danger'
  key: string
  params: Record<string, string | number>
}

const { t } = useI18n()
const route = useRoute()
const organisations = useOrganisationsStore()
const stream = useOrgStreamStore()
const { formatDateTime, formatTime, formatRelativeOrAbsolute, formatLatency } = useFormatters()

const orgId = computed(() => (typeof route.params.orgId === 'string' ? route.params.orgId : ''))
const detail = computed(() => (orgId.value ? organisations.details[orgId.value] ?? null : null))
const config = ref<OrgConfig | null>(null)
const configError = ref<ApiError | null>(null)
const loadingConfig = ref(false)
const refreshing = ref(false)
const notice = ref<Notice | null>(null)

const recentLogs = computed(() => stream.logs.slice(0, 10))
const routesPath = computed(() => `/orgs/${orgId.value}/routes`)
const trafficPath = computed(() => `/orgs/${orgId.value}/traffic`)
const runningLabel = computed(() =>
  config.value?.applied_version != null
    ? `v${config.value.applied_version}`
    : t('overview.proxy.notAvailable'),
)

function statusClass(status: number): string {
  if (status >= 500) {
    return 'overview-activity__status--danger'
  }

  if (status >= 400) {
    return 'overview-activity__status--warning'
  }

  return ''
}

async function fetchConfig() {
  const result = await orgApi.getConfig(orgId.value)
  config.value = result.config
  configError.value = null
}

async function loadConfig(showSkeleton = true) {
  if (!orgId.value) {
    return
  }

  if (showSkeleton && !config.value) {
    loadingConfig.value = true
  }

  configError.value = null
  notice.value = null

  try {
    await fetchConfig()
  } catch (cause) {
    configError.value = asApiError(cause)
  } finally {
    loadingConfig.value = false
  }
}

async function refreshAll() {
  if (!orgId.value) {
    return
  }

  refreshing.value = true
  configError.value = null
  notice.value = null

  await Promise.all([
    organisations.loadDetail(orgId.value, true).catch(() => {}),
    fetchConfig().catch((cause: unknown) => {
      configError.value = asApiError(cause)
    }),
  ])

  refreshing.value = false
}

watch(
  orgId,
  () => {
    config.value = null
    void loadConfig(true)
  },
  { immediate: true },
)

let hasBeenLive = false

watch(
  () => stream.connection,
  (next) => {
    if (next !== 'live') {
      return
    }

    if (hasBeenLive && orgId.value) {
      void refreshAll()
    }

    hasBeenLive = true
  },
)

watch(
  () => stream.configStatusEvent,
  (received) => {
    if (!received || !orgId.value) {
      return
    }

    const current = config.value

    if (!current || received.version > current.version) {
      void loadConfig(false)
      return
    }

    if (received.version < current.version) {
      return
    }

    if (received.status === 'applied') {
      current.status = 'applied'
      current.applied_version = received.version
      current.published_version = Math.max(current.published_version ?? 0, received.version)
      current.rejection = null
      notice.value = {
        tone: 'success',
        key: 'routes.editor.appliedNotice',
        params: { version: received.version },
      }
      return
    }

    if (received.status === 'rejected') {
      current.status = 'rejected'
      current.rejection = received.errors ?? []
      notice.value = {
        tone: 'danger',
        key: 'routes.editor.rejectedNotice',
        params: { version: received.version, running: runningLabel.value },
      }
    }
  },
)

function logKey(log: LogEntry): string {
  return log.id
}
</script>

<template>
  <PxPageHeader
    :title="t('overview.title')"
    :description="t('overview.description')"
  >
    <template #actions>
      <span v-if="refreshing" class="overview-updating" role="status">
        {{ t('common.updating') }}
      </span>
      <PxButton variant="secondary" :loading="refreshing" @click="refreshAll">
        <template #icon>
          <RefreshCw :size="16" aria-hidden="true" />
        </template>
        {{ t('common.refresh') }}
      </PxButton>
      <PxButton :to="routesPath">{{ t('overview.config.edit') }}</PxButton>
    </template>
  </PxPageHeader>

  <div v-if="detail" class="px-page-stack">
    <section class="overview-band" aria-labelledby="overview-proxy-title">
      <div class="overview-band__header">
        <div class="overview-band__identity">
          <h2 id="overview-proxy-title" class="overview-band__title">
            {{ t('overview.proxy.title') }}
          </h2>
          <PxStatusBadge kind="org" :value="detail.state" />
        </div>
      </div>

      <p class="overview-band__state">{{ t(`overview.proxy.states.${detail.state}`) }}</p>

      <dl class="px-definition-list">
        <dt>{{ t('overview.proxy.url') }}</dt>
        <dd>
          <span v-if="detail.proxy.url" class="overview-band__url">
            <code>{{ detail.proxy.url }}</code>
            <PxCopyButton :value="detail.proxy.url" :label="t('overview.proxy.copyUrl')" />
          </span>
          <span v-else class="overview-band__muted">{{ t('overview.proxy.urlPending') }}</span>
        </dd>

        <dt>{{ t('overview.proxy.lastHeartbeat') }}</dt>
        <dd>
          <time
            v-if="detail.proxy.last_heartbeat_at"
            :datetime="detail.proxy.last_heartbeat_at"
            :title="formatDateTime(detail.proxy.last_heartbeat_at)"
          >
            {{ formatRelativeOrAbsolute(detail.proxy.last_heartbeat_at) }}
          </time>
          <span v-else class="overview-band__muted">{{ t('overview.proxy.never') }}</span>
        </dd>

        <dt>{{ t('overview.proxy.runningVersion') }}</dt>
        <dd>
          <span v-if="detail.proxy.running_config_version != null" class="overview-mono">
            v{{ detail.proxy.running_config_version }}
          </span>
          <span v-else class="overview-band__muted">{{ t('overview.proxy.notAvailable') }}</span>
        </dd>

        <dt>{{ t('overview.proxy.latestVersion') }}</dt>
        <dd>
          <span v-if="config" class="overview-mono">v{{ config.version }}</span>
          <span v-else class="overview-band__muted">{{ t('overview.proxy.notAvailable') }}</span>
        </dd>
      </dl>
    </section>

    <PxPanel :title="t('overview.config.title')" :description="t('overview.config.description')">
      <template #actions>
        <PxStatusBadge v-if="config" kind="config" :value="config.status" />
      </template>

      <div v-if="notice" class="overview-notice">
        <PxNotice :tone="notice.tone" :role="notice.tone === 'danger' ? 'alert' : 'status'">
          {{ t(notice.key, notice.params ?? {}) }}
        </PxNotice>
      </div>

      <div v-if="loadingConfig && !config" aria-busy="true" class="overview-skeleton">
        <PxSkeleton height="18px" width="60%" />
        <PxSkeleton height="18px" width="45%" />
        <PxSkeleton height="18px" width="50%" />
      </div>

      <PxNotice v-else-if="configError" tone="danger" :title="t('routes.editor.loadErrorTitle')" role="alert">
        <p>{{ t('routes.editor.loadErrorBody') }}</p>
        <PxButton class="overview-notice__action" variant="secondary" size="sm" @click="loadConfig(true)">
          {{ t('common.retry') }}
        </PxButton>
      </PxNotice>

      <template v-else-if="config">
        <dl class="px-definition-list">
          <dt>{{ t('overview.config.version') }}</dt>
          <dd class="overview-mono">v{{ config.version }}</dd>

          <dt>{{ t('overview.config.published') }}</dt>
          <dd>
            <span v-if="config.published_version != null" class="overview-mono">
              v{{ config.published_version }}
            </span>
            <span v-else class="overview-band__muted">{{ t('overview.proxy.notAvailable') }}</span>
          </dd>

          <dt>{{ t('overview.config.applied') }}</dt>
          <dd>
            <span v-if="config.applied_version != null" class="overview-mono">
              v{{ config.applied_version }}
            </span>
            <span v-else class="overview-band__muted">{{ t('overview.proxy.notAvailable') }}</span>
          </dd>

          <dt>{{ t('overview.config.updated') }}</dt>
          <dd>{{ formatDateTime(config.updated_at) }}</dd>

          <dt>{{ t('overview.config.updatedBy') }}</dt>
          <dd>
            {{
              config.updated_by?.display_name ?? t('overview.config.defaultAuthor')
            }}
          </dd>
        </dl>

        <div v-if="config.status === 'rejected' && config.rejection?.length" class="overview-rejection">
          <PxNotice tone="danger" :title="t('overview.config.rejectedTitle')" role="alert">
            <p>{{ t('overview.config.rejectedBody', { version: runningLabel }) }}</p>
            <ul class="overview-rejection__list">
              <li v-for="(item, index) in config.rejection" :key="`${item.path}-${index}`">
                <code class="overview-rejection__path">{{ item.path || '/' }}</code>
                <span>{{ item.message }}</span>
              </li>
            </ul>
          </PxNotice>
        </div>

        <div class="overview-config__actions">
          <PxButton :to="routesPath" variant="secondary">
            {{ t('overview.config.edit') }}
          </PxButton>
        </div>
      </template>
    </PxPanel>

    <PxPanel
      :title="t('overview.recent.title')"
      :description="t('overview.recent.description')"
      flush
    >
      <template #actions>
        <PxButton variant="ghost" size="sm" :to="trafficPath">
          {{ t('overview.recent.open') }}
        </PxButton>
      </template>

      <div v-if="recentLogs.length === 0">
        <PxEmptyState
          :title="t('overview.recent.emptyTitle')"
          :description="t('overview.recent.emptyDescription')"
        >
          <template #action>
            <PxButton variant="secondary" :to="trafficPath">
              {{ t('overview.recent.open') }}
            </PxButton>
          </template>
        </PxEmptyState>
      </div>

      <ul v-else class="overview-activity">
        <li v-for="log in recentLogs" :key="logKey(log)" class="overview-activity__item">
          <time class="overview-activity__time" :datetime="log.timestamp">
            {{ formatTime(log.timestamp) }}
          </time>
          <span class="overview-activity__method">{{ log.method }}</span>
          <code class="overview-activity__path">{{ log.path }}</code>
          <span class="overview-activity__status" :class="statusClass(log.status)">
            {{ log.status }}
          </span>
          <PxStatusBadge kind="log" :value="log.action" />
          <span class="overview-activity__latency">{{ formatLatency(log.latency_ms) }}</span>
        </li>
      </ul>

      <template v-if="recentLogs.length > 0" #footer>
        <RouterLink :to="trafficPath" class="overview-activity__link">
          {{ t('overview.recent.open') }}
        </RouterLink>
      </template>
    </PxPanel>
  </div>
</template>

<style scoped>
.overview-updating {
  color: var(--px-color-text-tertiary);
  font-size: var(--px-font-size-caption);
}

.overview-band {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-4);
  padding: var(--px-space-6);
  border: var(--px-border-width) solid var(--px-color-border-subtle);
  border-radius: var(--px-radius-card);
  background: var(--px-color-surface);
}

.overview-band__header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--px-space-3);
}

.overview-band__identity {
  display: flex;
  align-items: center;
  gap: var(--px-space-2);
}

.overview-band__title {
  color: var(--px-color-text-primary);
  font-size: var(--px-font-size-h3);
  font-weight: var(--px-font-weight-semibold);
  line-height: var(--px-line-title);
}

.overview-band__state {
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-control);
  line-height: var(--px-line-body);
  text-wrap: pretty;
}

.overview-band__url {
  display: inline-flex;
  max-width: 100%;
  align-items: center;
  gap: var(--px-space-1);
}

.overview-band__url code,
.overview-mono {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
}

.overview-band__url code {
  overflow-wrap: anywhere;
}

.overview-band__muted {
  color: var(--px-color-text-tertiary);
}

.overview-notice {
  margin-block-end: var(--px-space-4);
}

.overview-notice__action {
  margin-block-start: var(--px-space-3);
}

.overview-skeleton {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-3);
}

.overview-rejection {
  margin-block-start: var(--px-space-5);
}

.overview-rejection__list {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-2);
  margin: var(--px-space-3) 0 0;
  padding: 0;
  list-style: none;
}

.overview-rejection__list li {
  display: flex;
  flex-wrap: wrap;
  gap: var(--px-space-2);
}

.overview-rejection__path {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  font-weight: var(--px-font-weight-semibold);
}

.overview-config__actions {
  margin-block-start: var(--px-space-5);
}

.overview-activity {
  margin: 0;
  padding: 0;
  list-style: none;
}

.overview-activity__item {
  display: grid;
  grid-template-columns: 108px 64px minmax(0, 1fr) 48px auto 72px;
  align-items: center;
  gap: var(--px-space-3);
  padding: var(--px-space-3) var(--px-space-6);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
  font-size: var(--px-font-size-small);
}

.overview-activity__item:last-child {
  border-block-end: 0;
}

.overview-activity__time,
.overview-activity__latency {
  color: var(--px-color-text-secondary);
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  font-variant-numeric: tabular-nums;
}

.overview-activity__method {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
}

.overview-activity__path {
  overflow: hidden;
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.overview-activity__status {
  font-variant-numeric: tabular-nums;
  font-weight: var(--px-font-weight-medium);
}

.overview-activity__status--warning {
  color: var(--px-color-warning-fg);
}

.overview-activity__status--danger {
  color: var(--px-color-danger-fg);
}

.overview-activity__link {
  font-size: var(--px-font-size-small);
  font-weight: var(--px-font-weight-medium);
}

@media (max-width: 767px) {
  .overview-band {
    padding: var(--px-space-5);
  }

  .overview-activity__item {
    grid-template-columns: auto minmax(0, 1fr) auto;
    padding: var(--px-space-3) var(--px-space-5);
  }

  .overview-activity__path {
    grid-column: 1 / -1;
    white-space: normal;
    overflow-wrap: anywhere;
  }

  .overview-activity__latency {
    text-align: end;
  }
}
</style>
