<script setup lang="ts">
import { computed } from 'vue'
import { Archive, Cloud, Monitor, Tag } from '@/lib/icons'
import type { RefLabel } from '@/types/git'

const props = defineProps<{ refLabel: RefLabel; color: string; hasRemote?: boolean; label?: string; outline?: boolean }>()

/** One icon: desktop = only on this machine (not pushed), cloud = pushed or only on the remote. */
const icon = computed(() => {
  switch (props.refLabel.kind) {
    case 'tag': return Tag
    case 'stash': return Archive
    case 'remote': return Cloud
    default: return props.hasRemote ? Cloud : Monitor
  }
})
const tip = computed(() => {
  const r = props.refLabel
  if (r.kind === 'stash') return props.label ?? r.name
  if (r.kind === 'tag') return r.name
  const where = r.kind === 'remote' ? 'only on the remote' : props.hasRemote ? 'on this machine and pushed' : 'only on this machine, not pushed'
  return `${r.name}${r.current ? ' (checked out)' : ''} — ${where}`
})
const style = computed(() =>
  props.refLabel.kind === 'stash'
    ? { background: 'var(--gw-surface-3)', color: 'var(--gw-muted)', borderColor: 'var(--gw-border-strong)' }
    : props.refLabel.current && !props.outline
    ? { background: props.color, color: 'var(--gw-on-accent)', borderColor: props.color }
    : { background: `${props.color}22`, color: props.color, borderColor: `${props.color}55` },
)
</script>

<template>
  <span
    class="inline-flex h-6 max-w-full min-w-0 items-center gap-1.5 rounded-full border px-2.5 text-[13px] leading-none font-medium whitespace-nowrap"
    :style="style"
    :title="tip"
  >
    <component :is="icon" :size="13" :stroke-width="2.25" class="shrink-0" />
    <span class="truncate">{{ label ?? refLabel.name }}</span>
  </span>
</template>
