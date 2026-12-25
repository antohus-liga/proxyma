import { test, expect, type Page, type Route } from '@playwright/test'
import AxeBuilder from '@axe-core/playwright'

type OrgSummary = {
  id: string
  name: string
  role: 'owner' | 'co_owner' | 'member'
  state: string
}

type OrgDetail = {
  id: string
  name: string
  role: 'owner' | 'co_owner' | 'member'
  state: string
  proxy: {
    url: string | null
    last_heartbeat_at: string | null
    running_config_version: number | null
  }
  created_at: string
}

type ConfigBody = {
  version: number
  published_version: number | null
  applied_version: number | null
  status: 'applied' | 'pending' | 'rejected'
  updated_at: string
  updated_by: { user_id: string; display_name: string } | null
  rejection: { path: string; message: string }[] | null
  config: Record<string, unknown>
}

type ConfigState = {
  body: ConfigBody
  etag: string
}

type StreamSource = {
  url: string
  closed: boolean
}

type TestState = {
  user: {
    id: string
    email: string
    display_name: string
    is_platform_admin: boolean
  }
  orgs: OrgSummary[]
  details: Record<string, OrgDetail>
  configs: Record<string, ConfigState>
  ticketCounter: number
  createOrg?: (body: { name: string }) => OrgDetail | null
  handleConfigPut?: (route: Route, orgId: string, ifMatch: string | null) => Promise<void>
  handleValidate?: (route: Route, orgId: string) => Promise<void>
}

declare global {
  interface Window {
    __eventSources?: Array<{
      url: string
      closed: boolean
      emitStream?: (type: string, data: unknown) => void
      failStream?: () => void
    }>
    __emitStream?: (type: string, data: unknown) => void
    __failStream?: () => void
  }
}

const user = {
  id: 'user-1',
  email: 'ana@example.com',
  display_name: 'Ana',
  is_platform_admin: false,
}

const loginResponse = {
  access_token: 'access-token',
  token_type: 'Bearer',
  expires_in: 900,
  user,
}

function json(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return {
    status,
    contentType: 'application/json',
    headers,
    body: JSON.stringify(body),
  }
}

function problem(
  status: number,
  code: string,
  extra: Record<string, unknown> = {},
  headers: Record<string, string> = {},
) {
  return {
    status,
    contentType: 'application/problem+json',
    headers,
    body: JSON.stringify({
      type: 'about:blank',
      title: 'Request failed',
      status,
      detail: 'Request failed',
      instance: '/api/v1/orgs/org-1',
      code,
      ...extra,
    }),
  }
}

function defaultConfig(overrides: Partial<ConfigBody> = {}): ConfigBody {
  return {
    version: 1,
    published_version: 1,
    applied_version: null,
    status: 'pending',
    updated_at: '2026-10-18T14:40:00Z',
    updated_by: null,
    rejection: null,
    config: {
      client_ip: { source: 'connection' },
      trusted_ips: [],
      routes: [],
      rate_limit: { enabled: true, requests: 100, per: 'minute' },
    },
    ...overrides,
  }
}

function baseState(): TestState {
  return {
    user,
    orgs: [{ id: 'org-1', name: 'Acme', role: 'owner', state: 'STARTING' }],
    details: {
      'org-1': {
        id: 'org-1',
        name: 'Acme',
        role: 'owner',
        state: 'STARTING',
        proxy: {
          url: null,
          last_heartbeat_at: null,
          running_config_version: null,
        },
        created_at: '2026-10-18T14:30:00Z',
      },
    },
    configs: { 'org-1': { body: defaultConfig(), etag: '"1"' } },
    ticketCounter: 0,
  }
}

async function installFakeEventSource(page: Page) {
  await page.addInitScript(() => {
    class FakeEventSource {
      url: string
      onopen: ((event: Event) => void) | null = null
      onerror: ((event: Event) => void) | null = null
      closed = false
      private listeners = new Map<string, Array<(event: MessageEvent) => void>>()

      constructor(url: string) {
        this.url = String(url)
        window.__eventSources = window.__eventSources ?? []
        window.__eventSources.push(this)
        setTimeout(() => {
          if (!this.closed) {
            this.onopen?.(new Event('open'))
          }
        }, 0)
      }

      addEventListener(type: string, listener: (event: MessageEvent) => void) {
        const list = this.listeners.get(type) ?? []
        list.push(listener)
        this.listeners.set(type, list)
      }

      emitStream(type: string, data: unknown) {
        const payload = typeof data === 'string' ? data : JSON.stringify(data)

        for (const listener of this.listeners.get(type) ?? []) {
          listener({ data: payload } as MessageEvent)
        }
      }

      failStream() {
        this.onerror?.(new Event('error'))
      }

      close() {
        this.closed = true
      }
    }

    window.EventSource = FakeEventSource as unknown as typeof EventSource
    window.__emitStream = (type: string, data: unknown) => {
      const sources = (window.__eventSources ?? []).filter((source) => !source.closed)
      const current = sources.at(-1) ?? window.__eventSources?.at(-1)
      current?.emitStream?.(type, data)
    }
    window.__failStream = () => {
      const sources = (window.__eventSources ?? []).filter((source) => !source.closed)
      const current = sources.at(-1) ?? window.__eventSources?.at(-1)
      current?.failStream?.()
    }
  })
}

async function mockApp(page: Page, state: TestState) {
  await installFakeEventSource(page)

  await page.route('**/api/v1/auth/refresh', (route) =>
    route.fulfill(json({ ...loginResponse, user: state.user })),
  )
  await page.route('**/api/v1/auth/logout', (route) => route.fulfill({ status: 204, body: '' }))

  await page.route(/\/api\/v1\/orgs$/, async (route) => {
    if (route.request().method() === 'POST') {
      const body = route.request().postDataJSON() as { name: string }
      const detail = state.createOrg?.(body)

      if (detail) {
        state.orgs.push({
          id: detail.id,
          name: detail.name,
          role: detail.role,
          state: detail.state,
        })
        state.details[detail.id] = detail
        await route.fulfill(
          json(
            {
              id: detail.id,
              name: detail.name,
              role: detail.role,
              state: detail.state,
              created_at: detail.created_at,
            },
            201,
          ),
        )
        return
      }
    }

    await route.fulfill(json({ items: state.orgs }))
  })

  await page.route(/\/api\/v1\/orgs\/[^/]+$/, async (route) => {
    const orgId = new URL(route.request().url()).pathname.split('/')[4] ?? ''
    const detail = state.details[orgId]

    if (!detail) {
      await route.fulfill(problem(404, 'NOT_FOUND'))
      return
    }

    await route.fulfill(json(detail))
  })

  await page.route(/\/api\/v1\/orgs\/[^/]+\/config$/, async (route) => {
    const orgId = new URL(route.request().url()).pathname.split('/')[4] ?? ''
    const current = state.configs[orgId]

    if (!current) {
      await route.fulfill(problem(404, 'NOT_FOUND'))
      return
    }

    if (route.request().method() === 'GET') {
      await route.fulfill(json(current.body, 200, { etag: current.etag }))
      return
    }

    if (state.handleConfigPut) {
      await state.handleConfigPut(route, orgId, route.request().headers()['if-match'] ?? null)
      return
    }

    await route.fulfill(problem(500, 'INTERNAL_ERROR'))
  })

  await page.route(/\/api\/v1\/orgs\/[^/]+\/config\/validate$/, async (route) => {
    const orgId = new URL(route.request().url()).pathname.split('/')[4] ?? ''

    if (state.handleValidate) {
      await state.handleValidate(route, orgId)
      return
    }

    await route.fulfill(json({ valid: true, errors: [] }))
  })

  await page.route(/\/api\/v1\/orgs\/[^/]+\/stream\/ticket$/, async (route) => {
    state.ticketCounter += 1
    await route.fulfill(
      json({ ticket: `ticket-${state.ticketCounter}`, expires_in: 30 }),
    )
  })
}

async function streamSources(page: Page): Promise<StreamSource[]> {
  return page.evaluate(() =>
    (window.__eventSources ?? []).map((source) => ({
      url: source.url,
      closed: source.closed,
    })),
  )
}

test.describe('organisation shell and overview', () => {
  test('creates an organisation and follows live proxy and config status', async ({ page }) => {
    const state = baseState()
    state.orgs = []

    state.createOrg = (body) => ({
      id: 'org-1',
      name: body.name.trim(),
      role: 'owner',
      state: 'STARTING',
      proxy: { url: null, last_heartbeat_at: null, running_config_version: null },
      created_at: '2026-10-18T14:30:00Z',
    })

    await mockApp(page, state)
    await page.goto('/onboarding')

    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Create your organisation')
    await page.getByLabel(/^Organisation name/).fill('Acme')
    await page.getByRole('button', { name: 'Create organisation' }).click()

    await expect(page).toHaveURL(/\/orgs\/org-1\/overview$/)
    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Overview')
    await expect(page.getByText('Starting your proxy. This usually takes a few seconds.')).toBeVisible()
    await expect(page.locator('#org-switcher-select')).toHaveValue('org-1')
    await expect(
      page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Overview' }),
    ).toHaveAttribute('aria-current', 'page')
    await expect(page.getByText('Available after the proxy starts')).toBeVisible()

    state.details['org-1']!.state = 'ONLINE'
    state.details['org-1']!.proxy = {
      url: 'http://127.0.0.1:20017',
      last_heartbeat_at: '2026-10-18T14:35:12Z',
      running_config_version: 1,
    }
    await page.evaluate(() =>
      window.__emitStream?.('proxy_status', { state: 'ONLINE', running_config_version: 1 }),
    )

    await expect(page.getByText('Your proxy is online and forwarding traffic.')).toBeVisible()
    await expect(page.getByText('http://127.0.0.1:20017')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Copy proxy URL' })).toBeVisible()

    await page.evaluate(() =>
      window.__emitStream?.('config_status', { version: 1, status: 'applied' }),
    )
    await expect(page.getByText('v1 is live.')).toBeVisible()
    await expect(page.getByText('Applied', { exact: true }).first()).toBeVisible()
  })

  test('shows a not-found state for an org outside the membership list', async ({ page }) => {
    const state = baseState()
    await mockApp(page, state)
    await page.goto('/orgs/org-unknown/overview')

    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Page not found')
  })
})

test.describe('routes config editor', () => {
  test('validates, saves, handles live rejection and reloads a 412 conflict', async ({ page }) => {
    const state = baseState()
    state.configs['org-1'] = {
      body: defaultConfig({ version: 2, published_version: 2, applied_version: 1, status: 'pending' }),
      etag: '"2"',
    }
    state.details['org-1']!.state = 'ONLINE'

    let putHeaders: Record<string, string | undefined> = {}
    let putBody: unknown
    let saveCount = 0

    state.handleConfigPut = async (route, _orgId, _ifMatch) => {
      saveCount += 1
      putHeaders = route.request().headers()
      putBody = route.request().postDataJSON()

      if (saveCount === 1) {
        state.configs['org-1'] = {
          body: defaultConfig({
            version: 3,
            published_version: 2,
            applied_version: 1,
            status: 'pending',
            updated_by: { user_id: state.user.id, display_name: state.user.display_name },
          }),
          etag: '"3"',
        }
        await route.fulfill(json({ version: 3, status: 'pending' }, 202, { etag: '"3"' }))
        return
      }

      if (saveCount === 2) {
        state.configs['org-1'] = {
          body: defaultConfig({
            version: 4,
            published_version: 3,
            applied_version: 3,
            status: 'pending',
            updated_by: { user_id: state.user.id, display_name: state.user.display_name },
          }),
          etag: '"4"',
        }
        await route.fulfill(json({ version: 4, status: 'pending' }, 202, { etag: '"4"' }))
        return
      }

      state.configs['org-1'] = {
        body: defaultConfig({
          version: 5,
          published_version: 5,
          applied_version: 3,
          status: 'pending',
          updated_by: { user_id: 'user-2', display_name: 'Bo' },
        }),
        etag: '"5"',
      }
      await route.fulfill(
        problem(
          412,
          'PRECONDITION_FAILED',
          { current_version: 5 },
          { etag: '"5"' },
        ),
      )
    }

    state.handleValidate = async (route) => {
      const body = route.request().postDataJSON() as { config: { trusted_ips?: string[] } }

      if (body.config.trusted_ips?.includes('nope')) {
        await route.fulfill(
          json({
            valid: false,
            errors: [
              {
                path: '/trusted_ips/0',
                message: 'must be a valid IP address or CIDR range',
              },
            ],
          }),
        )
        return
      }

      await route.fulfill(json({ valid: true, errors: [] }))
    }

    await mockApp(page, state)
    await page.goto('/orgs/org-1/routes')

    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Routes')
    const editor = page.locator('#routes-config-json')
    await expect(editor).toHaveValue(/"client_ip": \{/)
    await expect(page.locator('.routes-statusline__version')).toHaveText('v2')

    await editor.fill('{ not json')
    await page.getByRole('button', { name: 'Validate' }).click()
    await expect(page.getByText(/not valid JSON/)).toBeVisible()

    await editor.fill(JSON.stringify({ trusted_ips: ['nope'], routes: [] }))
    await page.getByRole('button', { name: 'Validate' }).click()
    await expect(page.getByText('Validation problems')).toBeVisible()
    await expect(page.getByText('/trusted_ips/0')).toBeVisible()
    await expect(page.getByText('must be a valid IP address or CIDR range')).toBeVisible()

    await editor.fill(JSON.stringify({ trusted_ips: ['198.51.100.23'], routes: [] }, null, 2))
    await page.getByRole('button', { name: 'Validate' }).click()
    await expect(page.getByText('The configuration is valid.')).toBeVisible()

    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect.poll(() => putHeaders['if-match']).toBe('"2"')
    expect(putBody).toEqual({
      config: { trusted_ips: ['198.51.100.23'], routes: [] },
    })
    await expect(page.getByText('Saved. Waiting for your proxy to apply v3.')).toBeVisible()
    await expect(page.locator('.routes-statusline__version')).toHaveText('v3')

    await page.evaluate(() =>
      window.__emitStream?.('config_status', { version: 3, status: 'applied' }),
    )
    await expect(page.getByText('v3 is live.')).toBeVisible()
    await expect(page.getByText('Applied', { exact: true }).first()).toBeVisible()

    await editor.fill(JSON.stringify({ trusted_ips: [], routes: [] }, null, 2))
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText('Saved. Waiting for your proxy to apply v4.')).toBeVisible()

    await page.evaluate(() =>
      window.__emitStream?.('config_status', {
        version: 4,
        status: 'rejected',
        errors: [{ path: '/routes/0', message: 'bad route' }],
      }),
    )
    await expect(
      page.getByText('v4 was rejected. Your proxy is still running v3.'),
    ).toBeVisible()
    await expect(page.getByText('/routes/0')).toBeVisible()
    await expect(page.getByText('bad route')).toBeVisible()

    await editor.fill(JSON.stringify({ trusted_ips: ['203.0.113.10'], routes: [] }, null, 2))
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByRole('dialog')).toBeVisible()
    await expect(page.getByRole('heading', { name: 'Someone saved a newer config version' })).toBeVisible()
    await expect(page.getByText('Your draft is based on v4, but v5 is now the latest version.')).toBeVisible()

    await page.getByRole('button', { name: 'Review changes' }).click()
    await expect(page.getByText('Latest saved version (v5)')).toBeVisible()
    await expect(page.getByText('Your draft (based on v4)')).toBeVisible()

    await page.getByRole('button', { name: 'Reload latest' }).click()
    await expect(page.getByRole('dialog')).toHaveCount(0)
    await expect(page.locator('.routes-statusline__version')).toHaveText('v5')
    await expect(editor).toHaveValue(/"client_ip": \{/)
    await expect(editor).not.toHaveValue(/203\.0\.113\.10/)
  })

  test('keeps the draft and shows server validation errors on 422 and rate limits on 429', async ({ page }) => {
    const state = baseState()
    state.configs['org-1'] = {
      body: defaultConfig({ version: 2, published_version: 2, applied_version: 1 }),
      etag: '"2"',
    }
    let attempt = 0
    state.handleConfigPut = async (route) => {
      attempt += 1

      if (attempt === 1) {
        await route.fulfill(
          problem(422, 'VALIDATION_FAILED', {
            detail: 'The request has 1 problem.',
            errors: [{ path: '/routes/0/upstream/url', message: 'must be a valid http or https URL' }],
          }),
        )
        return
      }

      await route.fulfill(
        problem(429, 'RATE_LIMITED', {}, { 'retry-after': '2' }),
      )
    }

    await mockApp(page, state)
    await page.goto('/orgs/org-1/routes')
    const editor = page.locator('#routes-config-json')
    await editor.fill(JSON.stringify({ routes: [{ id: 'api' }] }, null, 2))
    await page.getByRole('button', { name: 'Save changes' }).click()

    await expect(page.getByText('Validation problems')).toBeVisible()
    await expect(page.getByText('/routes/0/upstream/url')).toBeVisible()
    await expect(editor).toHaveValue(/"id": "api"/)

    await editor.fill(JSON.stringify({ routes: [] }, null, 2))
    await page.getByRole('button', { name: 'Save changes' }).click()
    await expect(page.getByText(/Too many attempts\. Try again in \d+ seconds\./)).toBeVisible()
    await expect(page.getByRole('button', { name: 'Save changes' })).toBeDisabled()
  })
})

test.describe('live traffic', () => {
  test('shows live rows, pauses, resumes, filters and handles reconnect', async ({ page }) => {
    const state = baseState()
    await mockApp(page, state)
    await page.goto('/orgs/org-1/traffic')

    await expect(page.getByRole('heading', { level: 1 })).toHaveText('Traffic')
    await expect(page.getByRole('status').filter({ hasText: 'Live' }).first()).toBeVisible()

    const baseLog = {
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
    }

    await page.evaluate(
      ({ first, second }) => {
        window.__emitStream?.('log', first)
        window.__emitStream?.('log', second)
      },
      {
        first: { ...baseLog, id: 'log-1', path: '<img src=x onerror=alert(1)>' },
        second: { ...baseLog, id: 'log-2', method: 'POST', path: '/api/orders', status: 503, action: 'blocked', latency_ms: 1250 },
      },
    )

    await expect(page.locator('.traffic-table tbody tr')).toHaveCount(2)
    await expect(page.locator('.traffic-table tbody tr').first()).toContainText('/api/orders')
    await expect(page.locator('.traffic-table tbody tr').first()).toContainText('1.3 s')
    await expect(page.locator('.traffic-table tbody tr').first()).toContainText('Blocked')
    await expect(page.locator('.traffic-table tbody tr').nth(1)).toContainText('<img src=x onerror=alert(1)>')
    await expect(page.locator('.traffic-table img')).toHaveCount(0)

    await page.getByRole('button', { name: 'Pause live updates' }).click()
    await expect(page.getByRole('status').filter({ hasText: 'Paused' }).first()).toBeVisible()
    await page.evaluate(
      ({ third }) => window.__emitStream?.('log', third),
      { third: { ...baseLog, id: 'log-3', path: '/api/paused' } },
    )
    await expect(page.getByRole('button', { name: '1 new event' })).toBeVisible()
    await page.getByRole('button', { name: '1 new event' }).click()
    await expect(page.locator('.traffic-table tbody tr')).toHaveCount(3)
    await expect(page.locator('.traffic-table tbody tr').first()).toContainText('/api/paused')

    await page.getByRole('button', { name: 'Details: GET /api/paused' }).click()
    const dialog = page.getByRole('dialog')
    await expect(dialog.getByRole('heading', { name: 'Request details' })).toBeVisible()
    await expect(dialog.getByText('198.51.100.23')).toBeVisible()
    await expect(dialog.getByText('log-3')).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(page.getByRole('dialog')).toHaveCount(0)

    const beforeFilter = await streamSources(page)
    await page.getByLabel('Action').selectOption('blocked')
    await page.getByLabel('Status', { exact: true }).fill('5xx')
    await page.getByLabel('Client IP', { exact: true }).fill('198.51.100.23')
    await page.getByRole('button', { name: 'Apply filters' }).click()
    await expect(page).toHaveURL(/action=blocked/)
    await expect(page).toHaveURL(/status=5xx/)
    await expect(page).toHaveURL(/ip=198\.51\.100\.23/)
    await expect.poll(async () => (await streamSources(page)).length).toBeGreaterThan(beforeFilter.length)
    const filteredSource = (await streamSources(page)).at(-1)
    expect(filteredSource?.url).toContain('action=blocked')
    expect(filteredSource?.url).toContain('status=5xx')
    expect(filteredSource?.url).toContain('ticket=ticket-')

    await page.evaluate(
      ({ filtered }) => window.__emitStream?.('log', filtered),
      {
        filtered: {
          ...baseLog,
          id: 'log-filtered',
          path: '/filtered',
          status: 503,
          action: 'blocked',
        },
      },
    )
    await expect(page.locator('.traffic-table tbody tr')).toHaveCount(1)
    await expect(page.locator('.traffic-table tbody tr')).toContainText('/filtered')

    await page.getByRole('button', { name: 'Clear filters' }).click()
    await expect(page).toHaveURL(/\/orgs\/org-1\/traffic$/)

    await page.evaluate(() => window.__failStream?.())
    await expect(page.getByText('Live updates are unavailable')).toBeVisible()
    const beforeRetry = (await streamSources(page)).length
    await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible()
    await page.getByRole('button', { name: 'Try again' }).click()
    await expect.poll(async () => (await streamSources(page)).length).toBeGreaterThan(beforeRetry)
  })
})

test.describe('accessibility and responsiveness', () => {
  const paths = [
    '/orgs/org-1/overview',
    '/orgs/org-1/routes',
    '/orgs/org-1/traffic',
  ]

  for (const path of paths) {
    for (const theme of ['light', 'dark']) {
      test(`${path} has no accessibility violations in ${theme} mode`, async ({ page }) => {
        const state = baseState()
        state.details['org-1']!.state = 'ONLINE'
        await mockApp(page, state)
        await page.addInitScript((value) => localStorage.setItem('proxyma.theme', value), theme)
        await page.goto(path)
        await expect(page.getByRole('heading', { level: 1 })).toBeVisible()

        const results = await new AxeBuilder({ page }).exclude('.vue-devtools__anchor-btn').analyze()
        expect(results.violations).toEqual([])
      })
    }

    test(`${path} does not overflow at 320px`, async ({ page }) => {
      const state = baseState()
      state.details['org-1']!.state = 'ONLINE'
      await mockApp(page, state)
      await page.setViewportSize({ width: 320, height: 900 })
      await page.goto(path)
      await expect(page.getByRole('heading', { level: 1 })).toBeVisible()

      const widths = await page.evaluate(() => ({
        scrollWidth: document.documentElement.scrollWidth,
        clientWidth: document.documentElement.clientWidth,
      }))
      expect(widths.scrollWidth).toBeLessThanOrEqual(widths.clientWidth)
    })
  }
})
