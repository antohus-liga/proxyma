import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { orgApi, type OrgDetail, type OrgSummary, type ProxyStatusEvent } from '@/lib/org-api'
import { asApiError, type ApiError } from '@/lib/api'

type LoadStatus = 'idle' | 'loading' | 'ready' | 'error'

export const useOrganisationsStore = defineStore('organisations', () => {
  const items = ref<OrgSummary[]>([])
  const details = ref<Record<string, OrgDetail>>({})
  const status = ref<LoadStatus>('idle')
  const error = ref<ApiError | null>(null)
  const detailErrors = ref<Record<string, ApiError>>({})

  let loadPromise: Promise<void> | null = null

  const hasOrganisations = computed(() => items.value.length > 0)

  async function load(force = false): Promise<void> {
    if (!force && status.value === 'ready') {
      return
    }

    if (!force && loadPromise) {
      return loadPromise
    }

    status.value = 'loading'
    error.value = null

    loadPromise = (async () => {
      try {
        items.value = await orgApi.list()
        status.value = 'ready'
      } catch (cause) {
        error.value = asApiError(cause)
        status.value = 'error'
      } finally {
        loadPromise = null
      }
    })()

    return loadPromise
  }

  async function create(name: string): Promise<OrgSummary> {
    const created = await orgApi.create({ name: name.trim() })
    const summary: OrgSummary = {
      id: created.id,
      name: created.name,
      role: created.role,
      state: created.state,
    }

    if (!items.value.some((item) => item.id === summary.id)) {
      items.value = [...items.value, summary]
    }

    status.value = 'ready'
    return summary
  }

  async function loadDetail(orgId: string, force = false): Promise<OrgDetail> {
    if (!force && details.value[orgId]) {
      return details.value[orgId]
    }

    delete detailErrors.value[orgId]

    try {
      const detail = await orgApi.get(orgId)
      details.value = { ...details.value, [orgId]: detail }
      items.value = items.value.map((item) =>
        item.id === orgId
          ? {
              ...item,
              name: detail.name,
              role: detail.role,
              state: detail.state,
            }
          : item,
      )
      return detail
    } catch (cause) {
      const apiError = asApiError(cause)
      detailErrors.value = { ...detailErrors.value, [orgId]: apiError }
      throw apiError
    }
  }

  function applyProxyStatus(orgId: string, event: ProxyStatusEvent) {
    const current = details.value[orgId]

    if (current) {
      details.value = {
        ...details.value,
        [orgId]: {
          ...current,
          state: event.state,
          proxy: {
            ...current.proxy,
            running_config_version:
              event.running_config_version !== undefined
                ? event.running_config_version
                : current.proxy.running_config_version,
          },
        },
      }
    }

    items.value = items.value.map((item) =>
      item.id === orgId ? { ...item, state: event.state } : item,
    )
  }

  function findSummary(orgId: string): OrgSummary | undefined {
    return items.value.find((item) => item.id === orgId)
  }

  function landingPath(): string {
    const first = items.value[0]
    return first ? `/orgs/${first.id}/overview` : '/onboarding'
  }

  function reset() {
    items.value = []
    details.value = {}
    detailErrors.value = {}
    status.value = 'idle'
    error.value = null
    loadPromise = null
  }

  return {
    items,
    details,
    status,
    error,
    detailErrors,
    hasOrganisations,
    load,
    create,
    loadDetail,
    applyProxyStatus,
    findSummary,
    landingPath,
    reset,
  }
})
