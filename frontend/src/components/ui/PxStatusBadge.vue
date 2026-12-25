<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import PxBadge from './PxBadge.vue'
import type { BadgeTone } from './types'

type StatusKind = 'org' | 'config' | 'log' | 'stream'

const props = defineProps<{
  kind: StatusKind
  value: string
}>()

const { t } = useI18n()

const tones: Record<StatusKind, Record<string, BadgeTone>> = {
  org: {
    CREATING: 'warning',
    STARTING: 'warning',
    ONLINE: 'success',
    OFFLINE: 'danger',
    DELETING: 'neutral',
  },
  config: {
    applied: 'success',
    pending: 'warning',
    rejected: 'danger',
  },
  log: {
    allowed: 'neutral',
    rate_limited: 'warning',
    blocked: 'danger',
    malicious: 'danger',
  },
  stream: {
    live: 'success',
    paused: 'warning',
    reconnecting: 'warning',
    disconnected: 'danger',
  },
}

const tone = computed<BadgeTone>(() => tones[props.kind][props.value] ?? 'neutral')
const dot = computed(() => props.kind !== 'log')
</script>

<template>
  <PxBadge :tone="tone" :dot="dot">{{ t(`status.${props.kind}.${props.value}`) }}</PxBadge>
</template>
