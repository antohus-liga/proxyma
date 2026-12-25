<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import AppShell from '@/components/layout/AppShell.vue'
import PxButton from '@/components/ui/PxButton.vue'
import PxField from '@/components/ui/PxField.vue'
import PxInput from '@/components/ui/PxInput.vue'
import PxNotice from '@/components/ui/PxNotice.vue'
import PxPageHeader from '@/components/ui/PxPageHeader.vue'
import PxPanel from '@/components/ui/PxPanel.vue'
import PxSkeleton from '@/components/ui/PxSkeleton.vue'
import { useApiErrorMessage } from '@/composables/useApiErrorMessage'
import { asApiError, type ApiError } from '@/lib/api'
import { useOrganisationsStore } from '@/stores/organisations'

const { t } = useI18n()
const router = useRouter()
const organisations = useOrganisationsStore()
const { messageFor } = useApiErrorMessage()

const name = ref('')
const fieldError = ref<string | null>(null)
const formError = ref<string | null>(null)
const alreadyOwned = ref(false)
const submitting = ref(false)
const checked = ref(false)
const formAlert = ref<HTMLElement | null>(null)

const hasExistingOrg = computed(() => organisations.items.length > 0)
const existingOrgPath = computed(() => organisations.landingPath())

function validateName(): boolean {
  const value = name.value.trim()

  if (!value) {
    fieldError.value = 'orgs.onboarding.fieldErrors.required'
    return false
  }

  if (value.length > 64) {
    fieldError.value = 'orgs.onboarding.fieldErrors.tooLong'
    return false
  }

  fieldError.value = null
  return true
}

function onBlur() {
  if (fieldError.value?.startsWith('errors.')) {
    return
  }

  validateName()
}

function onInput() {
  formError.value = null
  alreadyOwned.value = false

  if (fieldError.value) {
    validateName()
  }
}

async function loadOrganisations() {
  await organisations.load()

  if (organisations.items.length > 0) {
    await router.replace(organisations.landingPath())
    return
  }

  checked.value = true
}

onMounted(() => {
  void loadOrganisations()
})

async function dismissExistingOrgError(error: ApiError) {
  if (error.code === 'ORG_ALREADY_OWNED') {
    alreadyOwned.value = true
    await organisations.load(true)
    return true
  }

  return false
}

async function onSubmit() {
  formError.value = null
  alreadyOwned.value = false

  if (!validateName()) {
    await nextTick()
    document.getElementById('org-name')?.focus()
    return
  }

  submitting.value = true

  try {
    const created = await organisations.create(name.value)
    await router.replace(`/orgs/${created.id}/overview`)
  } catch (cause) {
    const error = asApiError(cause)

    if (await dismissExistingOrgError(error)) {
      await nextTick()
      formAlert.value?.focus()
      return
    }

    if (error.code === 'VALIDATION_FAILED' && error.problem?.errors?.length) {
      const nameError = error.problem.errors.find((item) => item.path === '/name')

      if (nameError) {
        fieldError.value = !name.value.trim()
          ? 'orgs.onboarding.fieldErrors.required'
          : name.value.trim().length > 64
            ? 'orgs.onboarding.fieldErrors.tooLong'
            : null

        if (fieldError.value) {
          await nextTick()
          document.getElementById('org-name')?.focus()
          return
        }
      }
    }

    formError.value = error.code === 'VALIDATION_FAILED' ? 'errors.VALIDATION_FAILED' : messageFor(error)
    await nextTick()
    formAlert.value?.focus()
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <AppShell context="app">
    <div class="onboarding">
      <PxPageHeader
        :title="t('orgs.onboarding.title')"
        :description="t('orgs.onboarding.description')"
      />

      <div v-if="!checked" class="onboarding__loading" aria-busy="true">
        <PxSkeleton height="240px" />
      </div>

      <template v-else>
        <div v-if="organisations.error" class="onboarding__notice">
          <PxNotice tone="danger" :title="t('overview.loadErrorTitle')" role="alert">
            <p>{{ messageFor(organisations.error) }}</p>
            <PxButton
              class="onboarding__retry"
              variant="secondary"
              size="sm"
              @click="loadOrganisations"
            >
              {{ t('common.retry') }}
            </PxButton>
          </PxNotice>
        </div>

        <div
          v-if="formError || alreadyOwned"
          ref="formAlert"
          class="onboarding__focus-target"
          tabindex="-1"
        >
          <PxNotice v-if="alreadyOwned" tone="info" role="alert">
            <p>{{ t('orgs.onboarding.alreadyOwned') }}</p>
            <PxButton
              v-if="hasExistingOrg"
              class="onboarding__retry"
              variant="secondary"
              size="sm"
              :to="existingOrgPath"
            >
              {{ t('orgs.onboarding.openExisting') }}
            </PxButton>
          </PxNotice>
          <PxNotice v-else tone="danger" role="alert">{{ formError }}</PxNotice>
        </div>

        <PxPanel>
          <form class="onboarding__form" novalidate @submit.prevent="onSubmit">
            <PxField
              :label="t('orgs.onboarding.name.label')"
              input-id="org-name"
              :help="t('orgs.onboarding.name.help')"
              required
              :error="fieldError ? t(fieldError) : undefined"
            >
              <template #default="{ id, describedBy, invalid }">
                <PxInput
                  :id="id"
                  v-model="name"
                  type="text"
                  autocomplete="organization"
                  maxlength="64"
                  :invalid="invalid"
                  :aria-describedby="describedBy"
                  @blur="onBlur"
                  @input="onInput"
                />
              </template>
            </PxField>

            <p class="onboarding__hint">{{ t('orgs.onboarding.startingNote') }}</p>

            <div class="onboarding__actions">
              <PxButton type="submit" :loading="submitting">
                {{ t('orgs.onboarding.submit') }}
              </PxButton>
            </div>
          </form>
        </PxPanel>
      </template>
    </div>
  </AppShell>
</template>

<style scoped>
.onboarding {
  max-width: var(--px-form-max);
}

.onboarding__loading {
  margin-block-start: var(--px-space-4);
}

.onboarding__notice {
  margin-block-end: var(--px-space-4);
}

.onboarding__focus-target {
  margin-block-end: var(--px-space-4);
}

.onboarding__focus-target:focus {
  outline: none;
  box-shadow: none;
}

.onboarding__form {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-5);
}

.onboarding__hint {
  color: var(--px-color-text-secondary);
  font-size: var(--px-font-size-small);
  line-height: var(--px-line-body);
  text-wrap: pretty;
}

.onboarding__actions {
  display: flex;
  justify-content: flex-end;
}

.onboarding__retry {
  margin-block-start: var(--px-space-3);
}

@media (max-width: 767px) {
  .onboarding__actions {
    justify-content: flex-start;
  }

  .onboarding__actions :deep(.px-button) {
    width: 100%;
  }
}
</style>
