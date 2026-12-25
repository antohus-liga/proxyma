<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute, useRouter } from 'vue-router'
import PxSelect from '@/components/ui/PxSelect.vue'
import { useOrganisationsStore } from '@/stores/organisations'

const emit = defineEmits<{
  navigate: []
}>()

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const orgs = useOrganisationsStore()

const routeOrgId = computed(() => (typeof route.params.orgId === 'string' ? route.params.orgId : ''))
const selectedOrgId = computed(() => routeOrgId.value || orgs.items[0]?.id || '')
const selected = computed({
  get: () => selectedOrgId.value,
  set: (nextId: string) => {
    if (!nextId || nextId === selectedOrgId.value) {
      return
    }

    const section = routeOrgId.value ? route.path.split('/')[3] ?? 'overview' : 'overview'
    emit('navigate')
    void router.push(`/orgs/${nextId}/${section}`)
  },
})
</script>

<template>
  <div class="org-switcher">
    <label class="org-switcher__label px-visually-hidden" for="org-switcher-select">
      {{ t('nav.organisationSwitcher') }}
    </label>
    <PxSelect
      id="org-switcher-select"
      v-model="selected"
      :disabled="orgs.items.length === 0"
    >
      <option v-if="orgs.items.length === 0" value="">{{ t('orgs.switcher.noOrgs') }}</option>
      <option v-for="org in orgs.items" :key="org.id" :value="org.id">
        {{ org.name }}
      </option>
    </PxSelect>
  </div>
</template>

<style scoped>
.org-switcher {
  margin-block-start: var(--px-space-2);
}
</style>
