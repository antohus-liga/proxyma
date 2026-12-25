export const API_BASE = '/api/v1'
const DEFAULT_TIMEOUT_MS = 15_000

export type User = {
  id: string
  email: string
  display_name: string
  is_platform_admin: boolean
}

export type LoginResponse = {
  access_token: string
  token_type: string
  expires_in: number
  user: User
}

export type ApiProblem = {
  type: string
  title: string
  status: number
  detail: string
  instance: string
  code: string
  errors?: { path: string; message: string }[]
  current_version?: number
}

export type ApiResponse<T> = {
  data: T
  status: number
  headers: Headers
  etag: string | null
}

export type RegisterInput = {
  email: string
  display_name: string
  password: string
}

export type LoginInput = {
  email: string
  password: string
}

export type RefreshOutcome = 'refreshed' | 'failed' | 'deferred'

type ApiAuthHooks = {
  getAccessToken: () => string | null
  refresh: () => Promise<RefreshOutcome>
  onAccountSuspended: () => void
}

let authHooks: ApiAuthHooks | null = null

export function configureApi(hooks: ApiAuthHooks) {
  authHooks = hooks
}

type RequestOptions = {
  method?: string
  body?: unknown
  timeoutMs?: number
  auth?: boolean
  headers?: Record<string, string>
}

/**
 * A rejected request. `code` is either a problem+json code or one of the
 * client-side codes `NETWORK_ERROR`, `TIMEOUT` and `SESSION_REFRESH_DELAYED`.
 */
export class ApiError extends Error {
  readonly code: string
  readonly status: number
  readonly problem: ApiProblem | null
  readonly retryAfterSeconds: number | null
  readonly etag: string | null

  constructor(options: {
    code: string
    status?: number
    problem?: ApiProblem | null
    retryAfterSeconds?: number | null
    etag?: string | null
  }) {
    super(options.problem?.detail || options.code)
    this.name = 'ApiError'
    this.code = options.code
    this.status = options.status ?? options.problem?.status ?? 0
    this.problem = options.problem ?? null
    this.retryAfterSeconds = options.retryAfterSeconds ?? null
    this.etag = options.etag ?? null
  }
}

export function asApiError(error: unknown): ApiError {
  if (error instanceof ApiError) {
    return error
  }

  return new ApiError({ code: 'UNKNOWN' })
}

async function readProblem(response: Response): Promise<ApiProblem | null> {
  const contentType = response.headers.get('content-type')

  if (!contentType?.includes('application/problem+json')) {
    return null
  }

  try {
    return (await response.json()) as ApiProblem
  } catch {
    return null
  }
}

function readRetryAfter(response: Response): number | null {
  // `RateLimit-Reset` is a budget header sent on every auth response. Only a
  // `Retry-After` on a 429 tells the client it must wait before trying again.
  if (response.status !== 429) {
    return null
  }

  const header = response.headers.get('retry-after')

  if (!header) {
    return null
  }

  const seconds = Number.parseInt(header, 10)
  return Number.isFinite(seconds) && seconds >= 0 ? seconds : null
}

async function requestWithMeta<T>(
  path: string,
  options: RequestOptions = {},
  retriedAfterRefresh = false,
): Promise<ApiResponse<T>> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_TIMEOUT_MS)
  const token = options.auth === false ? null : (authHooks?.getAccessToken() ?? null)

  try {
    const response = await fetch(`${API_BASE}${path}`, {
      method: options.method ?? 'GET',
      credentials: 'include',
      headers: {
        Accept: 'application/json',
        ...(options.body === undefined ? {} : { 'Content-Type': 'application/json' }),
        ...options.headers,
        ...(token === null ? {} : { Authorization: `Bearer ${token}` }),
      },
      body: options.body === undefined ? undefined : JSON.stringify(options.body),
      signal: controller.signal,
    })

    if (!response.ok) {
      const problem = await readProblem(response)
      const etag = response.headers.get('etag')
      const error = new ApiError({
        code: problem?.code ?? 'UNKNOWN',
        status: response.status,
        problem,
        retryAfterSeconds: readRetryAfter(response),
        etag,
      })

      if (response.status === 401 && options.auth !== false && !retriedAfterRefresh && authHooks) {
        const outcome = await authHooks.refresh()

        if (outcome === 'refreshed') {
          return requestWithMeta<T>(path, options, true)
        }

        if (outcome === 'deferred') {
          throw new ApiError({
            code: 'SESSION_REFRESH_DELAYED',
            status: 401,
            problem,
            etag,
          })
        }
      }

      if (error.code === 'ACCOUNT_SUSPENDED') {
        authHooks?.onAccountSuspended()
      }

      throw error
    }

    if (response.status === 204) {
      return {
        data: undefined as T,
        status: response.status,
        headers: response.headers,
        etag: response.headers.get('etag'),
      }
    }

    return {
      data: (await response.json()) as T,
      status: response.status,
      headers: response.headers,
      etag: response.headers.get('etag'),
    }
  } catch (error) {
    if (error instanceof ApiError) {
      throw error
    }

    if (error instanceof Error && error.name === 'AbortError') {
      throw new ApiError({ code: 'TIMEOUT' })
    }

    throw new ApiError({ code: 'NETWORK_ERROR' })
  } finally {
    clearTimeout(timer)
  }
}

async function request<T>(
  path: string,
  options: RequestOptions = {},
  retriedAfterRefresh = false,
): Promise<T> {
  return (await requestWithMeta<T>(path, options, retriedAfterRefresh)).data
}

/**
 * Authenticated JSON request used by feature API modules.
 */
export function apiRequest<T>(path: string, options: RequestOptions = {}): Promise<T> {
  return request<T>(path, { auth: true, ...options })
}

/**
 * Authenticated JSON request that also exposes response metadata such as the
 * config version ETag and HTTP status.
 */
export function apiRequestWithMeta<T>(
  path: string,
  options: RequestOptions = {},
): Promise<ApiResponse<T>> {
  return requestWithMeta<T>(path, { auth: true, ...options })
}

export const api = {
  register(input: RegisterInput): Promise<User> {
    return request<User>('/auth/register', { method: 'POST', body: input, auth: false })
  },

  login(input: LoginInput): Promise<LoginResponse> {
    return request<LoginResponse>('/auth/login', { method: 'POST', body: input, auth: false })
  },

  refresh(): Promise<LoginResponse> {
    return request<LoginResponse>('/auth/refresh', { method: 'POST', auth: false })
  },

  logout(): Promise<void> {
    return request<void>('/auth/logout', { method: 'POST', auth: false })
  },
}
