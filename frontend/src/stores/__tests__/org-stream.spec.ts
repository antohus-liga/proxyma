import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import { orgApi, type LogEntry } from '@/lib/org-api'
import { MAX_LIVE_LOGS, useOrgStreamStore } from '../org-stream'

vi.mock('@/lib/org-api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/org-api')>()

  return {
    ...actual,
    orgApi: {
      ...actual.orgApi,
      createStreamTicket: vi.fn<typeof actual.orgApi.createStreamTicket>(),
    },
  }
})

const mockedOrgApi = vi.mocked(orgApi)

class FakeEventSource {
  static instances: FakeEventSource[] = []

  readonly url: string
  onopen: ((event: Event) => void) | null = null
  onerror: ((event: Event) => void) | null = null
  closed = false
  private listeners = new Map<string, Set<(event: MessageEvent) => void>>()

  constructor(url: string) {
    this.url = url
    FakeEventSource.instances.push(this)
  }

  addEventListener(type: string, listener: (event: MessageEvent) => void) {
    const existing = this.listeners.get(type) ?? new Set()
    existing.add(listener)
    this.listeners.set(type, existing)
  }

  emitOpen() {
    this.onopen?.(new Event('open'))
  }

  emit(type: string, data: unknown) {
    const event = {
      data: typeof data === 'string' ? data : JSON.stringify(data),
    } as MessageEvent

    for (const listener of this.listeners.get(type) ?? []) {
      listener(event)
    }
  }

  fail() {
    this.onerror?.(new Event('error'))
  }

  close() {
    this.closed = true
  }
}

function logEntry(id: string, overrides: Partial<LogEntry> = {}): LogEntry {
  return {
    id,
    timestamp: '2026-10-18T14:35:12.482Z',
    client_ip: '198.51.100.23',
    method: 'GET',
    path: '/api/users',
    status: 200,
    upstream: 'users-api',
    latency_ms: 18,
    action: 'allowed',
    rule: '',
    config_version: 7,
    ...overrides,
  }
}

async function flush() {
  await Promise.resolve()
  await Promise.resolve()
  await vi.advanceTimersByTimeAsync(0)
}

async function connectTo(store: ReturnType<typeof useOrgStreamStore>, ticket = 'ticket-1') {
  mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket, expires_in: 30 })

  store.connect('org-1', {})
  await flush()
  const created = FakeEventSource.instances[FakeEventSource.instances.length - 1]
  expect(created).toBeDefined()
  expect(created!.url).toContain(`ticket=${ticket}`)
  return created!
}

describe('org-stream store', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    setActivePinia(createPinia())
    FakeEventSource.instances = []
    mockedOrgApi.createStreamTicket.mockReset()
    vi.stubGlobal('EventSource', FakeEventSource)
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it('mints a ticket, handles named events and ignores malformed payloads', async () => {
    const store = useOrgStreamStore()
    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-1', expires_in: 30 })

    store.connect('org-1', {
      actions: ['blocked'],
      ip: '198.51.100.23',
      status: '5xx',
    })
    await flush()

    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledWith('org-1')
    expect(FakeEventSource.instances).toHaveLength(1)
    const source = FakeEventSource.instances[0]!
    expect(source.url).toBe(
      '/api/v1/orgs/org-1/stream?ticket=ticket-1&action=blocked&ip=198.51.100.23&status=5xx',
    )
    expect(store.connection).toBe('reconnecting')
    expect(store.displayState).toBe('reconnecting')

    source.emitOpen()
    expect(store.connection).toBe('live')
    expect(store.displayState).toBe('live')

    source.emit('log', logEntry('log-1'))
    source.emit('log', logEntry('log-1'))
    source.emit('log', logEntry('bad-action', { action: 'deny' as LogEntry['action'] }))
    source.emit('log', 'not json')
    expect(store.logs.map((entry) => entry.id)).toEqual(['log-1'])

    source.emit('config_status', {
      version: 8,
      status: 'rejected',
      errors: [{ path: '/routes/0', message: 'bad' }],
    })
    source.emit('config_status', { version: '8', status: 'applied' })
    expect(store.configStatusEvent).toMatchObject({
      version: 8,
      status: 'rejected',
      errors: [{ path: '/routes/0', message: 'bad' }],
    })

    source.emit('proxy_status', { state: 'ONLINE', running_config_version: 8 })
    source.emit('proxy_status', { state: 'UNKNOWN' })
    expect(store.proxyStatusEvent).toMatchObject({
      state: 'ONLINE',
      running_config_version: 8,
    })
  })

  it('reconnects with a fresh ticket and capped backoff after errors', async () => {
    const store = useOrgStreamStore()
    const first = await connectTo(store, 'ticket-1')
    first.emitOpen()
    expect(store.connection).toBe('live')

    first.fail()
    await flush()
    expect(first.closed).toBe(true)
    expect(store.connection).toBe('reconnecting')
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(1)

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-2', expires_in: 30 })
    await vi.advanceTimersByTimeAsync(499)
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(1)
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(2)
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain('ticket=ticket-2')

    const second = FakeEventSource.instances[FakeEventSource.instances.length - 1]!
    second.fail()
    await flush()
    expect(store.connection).toBe('reconnecting')
    await vi.advanceTimersByTimeAsync(999)
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(2)
    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-3', expires_in: 30 })
    await vi.advanceTimersByTimeAsync(1)
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(3)
  })

  it('caps reconnect errors at a five second delay', async () => {
    const store = useOrgStreamStore()
    mockedOrgApi.createStreamTicket.mockRejectedValue(
      new ApiError({ code: 'NETWORK_ERROR' }),
    )

    store.connect('org-1', {})
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(1)

    for (const delay of [500, 1_000, 2_000, 4_000, 5_000, 5_000]) {
      const calls = mockedOrgApi.createStreamTicket.mock.calls.length
      await vi.advanceTimersByTimeAsync(delay - 1)
      expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(calls)
      await vi.advanceTimersByTimeAsync(1)
      await flush()
      expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(calls + 1)
    }
  })

  it('retries immediately when the browser comes back online or becomes visible', async () => {
    const store = useOrgStreamStore()
    const first = await connectTo(store, 'ticket-1')
    first.emitOpen()

    first.fail()
    await flush()
    expect(store.connection).toBe('reconnecting')

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-2', expires_in: 30 })
    window.dispatchEvent(new Event('online'))
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(2)
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain(
      'ticket=ticket-2',
    )

    const second = FakeEventSource.instances[FakeEventSource.instances.length - 1]!
    second.fail()
    await flush()

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-3', expires_in: 30 })
    document.dispatchEvent(new Event('visibilitychange'))
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(3)
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain(
      'ticket=ticket-3',
    )
  })

  it('keeps reconnecting when the auth refresh is temporarily deferred', async () => {
    const store = useOrgStreamStore()
    mockedOrgApi.createStreamTicket.mockRejectedValue(
      new ApiError({ code: 'SESSION_REFRESH_DELAYED', status: 401 }),
    )

    store.connect('org-1', {})
    await flush()

    expect(store.connection).toBe('reconnecting')
    expect(store.displayState).toBe('reconnecting')

    await vi.advanceTimersByTimeAsync(9_999)
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(1)

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-after-refresh', expires_in: 30 })
    await vi.advanceTimersByTimeAsync(1)
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(2)
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain(
      'ticket=ticket-after-refresh',
    )
  })

  it('stops reconnecting on terminal ticket errors and retries manually', async () => {
    const store = useOrgStreamStore()
    mockedOrgApi.createStreamTicket.mockRejectedValue(
      new ApiError({ code: 'NOT_FOUND', status: 404 }),
    )

    store.connect('org-1', {})
    await flush()

    expect(store.connection).toBe('disconnected')
    expect(store.displayState).toBe('disconnected')
    await vi.advanceTimersByTimeAsync(20_000)
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(1)

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'retry-ticket', expires_in: 30 })
    store.retry()
    await flush()
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(2)
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain('ticket=retry-ticket')
  })

  it('buffers events while paused, resumes newest-first and caps the buffer', async () => {
    const store = useOrgStreamStore()
    const source = await connectTo(store)
    source.emitOpen()

    source.emit('log', logEntry('log-1'))
    store.pause()
    expect(store.displayState).toBe('paused')
    source.emit('log', logEntry('log-2'))
    source.emit('log', logEntry('log-3'))
    source.emit('log', logEntry('log-2'))
    expect(store.logs.map((entry) => entry.id)).toEqual(['log-1'])
    expect(store.pendingCount).toBe(2)

    store.resume()
    expect(store.displayState).toBe('live')
    expect(store.pendingCount).toBe(0)
    expect(store.logs.map((entry) => entry.id)).toEqual(['log-3', 'log-2', 'log-1'])

    store.pause()

    for (let index = 0; index < MAX_LIVE_LOGS + 2; index += 1) {
      source.emit('log', logEntry(`bulk-${index}`))
    }

    expect(store.pendingCount).toBe(MAX_LIVE_LOGS)
    expect(store.dropped).toBe(true)

    store.resume()
    expect(store.logs).toHaveLength(MAX_LIVE_LOGS)
    expect(store.logs[0]?.id).toBe(`bulk-${MAX_LIVE_LOGS + 1}`)
    expect(store.logs[store.logs.length - 1]?.id).toBe(`bulk-2`)
  })

  it('changing filters clears logs, resets pause and reconnects with a fresh ticket', async () => {
    const store = useOrgStreamStore()
    const first = await connectTo(store, 'ticket-1')
    first.emitOpen()
    first.emit('log', logEntry('log-1'))
    store.pause()

    mockedOrgApi.createStreamTicket.mockResolvedValue({ ticket: 'ticket-filtered', expires_in: 30 })
    store.setFilters('org-1', { actions: ['malicious'], status: '4xx' })
    await flush()

    expect(first.closed).toBe(true)
    expect(store.paused).toBe(false)
    expect(store.logs).toEqual([])
    expect(store.connection).toBe('reconnecting')
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain('ticket=ticket-filtered')
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain('action=malicious')
    expect(FakeEventSource.instances[FakeEventSource.instances.length - 1]?.url).toContain('status=4xx')
  })

  it('reset closes the stream and clears pending reconnect timers', async () => {
    const store = useOrgStreamStore()
    const source = await connectTo(store)
    source.emitOpen()
    source.fail()
    await flush()
    const calls = mockedOrgApi.createStreamTicket.mock.calls.length

    store.reset()
    await vi.advanceTimersByTimeAsync(30_000)
    await flush()

    expect(source.closed).toBe(true)
    expect(store.connection).toBe('idle')
    expect(store.orgId).toBeNull()
    expect(store.logs).toEqual([])
    expect(mockedOrgApi.createStreamTicket).toHaveBeenCalledTimes(calls)
  })
})
