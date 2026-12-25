import { API_BASE, apiRequest, apiRequestWithMeta } from './api'

export const ORG_STATES = ['CREATING', 'STARTING', 'ONLINE', 'OFFLINE', 'DELETING'] as const
export const ORG_ROLES = ['owner', 'co_owner', 'member'] as const
export const CONFIG_STATUSES = ['applied', 'pending', 'rejected'] as const
export const LOG_ACTIONS = ['allowed', 'rate_limited', 'blocked', 'malicious'] as const

export type OrgState = (typeof ORG_STATES)[number]
export type OrgRole = (typeof ORG_ROLES)[number]
export type ConfigStatus = (typeof CONFIG_STATUSES)[number]
export type LogAction = (typeof LOG_ACTIONS)[number]

export type JsonObject = Record<string, unknown>

export type OrgSummary = {
  id: string
  name: string
  role: OrgRole
  state: OrgState
}

export type OrgListResponse = {
  items: OrgSummary[]
}

export type OrgResponse = {
  id: string
  name: string
  role: OrgRole
  state: OrgState
  created_at: string
}

export type OrgProxy = {
  url: string | null
  last_heartbeat_at: string | null
  running_config_version: number | null
}

export type OrgDetail = {
  id: string
  name: string
  role: OrgRole
  state: OrgState
  proxy: OrgProxy
  created_at: string
}

export type ConfigValidationError = {
  path: string
  message: string
}

export type OrgConfigUpdatedBy = {
  user_id: string
  display_name: string
}

export type OrgConfig = {
  version: number
  published_version: number | null
  applied_version: number | null
  status: ConfigStatus
  updated_at: string
  updated_by: OrgConfigUpdatedBy | null
  rejection: ConfigValidationError[] | null
  config: JsonObject
}

export type OrgConfigWithMeta = {
  config: OrgConfig
  etag: string
}

export type OrgConfigUpdateResponse = {
  version: number
  status: ConfigStatus
}

export type OrgConfigSaveResult = {
  httpStatus: number
  body: OrgConfigUpdateResponse
  etag: string
}

export type OrgConfigValidationResponse = {
  valid: boolean
  errors: ConfigValidationError[]
}

export type StreamTicket = {
  ticket: string
  expires_in: number
}

export type StreamLogFilters = {
  actions?: LogAction[]
  ip?: string
  status?: string
}

export type LogEntry = {
  id: string
  timestamp: string
  client_ip: string
  method: string
  path: string
  status: number
  upstream: string
  latency_ms: number
  action: LogAction
  rule: string
  config_version: number
}

export type ConfigStatusEvent = {
  version: number
  status: ConfigStatus
  errors?: ConfigValidationError[]
}

export type ProxyStatusEvent = {
  state: 'ONLINE' | 'OFFLINE'
  running_config_version?: number | null
}

function orgPath(orgId: string, suffix = ''): string {
  return `/orgs/${encodeURIComponent(orgId)}${suffix}`
}

function etagFor(etag: string | null, version: number): string {
  return etag ?? `"${version}"`
}

export function buildStreamUrl(
  orgId: string,
  ticket: string,
  filters: StreamLogFilters = {},
): string {
  const params = new URLSearchParams()
  params.set('ticket', ticket)

  for (const action of filters.actions ?? []) {
    params.append('action', action)
  }

  const ip = filters.ip?.trim()

  if (ip) {
    params.set('ip', ip)
  }

  const status = filters.status?.trim()

  if (status) {
    params.set('status', status)
  }

  return `${API_BASE}${orgPath(orgId, '/stream')}?${params.toString()}`
}

export const orgApi = {
  async list(): Promise<OrgSummary[]> {
    const response = await apiRequest<OrgListResponse>('/orgs')
    return response.items
  },

  create(input: { name: string }): Promise<OrgResponse> {
    return apiRequest<OrgResponse>('/orgs', { method: 'POST', body: input })
  },

  get(orgId: string): Promise<OrgDetail> {
    return apiRequest<OrgDetail>(orgPath(orgId))
  },

  async getConfig(orgId: string): Promise<OrgConfigWithMeta> {
    const response = await apiRequestWithMeta<OrgConfig>(orgPath(orgId, '/config'))
    return {
      config: response.data,
      etag: etagFor(response.etag, response.data.version),
    }
  },

  async updateConfig(
    orgId: string,
    config: JsonObject,
    ifMatch: string,
  ): Promise<OrgConfigSaveResult> {
    const response = await apiRequestWithMeta<OrgConfigUpdateResponse>(
      orgPath(orgId, '/config'),
      {
        method: 'PUT',
        headers: { 'If-Match': ifMatch },
        body: { config },
      },
    )

    return {
      httpStatus: response.status,
      body: response.data,
      etag: etagFor(response.etag, response.data.version),
    }
  },

  validateConfig(orgId: string, config: JsonObject): Promise<OrgConfigValidationResponse> {
    return apiRequest<OrgConfigValidationResponse>(orgPath(orgId, '/config/validate'), {
      method: 'POST',
      body: { config },
    })
  },

  createStreamTicket(orgId: string): Promise<StreamTicket> {
    return apiRequest<StreamTicket>(orgPath(orgId, '/stream/ticket'), { method: 'POST' })
  },
}
