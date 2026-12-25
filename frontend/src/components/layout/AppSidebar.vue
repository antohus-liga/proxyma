<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { Building2, LogOut, ShieldCheck } from '@lucide/vue'
import OrgSwitcher from '@/components/org/OrgSwitcher.vue'
import PxButton from '@/components/ui/PxButton.vue'
import { useAuthStore } from '@/stores/auth'
import { useOrganisationsStore } from '@/stores/organisations'
import AppNav from './AppNav.vue'
import { appNavItems, adminNavItems, settingsNavItems, type AppNavItem } from './nav'

const emit = defineEmits<{
  navigate: []
}>()

const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const auth = useAuthStore()
const organisations = useOrganisationsStore()
const signingOut = ref(false)

const isAdmin = computed(() => auth.user?.is_platform_admin === true)
const activeOrgId = computed(() =>
  typeof route.params.orgId === 'string' ? route.params.orgId : '',
)
const navOrgId = computed(() => activeOrgId.value || organisations.items[0]?.id || '')
const showOrgNavigation = computed(
  () => Boolean(navOrgId.value) && organisations.items.length > 0,
)
const noOrganisations = computed(
  () => organisations.status === 'ready' && organisations.items.length === 0,
)
const createOrgNavItems: AppNavItem[] = [
  {
    labelKey: 'nav.createOrganisation',
    to: '/onboarding',
    icon: Building2,
  },
]
const mainNavItems = computed(() =>
  showOrgNavigation.value ? appNavItems(navOrgId.value) : [],
)
const wordmarkTo = computed(() => {
  if (showOrgNavigation.value) {
    return `/orgs/${navOrgId.value}/overview`
  }

  return noOrganisations.value ? '/onboarding' : '/settings/account'
})

function loadOrganisationsForNav() {
  if (auth.isAuthenticated && organisations.status === 'idle') {
    void organisations.load()
  }
}

onMounted(loadOrganisationsForNav)

watch(
  () => auth.isAuthenticated,
  () => loadOrganisationsForNav(),
)

async function onSignOut() {
  if (signingOut.value) {
    return
  }

  signingOut.value = true

  try {
    await auth.signOut()
    await router.replace({ name: 'sign-in' })
  } finally {
    signingOut.value = false
  }
}
</script>

<template>
  <div class="app-sidebar">
    <div class="app-sidebar__header">
      <RouterLink
        class="app-sidebar__wordmark"
        :to="wordmarkTo"
        :aria-label="t('app.homeLabel')"
        @click="emit('navigate')"
      >
        {{ t('app.wordmark') }}
      </RouterLink>

      <OrgSwitcher v-if="showOrgNavigation" @navigate="emit('navigate')" />
    </div>

    <div class="app-sidebar__body">
      <AppNav
        v-if="mainNavItems.length > 0"
        :items="mainNavItems"
        :label="t('nav.mainSection')"
        @navigate="emit('navigate')"
      />

      <AppNav
        v-else-if="noOrganisations"
        :items="createOrgNavItems"
        :label="t('nav.mainSection')"
        @navigate="emit('navigate')"
      />

      <section v-if="isAdmin" class="app-sidebar__admin">
        <div class="app-sidebar__section-header">
          <h2 class="app-sidebar__section-title">
            <ShieldCheck class="app-sidebar__section-icon" :size="14" aria-hidden="true" />
            {{ t('nav.adminSection') }}
          </h2>
        </div>

        <AppNav
          :items="adminNavItems"
          :label="t('nav.adminSection')"
          @navigate="emit('navigate')"
        />
      </section>
    </div>

    <div class="app-sidebar__footer">
      <AppNav
        :items="settingsNavItems"
        :label="t('nav.settings')"
        @navigate="emit('navigate')"
      />

      <PxButton
        variant="ghost"
        full-width
        :loading="signingOut"
        class="app-sidebar__sign-out"
        @click="onSignOut"
      >
        <template #icon>
          <LogOut :size="16" aria-hidden="true" />
        </template>
        {{ t('nav.signOut') }}
      </PxButton>
    </div>
  </div>
</template>

<style scoped>
.app-sidebar {
  display: flex;
  width: var(--px-sidebar-width);
  height: 100dvh;
  flex-direction: column;
  border-inline-end: var(--px-border-width) solid var(--px-color-border-subtle);
  background: var(--px-color-canvas);
}

.app-sidebar__header {
  padding: var(--px-space-4);
}

.app-sidebar__wordmark {
  display: inline-block;
  color: var(--px-color-text-primary);
  font-size: 20px;
  font-weight: var(--px-font-weight-semibold);
  line-height: 1;
  letter-spacing: -0.02em;
}

.app-sidebar__wordmark:hover {
  color: var(--px-color-text-primary);
  text-decoration: none;
}

.app-sidebar__body {
  display: flex;
  flex: 1;
  flex-direction: column;
  overflow-y: auto;
  padding: var(--px-space-2) var(--px-space-4) var(--px-space-6);
}

.app-sidebar__admin {
  margin-block-start: auto;
  padding-block-start: var(--px-space-4);
  border-block-start: var(--px-border-width) solid var(--px-color-border-subtle);
}

.app-sidebar__section-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--px-space-2);
  margin-block-end: var(--px-space-2);
  padding-inline: var(--px-space-1);
}

.app-sidebar__section-title {
  display: flex;
  align-items: center;
  gap: var(--px-space-1);
  color: var(--px-color-text-tertiary);
  font-size: var(--px-font-size-caption);
  font-weight: var(--px-font-weight-semibold);
  line-height: var(--px-line-compact);
  letter-spacing: var(--px-tracking-label);
  text-transform: uppercase;
}

.app-sidebar__section-icon {
  flex-shrink: 0;
}

.app-sidebar__footer {
  display: flex;
  flex-direction: column;
  gap: var(--px-space-3);
  padding: var(--px-space-4);
  border-block-start: var(--px-border-width) solid var(--px-color-border-subtle);
}

.app-sidebar__footer .app-sidebar__sign-out {
  min-height: 36px;
  gap: 10px;
  padding-inline: var(--px-space-3);
  justify-content: flex-start;
}
</style>
