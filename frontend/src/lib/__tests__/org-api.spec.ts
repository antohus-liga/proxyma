import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../api'
import { buildStreamUrl, orgApi } from '../org-api'

const fetchMock = vi.fn<typeof fetch>()

function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  })
}

describe('orgApi', () => {
  beforeEach(() => {
    fetchMock.mockReset()
    vi.stubGlobal('fetch', fetchMock)
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('reads the config ETag and falls back to the version when absent', async () => {
    const config = {
      version: 4,
      published_version: 4,
      applied_version: 3,
      status: 'pending',
      updated_at: '2026-10-18T14:40:00Z',
      updated_by: null,
      rejection: null,
      config: {},
    }

    fetchMock.mockResolvedValueOnce(jsonResponse(config, 200, { etag: '"4"' }))
    await expect(orgApi.getConfig('org-1')).resolves.toMatchObject({
      etag: '"4"',
      config,
    })

    fetchMock.mockResolvedValueOnce(jsonResponse(config))
    await expect(orgApi.getConfig('org-1')).resolves.toMatchObject({ etag: '"4"' })
  })

  it('sends If-Match and returns the updated ETag and HTTP status', async () => {
    fetchMock.mockResolvedValue(
      jsonResponse({ version: 5, status: 'pending' }, 202, { etag: '"5"' }),
    )

    const result = await orgApi.updateConfig(
      'org-1',
      { routes: [], rate_limit: { enabled: true } },
      '"4"',
    )

    expect(result).toEqual({
      httpStatus: 202,
      body: { version: 5, status: 'pending' },
      etag: '"5"',
    })
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/orgs/org-1/config',
      expect.objectContaining({
        method: 'PUT',
        headers: expect.objectContaining({ 'If-Match': '"4"' }),
        body: JSON.stringify({
          config: { routes: [], rate_limit: { enabled: true } },
        }),
      }),
    )
  })

  it('exposes current_version and ETag from a config conflict', async () => {
    fetchMock.mockResolvedValue(
      new Response(
        JSON.stringify({
          type: 'about:blank',
          title: 'Precondition Failed',
          status: 412,
          detail: 'The config was changed by someone else.',
          instance: '/api/v1/orgs/org-1/config',
          code: 'PRECONDITION_FAILED',
          current_version: 6,
        }),
        {
          status: 412,
          headers: {
            'content-type': 'application/problem+json',
            etag: '"6"',
          },
        },
      ),
    )

    const error = await orgApi.updateConfig('org-1', {}, '"4"').catch((cause: unknown) => cause)

    expect(error).toBeInstanceOf(ApiError)
    expect(error).toMatchObject({
      code: 'PRECONDITION_FAILED',
      status: 412,
      etag: '"6"',
      problem: { current_version: 6 },
    })
  })

  it('builds stream URLs with ticket and repeatable filters', () => {
    expect(
      buildStreamUrl('org/1', 'ticket value', {
        actions: ['blocked', 'rate_limited'],
        ip: ' 198.51.100.23 ',
        status: '5xx',
      }),
    ).toBe(
      '/api/v1/orgs/org%2F1/stream?ticket=ticket+value&action=blocked&action=rate_limited&ip=198.51.100.23&status=5xx',
    )

    expect(buildStreamUrl('org-1', 't')).toBe('/api/v1/orgs/org-1/stream?ticket=t')
  })

  it('posts validation requests without changing the config', async () => {
    fetchMock.mockResolvedValue(
      jsonResponse({
        valid: false,
        errors: [{ path: '/trusted_ips/0', message: 'must be a valid IP address or CIDR range' }],
      }),
    )

    await orgApi.validateConfig('org-1', { trusted_ips: ['nope'] })

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/orgs/org-1/config/validate',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({ config: { trusted_ips: ['nope'] } }),
      }),
    )
  })
})
