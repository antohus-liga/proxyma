<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import ConfigConflictDialog from '@/components/org/ConfigConflictDialog.vue'
import PxButton from '@/components/ui/PxButton.vue'
import PxField from '@/components/ui/PxField.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import PxPageHeader from '@/components/ui/PxPageHeader.vue'
import PxPanel from '@/components/ui/PxPanel.vue'
import PxSkeleton from '@/components/ui/PxSkeleton.vue'
import PxStatusBadge from '@/components/ui/PxStatusBadge.vue'
import PxTextarea from '@/components/ui/PxTextarea.vue'
import { useApiErrorMessage } from '@/composables/useApiErrorMessage'
import { useFormatters } from '@/composables/useFormatters'
import { useRetryCountdown } from '@/composables/useRetryCountdown'
import { asApiError, type ApiError } from '@/lib/api'
import { isPreconditionConflict } from '@/lib/api-errors'
import {
  orgApi,
  type ConfigValidationError,
  type JsonObject,
  type OrgConfig,
} from '@/lib/org-api'
import { useAuthStore } from '@/stores/auth'
import { useOrgStreamStore } from '@/stores/org-stream'

type Notice = {
  tone: 'success' | 'danger' | 'info' | 'warning'
  key: string
  params?: Record<string, string | number>
}

type ConflictState = {
  baseVersion: number
  currentVersion: number
  latest: OrgConfig | null
  latestEtag: string | null
  loading: boolean
  loadError: boolean
  showComparison: boolean
}

const { t } = useI18n()
const route = useRoute()
const auth = useAuthStore()
const stream = useOrgStreamStore()
const { messageFor } = useApiErrorMessage()
const { formatDateTime } = useFormatters()
const {
  seconds: retrySeconds,
  isBlocked: retryBlocked,
  start: startRetryCountdown,
  stop: stopRetryCountdown,
} = useRetryCountdown()

const orgId = computed(() => (typeof route.params.orgId === 'string' ? route.params.orgId : ''))
const configInfo = ref<OrgConfig | null>(null)
const etag = ref<string | null>(null)
const draft = ref('')
const savedText = ref('')
const fieldError = ref<string | null>(null)
const loading = ref(false)
const loadError = ref<ApiError | null>(null)
const saving = ref(false)
const validating = ref(false)
const validationState = ref<'idle' | 'valid' | 'invalid'>('idle')
const validationErrors = ref<ConfigValidationError[]>([])
const notice = ref<Notice | null>(null)
const formError = ref<ApiError | null>(null)
const conflict = shallowRef<ConflictState | null>(null)
const conflictOpen = ref(false)
const formAlert = ref<HTMLElement | null>(null)
const validationSummary = ref<HTMLElement | null>(null)

let blurTimer: ReturnType<typeof setTimeout> | null = null
let validationRun = 0

const dirty = computed(() => draft.value !== savedText.value)
const stale = computed(() => conflict.value !== null)
const saveDisabled = computed(
  () => !dirty.value || saving.value || validating.value || retryBlocked.value || stale.value,
)
const runningVersion = computed(() => {
  const value = configInfo.value?.applied_version
  return value != null ? `v${value}` : t('overview.proxy.notAvailable')
})
const formErrorMessage = computed(() => {
  if (!formError.value) {
    return ''
  }

  if (formError.value.code === 'RATE_LIMITED' || formError.value.status === 429) {
    return t('errors.RATE_LIMITED', { seconds: retrySeconds.value })
  }

  return messageFor(formError.value)
})

watch(retrySeconds, (seconds) => {
  if (seconds === 0 && formError.value?.code === 'RATE_LIMITED') {
    formError.value = null
  }
})

function formatConfig(value: JsonObject): string {
  return JSON.stringify(value, null, 2) ?? '{}'
}

function runningLabel(config: OrgConfig): string {
  return config.applied_version != null
    ? `v${config.applied_version}`
    : t('overview.proxy.notAvailable')
}

function versionFromEtag(value: string | null): number | null {
  if (!value) {
    return null
  }

  const parsed = Number.parseInt(value.replace(/^W\//, '').replace(/"/g, ''), 10)
  return Number.isFinite(parsed) ? parsed : null
}

function applyLoaded(config: OrgConfig, nextEtag: string, preserveDraft: boolean) {
  cancelBlurValidation()
  invalidateValidation()
  configInfo.value = config
  etag.value = nextEtag
  const formatted = formatConfig(config.config)
  savedText.value = formatted

  if (!preserveDraft) {
    draft.value = formatted
    fieldError.value = null
    validationErrors.value = []
    validationState.value = 'idle'
  }
}

async function loadConfig() {
  if (!orgId.value) {
    return
  }

  loading.value = true
  loadError.value = null
  notice.value = null
  formError.value = null

  try {
    const result = await orgApi.getConfig(orgId.value)
    applyLoaded(result.config, result.etag, false)
    conflict.value = null
    conflictOpen.value = false
  } catch (cause) {
    loadError.value = asApiError(cause)
  } finally {
    loading.value = false
  }
}

watch(
  orgId,
  () => {
    configInfo.value = null
    etag.value = null
    draft.value = ''
    savedText.value = ''
    conflict.value = null
    conflictOpen.value = false
    validationErrors.value = []
    validationState.value = 'idle'
    fieldError.value = null
    formError.value = null
    notice.value = null
    stopRetryCountdown()
    void loadConfig()
  },
  { immediate: true },
)

watch(
  () => stream.configStatusEvent,
  (received) => {
    if (!received || !orgId.value) {
      return
    }

    const current = configInfo.value

    if (!current) {
      return
    }

    if (received.version < current.version) {
      return
    }

    if (received.version > current.version) {
      if (conflictOpen.value) {
        return
      }

      if (!dirty.value) {
        void loadConfig()
      } else {
        conflict.value = {
          baseVersion: current.version,
          currentVersion: received.version,
          latest: null,
          latestEtag: null,
          loading: true,
          loadError: false,
          showComparison: false,
        }
        conflictOpen.value = true
        void loadConflictLatest()
      }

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
        params: { version: received.version, running: runningLabel(current) },
      }
    }
  },
)

function parseDraft(): { ok: true; value: JsonObject } | { ok: false; message: string } {
  if (!draft.value.trim()) {
    return { ok: false, message: t('routes.editor.mustBeObject') }
  }

  try {
    const value = JSON.parse(draft.value) as unknown

    if (value === null || typeof value !== 'object' || Array.isArray(value)) {
      return { ok: false, message: t('routes.editor.mustBeObject') }
    }

    return { ok: true, value: value as JsonObject }
  } catch (cause) {
    const detail = cause instanceof Error ? cause.message : String(cause)
    return {
      ok: false,
      message: t('routes.editor.parseError', { message: detail }),
    }
  }
}

async function focusEditor() {
  await nextTick()
  document.getElementById('routes-config-json')?.focus()
}

async function focusValidation() {
  await nextTick()
  validationSummary.value?.focus()
}

async function focusFormAlert() {
  await nextTick()
  formAlert.value?.focus()
}

function cancelBlurValidation() {
  if (blurTimer !== null) {
    clearTimeout(blurTimer)
    blurTimer = null
  }
}

function invalidateValidation() {
  validationRun += 1
  validating.value = false
}

function onInput() {
  fieldError.value = null
  validationState.value = 'idle'
  validationErrors.value = []
  invalidateValidation()

  if (conflict.value && conflictOpen.value) {
    return
  }

  if (formError.value && formError.value.code !== 'RATE_LIMITED') {
    formError.value = null
  }
}

function onBlur(event?: FocusEvent) {
  const target = event?.relatedTarget as HTMLElement | null

  if (target?.closest('button')) {
    return
  }

  cancelBlurValidation()

  blurTimer = setTimeout(() => {
    blurTimer = null

    if (dirty.value && !saving.value && !validating.value && !stale.value) {
      void onValidate(false)
    }
  }, 0)
}

async function onFormat() {
  if (saving.value || validating.value) {
    return
  }

  cancelBlurValidation()
  invalidateValidation()
  const parsed = parseDraft()

  if (!parsed.ok) {
    fieldError.value = parsed.message
    validationState.value = 'idle'
    validationErrors.value = []
    await focusEditor()
    return
  }

  draft.value = formatConfig(parsed.value)
  fieldError.value = null
  validationState.value = 'idle'
  validationErrors.value = []
}

async function onValidate(focusOnError: boolean) {
  if (!configInfo.value || saving.value || validating.value) {
    return
  }

  const parsed = parseDraft()

  if (!parsed.ok) {
    fieldError.value = parsed.message
    validationState.value = 'idle'
    validationErrors.value = []
    await focusEditor()
    return
  }

  fieldError.value = null
  formError.value = null
  const run = ++validationRun
  validating.value = true

  try {
    const response = await orgApi.validateConfig(orgId.value, parsed.value)

    if (run !== validationRun) {
      return
    }

    if (response.valid) {
      validationErrors.value = []
      validationState.value = 'valid'
      return
    }

    validationErrors.value = response.errors
    validationState.value = 'invalid'

    if (focusOnError) {
      await focusValidation()
    }
  } catch (cause) {
    if (run !== validationRun) {
      return
    }

    formError.value = asApiError(cause)
    await focusFormAlert()
  } finally {
    if (run === validationRun) {
      validating.value = false
    }
  }
}

function openConflict(error: ApiError) {
  const current = configInfo.value
  const baseVersion = current?.version ?? 0
  const currentVersion =
    error.problem?.current_version ?? versionFromEtag(error.etag) ?? baseVersion

  conflict.value = {
    baseVersion,
    currentVersion,
    latest: null,
    latestEtag: null,
    loading: true,
    loadError: false,
    showComparison: false,
  }
  conflictOpen.value = true
  void loadConflictLatest()
}

async function loadConflictLatest(showComparison = conflict.value?.showComparison ?? false) {
  const active = conflict.value

  if (!active) {
    return
  }

  conflict.value = {
    ...active,
    loading: true,
    loadError: false,
    showComparison: active.showComparison || showComparison,
  }

  try {
    const result = await orgApi.getConfig(orgId.value)

    if (!conflict.value) {
      return
    }

    conflict.value = {
      ...conflict.value,
      currentVersion: result.config.version,
      latest: result.config,
      latestEtag: result.etag,
      loading: false,
      loadError: false,
    }
  } catch {
    if (conflict.value) {
      conflict.value = {
        ...conflict.value,
        loading: false,
        loadError: true,
      }
    }
  }
}

async function reviewConflict() {
  if (!conflict.value) {
    return
  }

  conflictOpen.value = true

  if (!conflict.value.latest || conflict.value.loadError) {
    await loadConflictLatest(true)
  } else if (!conflict.value.showComparison) {
    conflict.value = { ...conflict.value, showComparison: true }
  }
}

async function reloadLatest() {
  if (!conflict.value) {
    return
  }

  if (!conflict.value.latest || conflict.value.loadError) {
    await loadConflictLatest(conflict.value.showComparison)
  }

  const resolved = conflict.value

  if (!resolved?.latest || !resolved.latestEtag) {
    return
  }

  applyLoaded(resolved.latest, resolved.latestEtag, false)
  conflict.value = null
  conflictOpen.value = false
  notice.value = null
  formError.value = null
}

async function onSave() {
  if (saveDisabled.value || !configInfo.value) {
    return
  }

  cancelBlurValidation()
  invalidateValidation()
  formError.value = null
  notice.value = null

  const parsed = parseDraft()

  if (!parsed.ok) {
    fieldError.value = parsed.message
    validationState.value = 'idle'
    validationErrors.value = []
    await focusEditor()
    return
  }

  fieldError.value = null
  saving.value = true

  try {
    const result = await orgApi.updateConfig(
      orgId.value,
      parsed.value,
      etag.value ?? `"${configInfo.value.version}"`,
    )

    const current = configInfo.value

    if (result.httpStatus === 202) {
      current.version = result.body.version
      current.status = result.body.status
      current.config = parsed.value
      current.rejection = null
      current.updated_at = new Date().toISOString()
      current.updated_by = auth.user
        ? { user_id: auth.user.id, display_name: auth.user.display_name }
        : current.updated_by
      etag.value = result.etag
      savedText.value = draft.value
      validationState.value = 'idle'
      validationErrors.value = []
      notice.value = {
        tone: 'info',
        key: 'routes.editor.savedPending',
        params: { version: result.body.version },
      }
      return
    }

    if (result.httpStatus === 200) {
      current.status = result.body.status
      current.config = parsed.value
      etag.value = result.etag
      savedText.value = draft.value
      validationState.value = 'idle'
      validationErrors.value = []
      notice.value = {
        tone: 'info',
        key: 'routes.editor.savedIdentical',
        params: { version: result.body.version },
      }
    }
  } catch (cause) {
    const error = asApiError(cause)

    if (error.status === 429 || error.code === 'RATE_LIMITED') {
      formError.value = error
      startRetryCountdown(error.retryAfterSeconds ?? 30)
      await focusFormAlert()
      return
    }

    if (error.status === 412 || error.code === 'PRECONDITION_FAILED') {
      openConflict(error)
      return
    }

    if (error.status === 422 || error.code === 'VALIDATION_FAILED') {
      validationErrors.value = error.problem?.errors ?? []
      validationState.value = 'invalid'
      await focusValidation()
      return
    }

    if (isPreconditionConflict(error)) {
      formError.value = error
      await focusFormAlert()
      return
    }

    formError.value = error
    await focusFormAlert()
  } finally {
    saving.value = false
  }
}

function discardChanges() {
  cancelBlurValidation()
  invalidateValidation()
  draft.value = savedText.value
  fieldError.value = null
  validationErrors.value = []
  validationState.value = 'idle'
  formError.value = null
}

onBeforeUnmount(() => {
  if (blurTimer !== null) {
    clearTimeout(blurTimer)
  }
})
</script>

<template>
  <PxPageHeader :title="t('routes.title')" :description="t('routes.description')">
    <template #actions>
      <PxButton
        variant="secondary"
        :loading="validating"
        :disabled="!configInfo || saving || stale"
        @click="onValidate(true)"
      >
        {{ t('routes.editor.validate') }}
      </PxButton>
    </template>
  </PxPageHeader>

  <div class="px-page-stack" :class="{ 'routes-view--dirty': dirty, 'routes-view--stale': stale }">
    <PxNotice v-if="loadError" tone="danger" :title="t('routes.editor.loadErrorTitle')" role="alert">
      <p>{{ t('routes.editor.loadErrorBody') }}</p>
      <PxButton class="routes-view__retry" variant="secondary" size="sm" @click="loadConfig">
        {{ t('common.retry') }}
      </PxButton>
    </PxNotice>

    <PxPanel
      v-else
      :title="t('routes.editor.title')"
      :description="t('routes.editor.description')"
    >
      <template #actions>
        <PxStatusBadge v-if="configInfo" kind="config" :value="configInfo.status" />
      </template>

      <div v-if="loading && !configInfo" class="routes-editor__loading" aria-busy="true">
        <PxSkeleton height="20px" width="40%" />
        <PxSkeleton height="420px" />
      </div>

      <template v-else-if="configInfo">
        <div class="routes-statusline">
          <span class="routes-statusline__version">v{{ configInfo.version }}</span>
          <span>
            {{ t('overview.config.updated') }} {{ formatDateTime(configInfo.updated_at) }}
          </span>
          <span>
            {{
              configInfo.updated_by?.display_name ?? t('overview.config.defaultAuthor')
            }}
          </span>
        </div>

        <div v-if="notice" class="routes-editor__notice">
          <PxNotice
            :tone="notice.tone"
            :role="notice.tone === 'danger' ? 'alert' : 'status'"
          >
            {{ t(notice.key, notice.params ?? {}) }}
          </PxNotice>
        </div>

        <div
          v-if="formError"
          ref="formAlert"
          class="routes-editor__focus-target"
          tabindex="-1"
        >
          <PxNotice tone="danger" :title="t('routes.editor.saveErrorTitle')" role="alert">
            {{ formErrorMessage }}
          </PxNotice>
        </div>

        <div v-if="stale && conflict && !conflictOpen" class="routes-editor__conflict">
          <PxNotice tone="warning" :title="t('routes.conflict.title')" role="status">
            <p>
              {{
                t('routes.conflict.description', {
                  base: conflict.baseVersion,
                  current: conflict.currentVersion,
                })
              }}
            </p>
            <div class="routes-editor__conflict-actions">
              <PxButton variant="secondary" size="sm" @click="reviewConflict">
                {{ t('routes.conflict.review') }}
              </PxButton>
              <PxButton size="sm" @click="reloadLatest">
                {{ t('routes.conflict.reload') }}
              </PxButton>
            </div>
          </PxNotice>
        </div>

        <div v-if="configInfo.status === 'rejected' && configInfo.rejection?.length" class="routes-editor__rejection">
          <PxNotice
            tone="danger"
            :title="t('routes.editor.rejectedTitle', { version: configInfo.version })"
            role="alert"
          >
            <p>{{ t('routes.editor.rejectedBody', { running: runningVersion }) }}</p>
            <ul class="routes-errors">
              <li
                v-for="(item, index) in configInfo.rejection"
                :key="`rejected-${item.path}-${index}`"
              >
                <code>{{ item.path || '/' }}</code>
                <span>{{ item.message }}</span>
              </li>
            </ul>
          </PxNotice>
        </div>

        <div class="routes-editor__toolbar">
          <PxButton
            variant="ghost"
            size="sm"
            :disabled="saving || validating"
            @click="onFormat"
          >
            {{ t('routes.editor.format') }}
          </PxButton>
        </div>

        <PxField
          :label="t('routes.editor.label')"
          input-id="routes-config-json"
          :help="t('routes.editor.help')"
          required
          :error="fieldError ?? undefined"
        >
          <template #default="{ id, describedBy, invalid }">
            <PxTextarea
              :id="id"
              v-model="draft"
              class="routes-editor__textarea"
              :rows="22"
              spellcheck="false"
              autocapitalize="off"
              autocomplete="off"
              :invalid="invalid"
              :aria-describedby="describedBy"
              @blur="onBlur"
              @input="onInput"
              @focus="cancelBlurValidation"
            />
          </template>
        </PxField>

        <div
          v-if="validationState === 'valid'"
          class="routes-editor__validation"
          role="status"
        >
          <PxNotice tone="success">{{ t('routes.editor.validationValid') }}</PxNotice>
        </div>

        <div
          v-else-if="validationState === 'invalid'"
          ref="validationSummary"
          class="routes-editor__validation routes-editor__focus-target"
          tabindex="-1"
        >
          <PxNotice tone="danger" :title="t('routes.editor.errorsTitle')" role="alert">
            <p v-if="validationErrors.length > 0">
              {{ t('routes.editor.validationInvalid', { count: validationErrors.length }) }}
            </p>
            <p v-else>{{ t('errors.VALIDATION_FAILED') }}</p>
            <ul v-if="validationErrors.length > 0" class="routes-errors">
              <li
                v-for="(item, index) in validationErrors"
                :key="`validation-${item.path}-${index}`"
              >
                <code>{{ item.path || '/' }}</code>
                <span>{{ item.message }}</span>
              </li>
            </ul>
          </PxNotice>
        </div>
      </template>
    </PxPanel>
  </div>

  <div v-if="dirty && configInfo" class="routes-savebar" role="region" :aria-label="t('routes.editor.dirty')">
    <p class="routes-savebar__label">{{ t('routes.editor.dirty') }}</p>
    <div class="routes-savebar__actions">
      <PxButton variant="ghost" :disabled="saving" @click="discardChanges">
        {{ t('routes.editor.discard') }}
      </PxButton>
      <PxButton :loading="saving" :disabled="saveDisabled" @click="onSave">
        {{ t('routes.editor.save') }}
      </PxButton>
    </div>
  </div>

  <ConfigConflictDialog
    v-if="conflict"
    v-model:open="conflictOpen"
    :base-version="conflict.baseVersion"
    :current-version="conflict.currentVersion"
    :draft="draft"
    :latest="conflict.latest"
    :loading="conflict.loading"
    :load-error="conflict.loadError"
    :show-comparison="conflict.showComparison"
    @review="reviewConflict"
    @reload="reloadLatest"
  />
</template>

<style scoped>
.routes-view--dirty {
  padding-block-end: 76px;
}

.routes-view__retry {
  margin-block-start: var(--px-space-3);
}

.routes-editor__loading {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-3);
}

.routes-statusline {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--px-space-3);
  margin-block-end: var(--px-space-4);
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-caption);
  line-height: var(--px-line-compact);
}

.routes-statusline__version {
  color: var(--px-color-text-primary);
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  font-weight: var(--px-font-weight-semibold);
}

.routes-editor__notice,
.routes-editor__focus-target,
.routes-editor__conflict,
.routes-editor__rejection,
.routes-editor__validation {
  margin-block-end: var(--px-space-4);
}

.routes-editor__focus-target:focus {
  outline: none;
  box-shadow: none;
}

.routes-editor__conflict-actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--px-space-2);
  margin-block-start: var(--px-space-3);
}

.routes-editor__toolbar {
  display: flex;
  justify-content: flex-end;
  margin-block-end: var(--px-space-1);
}

.routes-editor__textarea {
  min-height: 420px;
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono);
  line-height: var(--px-line-body);
  tab-size: 2;
  white-space: pre;
}

.routes-errors {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-2);
  margin: var(--px-space-3) 0 0;
  padding: 0;
  list-style: none;
}

.routes-errors li {
  display: flex;
  flex-wrap: wrap;
  gap: var(--px-space-2);
}

.routes-errors code {
  font-family: var(--px-font-mono);
  font-size: var(--px-font-size-mono-sm);
  font-weight: var(--px-font-weight-semibold);
}

.routes-savebar {
  position: sticky;
  inset-block-end: 0;
  z-index: var(--px-z-sticky);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--px-space-4);
  margin-block-start: var(--px-space-4);
  padding: var(--px-space-3) var(--px-space-4);
  border: var(--px-border-width) solid var(--px-color-border-subtle);
  border-radius: var(--px-radius-card);
  background: var(--px-color-surface);
  box-shadow: var(--px-shadow-md);
}

.routes-savebar__label {
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-small);
  font-weight: var(--px-font-weight-medium);
}

.routes-savebar__actions {
  display: flex;
  flex-wrap: wrap;
  gap: var(--px-space-2);
}

@media (max-width: 767px) {
  .routes-view--dirty {
    padding-block-end: 132px;
  }

  .routes-editor__textarea {
    min-height: 300px;
  }

  .routes-savebar {
    flex-direction: column;
    align-items: stretch;
  }

  .routes-savebar__actions {
    flex-direction: column-reverse;
  }

  .routes-savebar__actions :deep(.px-button) {
    width: 100%;
  }
}
</style>
