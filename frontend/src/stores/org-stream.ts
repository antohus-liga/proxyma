import { computed, onScopeDispose, ref } from 'vue'
import { defineStore } from 'pinia'
import { asApiError } from '@/lib/api'
import { isNotFoundError } from '@/lib/api-errors'
import {
  buildStreamUrl,
  LOG_ACTIONS,
  orgApi,
  type ConfigStatusEvent,
  type LogEntry,
  type ProxyStatusEvent,
  type StreamLogFilters,
} from '@/lib/org-api'
import { REFRESH_RETRY_SECONDS } from './auth'

export const MAX_LIVE_LOGS = 500

export type StreamConnectionState = 'idle' | 'live' | 'reconnecting' | 'disconnected'

export type ReceivedConfigStatusEvent = ConfigStatusEvent & { receivedAt: number }
export type ReceivedProxyStatusEvent = ProxyStatusEvent & { receivedAt: number }

const RECONNECT_DELAYS_MS = [500, 1_000, 2_000, 4_000, 5_000]
const TERMINAL_STATUSES = new Set([401, 403, 404])
const SESSION_REFRESH_DELAYED_CODE = 'SESSION_REFRESH_DELAYED'

let reconnectWhenAvailable: (() => void) | null = null

if (typeof window !== 'undefined') {
  window.addEventListener('online', () => reconnectWhenAvailable?.())
}

if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') {
      reconnectWhenAvailable?.()
    }
  })
}

function parseJson(data: unknown): unknown {
  if (typeof data !== 'string') {
    return null
  }

  try {
    return JSON.parse(data)
  } catch {
    return null
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value)
}

function isLogEntry(value: unknown): value is LogEntry {
  if (!isRecord(value)) {
    return false
  }

  return (
    typeof value.id === 'string' &&
    typeof value.timestamp === 'string' &&
    typeof value.client_ip === 'string' &&
    typeof value.method === 'string' &&
    typeof value.path === 'string' &&
    typeof value.status === 'number' &&
    typeof value.upstream === 'string' &&
    typeof value.latency_ms === 'number' &&
    LOG_ACTIONS.includes(value.action as LogEntry['action']) &&
    typeof value.rule === 'string' &&
    typeof value.config_version === 'number'
  )
}

function isConfigStatusEvent(value: unknown): value is ConfigStatusEvent {
  if (!isRecord(value)) {
    return false
  }

  if (
    typeof value.version !== 'number' ||
    !['applied', 'pending', 'rejected'].includes(String(value.status))
  ) {
    return false
  }

  if (value.errors !== undefined) {
    if (!Array.isArray(value.errors)) {
      return false
    }

    return value.errors.every(
      (item) =>
        isRecord(item) && typeof item.path === 'string' && typeof item.message === 'string',
    )
  }

  return true
}

function isProxyStatusEvent(value: unknown): value is ProxyStatusEvent {
  if (!isRecord(value)) {
    return false
  }

  if (value.state !== 'ONLINE' && value.state !== 'OFFLINE') {
    return false
  }

  return (
    value.running_config_version === undefined ||
    value.running_config_version === null ||
    typeof value.running_config_version === 'number'
  )
}

function normalizeFilters(filters: StreamLogFilters = {}): StreamLogFilters {
  const actions = [...new Set(filters.actions ?? [])].filter((action) =>
    LOG_ACTIONS.includes(action),
  )
  const ip = filters.ip?.trim() ?? ''
  const status = filters.status?.trim() ?? ''

  return {
    ...(actions.length > 0 ? { actions } : {}),
    ...(ip ? { ip } : {}),
    ...(status ? { status } : {}),
  }
}

function filtersKey(filters: StreamLogFilters): string {
  const normalized = normalizeFilters(filters)
  return JSON.stringify({
    actions: [...(normalized.actions ?? [])].sort(),
    ip: normalized.ip ?? '',
    status: normalized.status ?? '',
  })
}

export const useOrgStreamStore = defineStore('org-stream', () => {
  const orgId = ref<string | null>(null)
  const connection = ref<StreamConnectionState>('idle')
  const paused = ref(false)
  const logs = ref<LogEntry[]>([])
  const pendingLogs = ref<LogEntry[]>([])
  const dropped = ref(false)
  const filters = ref<StreamLogFilters>({})
  const configStatusEvent = ref<ReceivedConfigStatusEvent | null>(null)
  const proxyStatusEvent = ref<ReceivedProxyStatusEvent | null>(null)

  let eventSource: EventSource | null = null
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null
  let reconnectAttempt = 0
  let generation = 0

  function retryPendingReconnect() {
    if (!orgId.value || connection.value !== 'reconnecting' || reconnectTimer === null) {
      return
    }

    reconnectAttempt = 0
    clearReconnectTimer()
    void openConnection()
  }

  reconnectWhenAvailable = retryPendingReconnect
  onScopeDispose(() => {
    if (reconnectWhenAvailable === retryPendingReconnect) {
      reconnectWhenAvailable = null
    }
  })

  const pendingCount = computed(() => pendingLogs.value.length)
  const hasPending = computed(() => pendingLogs.value.length > 0)
  const displayState = computed(() => {
    if (connection.value === 'disconnected') {
      return 'disconnected' as const
    }

    if (connection.value === 'reconnecting') {
      return 'reconnecting' as const
    }

    if (connection.value === 'idle') {
      return 'reconnecting' as const
    }

    return paused.value ? ('paused' as const) : ('live' as const)
  })

  function clearReconnectTimer() {
    if (reconnectTimer !== null) {
      clearTimeout(reconnectTimer)
      reconnectTimer = null
    }
  }

  function closeSocket() {
    if (eventSource) {
      eventSource.onopen = null
      eventSource.onerror = null
      eventSource.close()
      eventSource = null
    }
  }

  function cancelConnection() {
    generation += 1
    clearReconnectTimer()
    closeSocket()
  }

  function resetEventState() {
    logs.value = []
    pendingLogs.value = []
    dropped.value = false
    configStatusEvent.value = null
    proxyStatusEvent.value = null
  }

  function addLog(entry: LogEntry) {
    if (logs.value.some((item) => item.id === entry.id)) {
      return
    }

    if (paused.value) {
      if (pendingLogs.value.some((item) => item.id === entry.id)) {
        return
      }

      const next = [entry, ...pendingLogs.value]

      if (next.length > MAX_LIVE_LOGS) {
        dropped.value = true
      }

      pendingLogs.value = next.slice(0, MAX_LIVE_LOGS)
      return
    }

    const next = [entry, ...logs.value]

    if (next.length > MAX_LIVE_LOGS) {
      dropped.value = true
    }

    logs.value = next.slice(0, MAX_LIVE_LOGS)
  }

  function handleLogMessage(data: unknown) {
    const parsed = parseJson(data)

    if (isLogEntry(parsed)) {
      addLog(parsed)
    }
  }

  function handleConfigStatusMessage(data: unknown) {
    const parsed = parseJson(data)

    if (isConfigStatusEvent(parsed)) {
      configStatusEvent.value = { ...parsed, receivedAt: Date.now() }
    }
  }

  function handleProxyStatusMessage(data: unknown) {
    const parsed = parseJson(data)

    if (isProxyStatusEvent(parsed)) {
      proxyStatusEvent.value = { ...parsed, receivedAt: Date.now() }
    }
  }

  function scheduleReconnect(explicitDelayMs?: number) {
    if (!orgId.value) {
      return
    }

    const delay =
      explicitDelayMs ??
      RECONNECT_DELAYS_MS[Math.min(reconnectAttempt, RECONNECT_DELAYS_MS.length - 1)]

    if (explicitDelayMs === undefined) {
      reconnectAttempt += 1
    }

    connection.value = 'reconnecting'
    clearReconnectTimer()
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null
      void openConnection()
    }, delay)
  }

  async function openConnection() {
    if (!orgId.value) {
      return
    }

    if (typeof EventSource === 'undefined') {
      connection.value = 'disconnected'
      return
    }

    cancelConnection()
    const run = generation
    const currentOrgId = orgId.value
    connection.value = 'reconnecting'

    try {
      const ticket = await orgApi.createStreamTicket(currentOrgId)

      if (run !== generation || orgId.value !== currentOrgId) {
        return
      }

      const source = new EventSource(buildStreamUrl(currentOrgId, ticket.ticket, filters.value))
      eventSource = source

      source.onopen = () => {
        if (eventSource !== source || run !== generation) {
          return
        }

        reconnectAttempt = 0
        connection.value = 'live'
      }

      source.addEventListener('log', (event) => {
        if (eventSource !== source || run !== generation) {
          return
        }

        handleLogMessage((event as MessageEvent).data)
      })

      source.addEventListener('config_status', (event) => {
        if (eventSource !== source || run !== generation) {
          return
        }

        handleConfigStatusMessage((event as MessageEvent).data)
      })

      source.addEventListener('proxy_status', (event) => {
        if (eventSource !== source || run !== generation) {
          return
        }

        handleProxyStatusMessage((event as MessageEvent).data)
      })

      source.onerror = () => {
        if (eventSource !== source || run !== generation) {
          return
        }

        closeSocket()
        scheduleReconnect()
      }
    } catch (cause) {
      if (run !== generation) {
        return
      }

      const error = asApiError(cause)

      if (error.code === SESSION_REFRESH_DELAYED_CODE) {
        // The auth store retries the refresh on its own timer; keep the live
        // stream in the reconnecting state and try again when that completes.
        scheduleReconnect(REFRESH_RETRY_SECONDS * 1_000)
        return
      }

      if (isNotFoundError(error) || TERMINAL_STATUSES.has(error.status)) {
        connection.value = 'disconnected'
        return
      }

      scheduleReconnect()
    }
  }

  function connect(nextOrgId: string, nextFilters: StreamLogFilters = {}) {
    if (orgId.value === nextOrgId) {
      ensureConnected(nextOrgId)

      if (filtersKey(filters.value) !== filtersKey(nextFilters)) {
        setFilters(nextOrgId, nextFilters)
      }

      return
    }

    cancelConnection()
    orgId.value = nextOrgId
    filters.value = normalizeFilters(nextFilters)
    paused.value = false
    reconnectAttempt = 0
    connection.value = 'idle'
    resetEventState()
    void openConnection()
  }

  function ensureConnected(nextOrgId: string) {
    if (orgId.value !== nextOrgId) {
      connect(nextOrgId)
      return
    }

    if (connection.value === 'idle') {
      void openConnection()
    }
  }

  function setFilters(nextOrgId: string, nextFilters: StreamLogFilters) {
    if (orgId.value !== nextOrgId) {
      connect(nextOrgId, nextFilters)
      return
    }

    const normalized = normalizeFilters(nextFilters)

    if (filtersKey(filters.value) === filtersKey(normalized)) {
      return
    }

    filters.value = normalized
    paused.value = false
    resetEventState()
    reconnectAttempt = 0
    void openConnection()
  }

  function retry() {
    if (!orgId.value) {
      return
    }

    reconnectAttempt = 0
    void openConnection()
  }

  function pause() {
    paused.value = true
  }

  function resume() {
    if (!paused.value) {
      return
    }

    paused.value = false

    if (pendingLogs.value.length === 0) {
      return
    }

    const seen = new Set<string>()
    const merged: LogEntry[] = []

    for (const entry of [...pendingLogs.value, ...logs.value]) {
      if (!seen.has(entry.id)) {
        seen.add(entry.id)
        merged.push(entry)
      }
    }

    if (merged.length > MAX_LIVE_LOGS) {
      dropped.value = true
    }

    logs.value = merged.slice(0, MAX_LIVE_LOGS)
    pendingLogs.value = []
  }

  function togglePause() {
    if (paused.value) {
      resume()
    } else {
      pause()
    }
  }

  function clearLogs() {
    logs.value = []
    pendingLogs.value = []
    dropped.value = false
  }

  function disconnect() {
    cancelConnection()
    connection.value = 'idle'
  }

  function reset() {
    cancelConnection()
    orgId.value = null
    connection.value = 'idle'
    paused.value = false
    filters.value = {}
    reconnectAttempt = 0
    resetEventState()
  }

  return {
    orgId,
    connection,
    paused,
    logs,
    pendingLogs,
    pendingCount,
    hasPending,
    displayState,
    dropped,
    filters,
    configStatusEvent,
    proxyStatusEvent,
    connect,
    ensureConnected,
    setFilters,
    retry,
    pause,
    resume,
    togglePause,
    clearLogs,
    disconnect,
    reset,
  }
})
