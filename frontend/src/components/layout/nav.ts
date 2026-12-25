import type { Component } from 'vue'
import {
  Activity,
  Building2,
  LayoutDashboard,
  Route,
  ScrollText,
  Settings,
  ShieldCheck,
  Users,
} from '@lucide/vue'

export type AppNavItem = {
  labelKey: string
  to: string
  icon: Component
}

export function appNavItems(orgId: string): AppNavItem[] {
  return [
    {
      labelKey: 'nav.overview',
      to: `/orgs/${orgId}/overview`,
      icon: LayoutDashboard,
    },
    {
      labelKey: 'nav.routes',
      to: `/orgs/${orgId}/routes`,
      icon: Route,
    },
    {
      labelKey: 'nav.traffic',
      to: `/orgs/${orgId}/traffic`,
      icon: Activity,
    },
  ]
}

export const settingsNavItems: AppNavItem[] = [
  {
    labelKey: 'nav.settings',
    to: '/settings',
    icon: Settings,
  },
]

export const adminNavItems: AppNavItem[] = [
  {
    labelKey: 'nav.admin.overview',
    to: '/admin',
    icon: LayoutDashboard,
  },
  {
    labelKey: 'nav.admin.users',
    to: '/admin/users',
    icon: Users,
  },
  {
    labelKey: 'nav.admin.orgs',
    to: '/admin/orgs',
    icon: Building2,
  },
  {
    labelKey: 'nav.admin.audit',
    to: '/admin/audit',
    icon: ScrollText,
  },
]

export const adminShieldIcon = ShieldCheck
