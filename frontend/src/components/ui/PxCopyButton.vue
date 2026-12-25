<script setup lang="ts">
import { onBeforeUnmount, ref } from 'vue'
import { Check, Copy } from '@lucide/vue'
import { useI18n } from 'vue-i18n'
import PxIconButton from './PxIconButton.vue'

const props = withDefaults(
  defineProps<{
    value: string
    label: string
    size?: 'sm' | 'md'
  }>(),
  {
    size: 'sm',
  },
)

const { t } = useI18n()
const copied = ref(false)
let resetTimer: ReturnType<typeof setTimeout> | null = null

async function copyText(value: string) {
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(value)
    return
  }

  const textarea = document.createElement('textarea')
  textarea.value = value
  textarea.setAttribute('readonly', '')
  textarea.style.position = 'fixed'
  textarea.style.opacity = '0'
  document.body.appendChild(textarea)
  textarea.select()
  const succeeded = document.execCommand('copy')
  document.body.removeChild(textarea)

  if (!succeeded) {
    throw new Error('Copy failed')
  }
}

async function onCopy() {
  try {
    await copyText(props.value)
  } catch {
    return
  }

  copied.value = true

  if (resetTimer !== null) {
    clearTimeout(resetTimer)
  }

  resetTimer = setTimeout(() => {
    copied.value = false
    resetTimer = null
  }, 1500)
}

onBeforeUnmount(() => {
  if (resetTimer !== null) {
    clearTimeout(resetTimer)
  }
})
</script>

<template>
  <span class="px-copy">
    <PxIconButton :label="props.label" :size="props.size" @click="onCopy">
      <Check v-if="copied" :size="15" aria-hidden="true" />
      <Copy v-else :size="15" aria-hidden="true" />
    </PxIconButton>
    <span class="px-visually-hidden" role="status" aria-live="polite">
      {{ copied ? t('common.copied') : '' }}
    </span>
  </span>
</template>

<style scoped>
.px-copy {
  display: inline-flex;
  flex-shrink: 0;
}
</style>
