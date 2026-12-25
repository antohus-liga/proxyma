<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { onBeforeRouteLeave, useRoute, useRouter } from 'vue-router'
import { Pause, Play, Search } from '@lucide/vue'
import LogDetailDialog from '@/components/org/LogDetailDialog.vue'
import PxButton from '@/components/ui/PxButton.vue'
import PxEmptyState from '@/components/ui/PxEmptyState.vue'
import PxInput from '@/components/ui/PxInput.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import PxPageHeader from '@/components/ui/PxPageHeader.vue'
import PxSelect from '@/components/ui/PxSelect.vue'
import PxSkeleton from '@/components/ui/PxSkeleton.vue'
import PxStatusBadge from '@/components/ui/PxStatusBadge.vue'
import { useFormatters } from '@/composables/useFormatters'
import {
  LOG_ACTIONS,
  type LogAction,
  type LogEntry,
  type StreamLogFilters,
} from '@/lib/org-api'
import { useOrgStreamStore } from '@/stores/org-stream'

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const stream = useOrgStreamStore()
const { formatDateTime, formatTime, formatLatency, timeZoneLabel } = useFormatters()

const orgId = computed(() => (typeof route.params.orgId === 'string' ? route.params.orgId : ''))

const actionInput = ref<LogAction | ''>('')
const ipInput = ref('')
const statusInput = ref('')
const filterError = ref<string | null>(null)

const tableWrap = ref<HTMLElement | null>(null)
const showJumpToLatest = ref(false)
const highlightedIds = ref<Set<string>>(new Set())
const detailOpen = ref(false)
const selectedLog = ref<LogEntry | null>(null)

const knownIds = new Set<string>()
const highlightTimers = new Map<string, ReturnType<typeof setTimeout>>()

function queryString(value: unknown): string {
  if (Array.isArray(value)) {
    return typeof value[0] === 'string' ? value[0] : ''
  }

  return typeof value === 'string' ? value : ''
}

function readAction(value: unknown): LogAction | '' {
  const raw = queryString(value)
  return LOG_ACTIONS.includes(raw as LogAction) ? (raw as LogAction) : ''
}

function isValidStatus(value: string): boolean {
  return /^[1-5](?:[0-9]{2}|xx)$/.test(value)
}

function isValidIp(value: string): boolean {
  if (!value || /\s/.test(value)) {
    return false
  }

  if (value.includes(':')) {
    if (!/^[0-9a-fA-F:.]+$/.test(value)) {
      return false
    }

    try {
      new URL(`http://[${value}]/`)
      return true
    } catch {
      return false
    }
  }

  const parts = value.split('.')

  if (parts.length !== 4) {
    return false
  }

  return parts.every((part) => {
    if (!/^\d{1,3}$/.test(part) || (part.length > 1 && part.startsWith('0'))) {
      return false
    }

    return Number(part) <= 255
  })
}

const appliedFilters = computed<StreamLogFilters>(() => {
  const action = readAction(route.query.action)
  const ip = queryString(route.query.ip).trim()
  const status = queryString(route.query.status).trim()
  const filters: StreamLogFilters = {}

  if (action) {
    filters.actions = [action]
  }

  if (ip && isValidIp(ip)) {
    filters.ip = ip
  }

  if (status && isValidStatus(status)) {
    filters.status = status
  }

  return filters
})

const appliedKey = computed(() => JSON.stringify(appliedFilters.value))
const hasActiveFilters = computed(() => Object.keys(appliedFilters.value).length > 0)

const statusState = computed(() => stream.displayState)
const pendingLabel = computed(() =>
  stream.pendingCount === 1
    ? t('traffic.connection.newEvent')
    : t('traffic.connection.newEvents', { count: stream.pendingCount }),
)
const showUnavailable = computed(() => stream.connection === 'reconnecting')
const showDisconnected = computed(() => stream.connection === 'disconnected')
const loadingFirstEvents = computed(
  () =>
    stream.logs.length === 0 &&
    (stream.connection === 'idle' || stream.connection === 'reconnecting'),
)

watch(
  () => `${orgId.value}|${appliedKey.value}`,
  () => {
    actionInput.value = readAction(route.query.action)
    ipInput.value = queryString(route.query.ip)
    statusInput.value = queryString(route.query.status)
    filterError.value = null

    if (orgId.value) {
      stream.setFilters(orgId.value, appliedFilters.value)
    }
  },
  { immediate: true },
)

function statusClass(status: number): string {
  if (status >= 500) {
    return 'traffic-table__status--danger'
  }

  if (status >= 400) {
    return 'traffic-table__status--warning'
  }

  return ''
}

async function applyFilters() {
  filterError.value = null

  const status = statusInput.value.trim()

  if (status && !isValidStatus(status)) {
    filterError.value = t('traffic.filters.invalidStatus')
    document.getElementById('traffic-filter-status')?.focus()
    return
  }

  const ip = ipInput.value.trim()

  if (ip && !isValidIp(ip)) {
    filterError.value = t('traffic.filters.invalidIp')
    document.getElementById('traffic-filter-ip')?.focus()
    return
  }

  if (actionInput.value && !LOG_ACTIONS.includes(actionInput.value)) {
    filterError.value = t('traffic.filters.invalidAction')
    return
  }

  const query: Record<string, string> = {}

  if (actionInput.value) {
    query.action = actionInput.value
  }

  if (ip) {
    query.ip = ip
  }

  if (status) {
    query.status = status
  }

  await router.replace({ query })
}

async function clearFilters() {
  filterError.value = null
  actionInput.value = ''
  ipInput.value = ''
  statusInput.value = ''
  await router.replace({ query: {} })
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  )
}

function scrollToLatest() {
  tableWrap.value?.scrollTo({
    top: 0,
    behavior: prefersReducedMotion() ? 'auto' : 'smooth',
  })
  showJumpToLatest.value = false
}

async function resumeAndScroll() {
  stream.resume()
  await nextTick()
  scrollToLatest()
}

function onTableScroll() {
  showJumpToLatest.value = (tableWrap.value?.scrollTop ?? 0) > 40
}

function openDetail(log: LogEntry) {
  selectedLog.value = log
  detailOpen.value = true
}

function markNewLogs() {
  if (stream.logs.length === 0) {
    knownIds.clear()
    highlightedIds.value = new Set()
    showJumpToLatest.value = false
    return
  }

  const next = new Set(highlightedIds.value)
  let changed = false

  for (const log of stream.logs) {
    if (knownIds.has(log.id)) {
      continue
    }

    knownIds.add(log.id)
    next.add(log.id)
    changed = true

    if (!highlightTimers.has(log.id)) {
      const timer = setTimeout(() => {
        highlightTimers.delete(log.id)
        const updated = new Set(highlightedIds.value)
        updated.delete(log.id)
        highlightedIds.value = updated
      }, 1200)
      highlightTimers.set(log.id, timer)
    }
  }

  if (changed) {
    highlightedIds.value = next
  }

  if (knownIds.size > 1500) {
    const liveIds = new Set(stream.logs.map((item) => item.id))
    for (const id of knownIds) {
      if (!liveIds.has(id)) {
        knownIds.delete(id)
      }
    }
  }
}

watch(
  () => stream.logs,
  () => {
    markNewLogs()
  },
)

onBeforeRouteLeave((to) => {
  if (orgId.value && to.path.startsWith(`/orgs/${orgId.value}/`)) {
    stream.setFilters(orgId.value, {})
  }
})

onBeforeUnmount(() => {
  for (const timer of highlightTimers.values()) {
    clearTimeout(timer)
  }
  highlightTimers.clear()
})
</script>

<template>
  <PxPageHeader :title="t('traffic.title')" :description="t('traffic.description')" />

  <div class="px-page-stack">
    <form class="px-filter-bar" :aria-label="t('traffic.filters.label')" @submit.prevent="applyFilters">
      <div class="px-filter-bar__field traffic-filter__action">
        <label class="traffic-filter__label" for="traffic-filter-action">
          {{ t('traffic.filters.action') }}
        </label>
        <PxSelect id="traffic-filter-action" v-model="actionInput">
          <option value="">{{ t('traffic.filters.allActions') }}</option>
          <option v-for="action in LOG_ACTIONS" :key="action" :value="action">
            {{ t(`status.log.${action}`) }}
          </option>
        </PxSelect>
      </div>

      <div class="px-filter-bar__field">
        <label class="traffic-filter__label" for="traffic-filter-ip">
          {{ t('traffic.filters.ip') }}
        </label>
        <PxInput
          id="traffic-filter-ip"
          v-model="ipInput"
          type="text"
          inputmode="text"
          autocomplete="off"
          spellcheck="false"
          :placeholder="t('traffic.filters.ipPlaceholder')"
        />
      </div>

      <div class="px-filter-bar__field traffic-filter__status">
        <label class="traffic-filter__label" for="traffic-filter-status">
          {{ t('traffic.filters.status') }}
        </label>
        <PxInput
          id="traffic-filter-status"
          v-model="statusInput"
          type="text"
          inputmode="text"
          autocomplete="off"
          spellcheck="false"
          :placeholder="t('traffic.filters.statusPlaceholder')"
        />
      </div>

      <div class="px-filter-bar__actions">
        <PxButton type="submit" variant="secondary">
          <template #icon>
            <Search :size="15" aria-hidden="true" />
          </template>
          {{ t('traffic.filters.apply') }}
        </PxButton>
        <PxButton variant="ghost" @click="clearFilters">{{ t('traffic.filters.clear') }}</PxButton>
      </div>
    </form>

    <div v-if="filterError" class="traffic-filter__error">
      <PxNotice tone="danger" role="alert">{{ filterError }}</PxNotice>
    </div>

    <div v-if="showUnavailable" class="traffic-banner">
      <PxNotice tone="warning" :title="t('traffic.connection.unavailableTitle')" role="status">
        <p>{{ t('traffic.connection.unavailableBody') }}</p>
        <PxButton class="traffic-banner__action" variant="secondary" size="sm" @click="stream.retry">
          {{ t('traffic.connection.retry') }}
        </PxButton>
      </PxNotice>
    </div>

    <div v-else-if="showDisconnected" class="traffic-banner">
      <PxNotice tone="danger" :title="t('traffic.connection.disconnectedTitle')" role="alert">
        <p>{{ t('traffic.connection.disconnectedBody') }}</p>
        <PxButton class="traffic-banner__action" variant="secondary" size="sm" @click="stream.retry">
          {{ t('traffic.connection.retry') }}
        </PxButton>
      </PxNotice>
    </div>

    <section class="traffic-panel" aria-labelledby="traffic-live-title">
      <div class="traffic-toolbar">
        <div class="traffic-toolbar__status">
          <h2 id="traffic-live-title" class="traffic-toolbar__title">
            {{ t('traffic.connection.label') }}
          </h2>
          <span role="status" aria-live="polite">
            <PxStatusBadge kind="stream" :value="statusState" />
          </span>
          <span class="traffic-toolbar__timezone">
            {{ t('traffic.table.timezone', { timezone: timeZoneLabel }) }}
          </span>
        </div>

        <div class="traffic-toolbar__actions">
          <PxButton
            v-if="stream.paused && stream.pendingCount > 0"
            variant="secondary"
            size="sm"
            @click="resumeAndScroll"
          >
            {{ pendingLabel }}
          </PxButton>
          <PxButton
            variant="secondary"
            size="sm"
            :disabled="!stream.orgId"
            @click="stream.togglePause"
          >
            <template #icon>
              <Play v-if="stream.paused" :size="15" aria-hidden="true" />
              <Pause v-else :size="15" aria-hidden="true" />
            </template>
            {{
              stream.paused
                ? t('traffic.connection.resume')
                : t('traffic.connection.pause')
            }}
          </PxButton>
          <PxButton
            variant="ghost"
            size="sm"
            :disabled="stream.logs.length === 0 && stream.pendingCount === 0"
            @click="stream.clearLogs"
          >
            {{ t('traffic.connection.clear') }}
          </PxButton>
        </div>
      </div>

      <div v-if="stream.paused && stream.pendingCount === 0" class="traffic-paused">
        <PxNotice tone="info" role="status">{{ t('traffic.connection.pausedBody') }}</PxNotice>
      </div>

      <div v-if="loadingFirstEvents" class="traffic-loading" aria-busy="true">
        <PxSkeleton v-for="index in 4" :key="index" height="34px" />
      </div>

      <div v-else-if="stream.logs.length === 0" class="traffic-empty">
        <PxEmptyState
          v-if="hasActiveFilters"
          :title="t('traffic.table.emptyFilteredTitle')"
          :description="t('traffic.table.emptyFilteredDescription')"
        >
          <template #action>
            <PxButton variant="secondary" @click="clearFilters">
              {{ t('traffic.filters.clear') }}
            </PxButton>
          </template>
        </PxEmptyState>
        <PxEmptyState
          v-else
          :title="t('traffic.table.emptyTitle')"
          :description="t('traffic.table.emptyDescription')"
        />
      </div>

      <template v-else>
        <div v-if="showJumpToLatest" class="traffic-jump">
          <PxButton variant="secondary" size="sm" @click="scrollToLatest">
            {{ t('traffic.connection.jumpToLatest') }}
          </PxButton>
        </div>

        <div
          ref="tableWrap"
          class="traffic-table-wrap"
          tabindex="0"
          :aria-label="t('traffic.table.caption')"
          @scroll.passive="onTableScroll"
        >
          <table class="traffic-table">
            <caption class="px-visually-hidden">{{ t('traffic.table.caption') }}</caption>
            <thead>
              <tr>
                <th scope="col">{{ t('traffic.table.time') }}</th>
                <th scope="col">{{ t('traffic.table.method') }}</th>
                <th scope="col">{{ t('traffic.table.path') }}</th>
                <th scope="col">{{ t('traffic.table.status') }}</th>
                <th scope="col">{{ t('traffic.table.action') }}</th>
                <th scope="col">{{ t('traffic.table.latency') }}</th>
                <th scope="col">{{ t('traffic.table.clientIp') }}</th>
                <th scope="col">{{ t('traffic.table.upstream') }}</th>
                <th scope="col">{{ t('traffic.table.configVersion') }}</th>
                <th scope="col" class="traffic-table__actions">{{ t('traffic.table.details') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="log in stream.logs"
                :key="log.id"
                :class="{ 'traffic-row--new': highlightedIds.has(log.id) }"
              >
                <td class="traffic-table__mono">
                  <time :datetime="log.timestamp" :title="formatDateTime(log.timestamp)">
                    {{ formatTime(log.timestamp) }}
                  </time>
                </td>
                <td class="traffic-table__mono">{{ log.method }}</td>
                <td class="traffic-table__path">
                  <code :title="log.path">{{ log.path }}</code>
                </td>
                <td class="traffic-table__mono">
                  <span :class="statusClass(log.status)">{{ log.status }}</span>
                </td>
                <td><PxStatusBadge kind="log" :value="log.action" /></td>
                <td class="traffic-table__mono">{{ formatLatency(log.latency_ms) }}</td>
                <td class="traffic-table__mono">{{ log.client_ip }}</td>
                <td>{{ log.upstream || t('traffic.table.noValue') }}</td>
                <td class="traffic-table__mono">v{{ log.config_version }}</td>
                <td class="traffic-table__actions">
                  <PxButton
                    variant="ghost"
                    size="sm"
                    :aria-label="`${t('traffic.table.details')}: ${log.method} ${log.path}`"
                    @click="openDetail(log)"
                  >
                    {{ t('traffic.table.details') }}
                  </PxButton>
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <footer class="traffic-footer">
          <p>{{ t('traffic.table.capNote') }}</p>
          <p v-if="stream.dropped">{{ t('traffic.table.dropped') }}</p>
        </footer>
      </template>
    </section>
  </div>

  <LogDetailDialog v-model:open="detailOpen" :log="selectedLog" />
</template>

<style scoped>
.traffic-filter__label {
  display: block;
  margin-block-end: var(--px-space-1);
  color: var(--px-color-text-primary);
  font-size: var(--px-font-size-small-strong);
  font-weight: var(--px-font-weight-medium);
  line-height: var(--px-line-compact);
}

.traffic-filter__action,
.traffic-filter__status {
  max-width: 200px;
}

.traffic-filter__error,
.traffic-banner {
  margin-block-end: -8px;
}

.traffic-banner__action {
  margin-block-start: var(--px-space-3);
}

.traffic-panel {
  overflow: hidden;
  border: var(--px-border-width) solid var(--px-color-border-subtle);
  border-radius: var(--px-radius-card);
  background: var(--px-color-surface);
}

.traffic-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--px-space-3);
  padding: var(--px-space-4) var(--px-space-6);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
}

.traffic-toolbar__status {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--px-space-3);
}

.traffic-toolbar__title {
  color: var(--px-color-text-primary);
  font-size: var(--px-font-size-h4);
  font-weight: var(--px-font-weight-semibold);
  line-height: var(--px-line-title);
}

.traffic-toolbar__timezone {
  color: var(--px-color-text-tertiary);
  font-size: var(--px-font-size-caption);
  line-height: var(--px-line-compact);
}

.traffic-toolbar__actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--px-space-2);
}

.traffic-paused {
  padding: var(--px-space-4) var(--px-space-6);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
}

.traffic-loading {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-3);
  padding: var(--px-space-5) var(--px-space-6);
}

.traffic-empty {
  padding-block: var(--px-space-2);
}

.traffic-jump {
  display: flex;
  justify-content: flex-end;
  padding: var(--px-space-2) var(--px-space-4);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
}

.traffic-table-wrap {
  max-height: 640px;
  overflow: auto;
}

.traffic-table-wrap:focus-visible {
  outline: none;
  box-shadow: inset var(--px-focus-ring);
}

.traffic-table {
  width: 100%;
  min-width: 920px;
  border-collapse: collapse;
  font-size: var(--px-font-size-small);
  line-height: var(--px-line-compact);
}

.traffic-table th {
  position: sticky;
  inset-block-start: 0;
  z-index: 1;
  padding: 10px var(--px-space-3);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
  background: var(--px-color-surface);
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-caption);
  font-weight: var(--px-font-weight-medium);
  text-align: start;
  white-space: nowrap;
}

.traffic-table td {
  padding: 9px var(--px-space-3);
  border-block-end: var(--px-border-width) solid var(--px-color-border-subtle);
  color: var(--px-color-text-primary);
  vertical-align: middle;
}

.traffic-table tbody tr:last-child td {
  border-block-end: 0;
}

.traffic-table__mono {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.traffic-table__path {
  max-width: 280px;
}

.traffic-table__path code {
  display: block;
  overflow: hidden;
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.traffic-table__status--warning {
  color: var(--px-color-warning-fg);
  font-weight: var(--px-font-weight-medium);
}

.traffic-table__status--danger {
  color: var(--px-color-danger-fg);
  font-weight: var(--px-font-weight-medium);
}

.traffic-table__actions {
  text-align: end;
  white-space: nowrap;
}

.traffic-row--new {
  animation: traffic-row-flash 1.2s var(--px-ease-out);
}

@keyframes traffic-row-flash {
  0% {
    background-color: var(--px-color-accent-subtle);
  }

  100% {
    background-color: transparent;
  }
}

.traffic-footer {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  gap: var(--px-space-2);
  padding: var(--px-space-3) var(--px-space-6);
  border-block-start: var(--px-border-width) solid var(--px-color-border-subtle);
  color: var(--px-color-text-tertiary);
  font-size: var(--px-font-size-caption);
  line-height: var(--px-line-compact);
}

@media (prefers-reduced-motion: reduce) {
  .traffic-row--new {
    animation: none;
    background-color: transparent;
  }
}

@media (max-width: 767px) {
  .traffic-filter__action,
  .traffic-filter__status {
    max-width: none;
  }

  .traffic-toolbar {
    flex-direction: column;
    align-items: stretch;
    padding: var(--px-space-4) var(--px-space-5);
  }

  .traffic-toolbar__actions {
    width: 100%;
  }

  .traffic-toolbar__actions :deep(.px-button) {
    flex: 1;
  }

  .traffic-table-wrap {
    max-height: 70dvh;
  }

  .traffic-paused,
  .traffic-loading {
    padding-inline: var(--px-space-5);
  }

  .traffic-footer {
    padding-inline: var(--px-space-5);
  }
}
</style>
