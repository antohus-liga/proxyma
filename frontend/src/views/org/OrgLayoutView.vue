<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import { RouterView } from 'vue-router'
import AppShell from '@/components/layout/AppShell.vue'
import NotFoundContent from '@/components/layout/NotFoundContent.vue'
import PxButton from '@/components/ui/PxButton.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import PxPageHeader from '@/components/ui/PxPageHeader.vue'
import PxSkeleton from '@/components/ui/PxSkeleton.vue'
import { useApiErrorMessage } from '@/composables/useApiErrorMessage'
import { asApiError, type ApiError } from '@/lib/api'
import { isNotFoundError } from '@/lib/api-errors'
import { useOrganisationsStore } from '@/stores/organisations'
import { useOrgStreamStore } from '@/stores/org-stream'

const { t } = useI18n()
const route = useRoute()
const organisations = useOrganisationsStore()
const stream = useOrgStreamStore()
const { messageFor } = useApiErrorMessage()

const orgId = computed(() => (typeof route.params.orgId === 'string' ? route.params.orgId : ''))
const detail = computed(() => (orgId.value ? organisations.details[orgId.value] ?? null : null))
const loading = ref(false)
const error = ref<ApiError | null>(null)
const notFound = ref(false)

async function focusPageHeading() {
  await nextTick()
  const heading = document.querySelector<HTMLElement>('#main-content h1')

  if (heading) {
    heading.tabIndex = -1
    heading.focus({ preventScroll: true })
  }
}

async function load(force = true) {
  if (!orgId.value) {
    notFound.value = true
    return
  }

  const hadDetail = Boolean(detail.value)
  loading.value = true
  error.value = null
  notFound.value = false

  try {
    await organisations.loadDetail(orgId.value, force)

    if (orgId.value) {
      stream.ensureConnected(orgId.value)
    }

    if (!hadDetail) {
      await focusPageHeading()
    }
  } catch (cause) {
    const apiError = asApiError(cause)

    if (isNotFoundError(apiError)) {
      notFound.value = true
      await focusPageHeading()
      return
    }

    error.value = apiError
    await focusPageHeading()
  } finally {
    loading.value = false
  }
}

watch(
  orgId,
  (nextOrgId) => {
    if (!nextOrgId) {
      return
    }

    stream.ensureConnected(nextOrgId)
    void load(true)
  },
  { immediate: true },
)

watch(
  () => stream.proxyStatusEvent,
  (event) => {
    if (!event || !orgId.value || !organisations.findSummary(orgId.value)) {
      return
    }

    organisations.applyProxyStatus(orgId.value, event)
    void organisations.loadDetail(orgId.value, true).catch(() => {})
  },
)

onBeforeUnmount(() => {
  stream.reset()
})
</script>

<template>
  <AppShell context="app">
    <NotFoundContent
      v-if="notFound"
      back-to="/onboarding"
      :back-label="t('orgs.onboarding.title')"
    />

    <div v-else-if="error" class="org-layout__error">
      <PxPageHeader
        :title="organisations.findSummary(orgId)?.name ?? t('overview.title')"
        :description="t('overview.loadErrorTitle')"
      />
      <PxNotice tone="danger" :title="t('overview.loadErrorTitle')" role="alert">
        <p>{{ messageFor(error) }}</p>
        <PxButton class="org-layout__retry" variant="secondary" size="sm" @click="load(true)">
          {{ t('common.retry') }}
        </PxButton>
      </PxNotice>
    </div>

    <div v-else-if="loading && !detail" class="px-page-stack" aria-busy="true">
      <PxSkeleton width="220px" height="32px" />
      <PxSkeleton height="148px" />
      <PxSkeleton height="220px" />
    </div>

    <RouterView v-else-if="detail" />
  </AppShell>
</template>

<style scoped>
.org-layout__error {
  max-width: var(--px-form-max);
}

.org-layout__retry {
  margin-block-start: var(--px-space-3);
}
</style>
