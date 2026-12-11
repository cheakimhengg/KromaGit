<script setup lang="ts">
import { computed } from 'vue'
import { CloudCheck, CloudOff, FileDiff, GitBranch, Loader2, Moon, Sparkles, Sun, ZoomIn } from '@/lib/icons'
import { resolvedTheme } from '@/lib/theme'
import { useReposStore } from '@/stores/repos'
import { useUiStore } from '@/stores/ui'
import { useOpsStore } from '@/stores/ops'
import { useSettingsStore } from '@/stores/settings'
import { useAiStore } from '@/stores/ai'
import { useUpdatesStore } from '@/stores/updates'
import { useProgressStore } from '@/stores/progress'
import { fullDate, relativeTime } from '@/lib/format'

const repos = useReposStore()
const ui = useUiStore()
const ops = useOpsStore()
const settings = useSettingsStore()
const ai = useAiStore()
const updates = useUpdatesStore()
const progress = useProgressStore()
const snapshot = computed(() => repos.active?.snapshot ?? null)
const head = computed(() => snapshot.value?.head ?? null)
const changes = computed(() => (snapshot.value ? snapshot.value.workingCopy.unstaged.length + snapshot.value.workingCopy.staged.length : 0))
const lastFetch = computed(() => snapshot.value?.lastFetch ?? null)
const versionTitle = computed(() => {
  switch (updates.status) {
    case 'available': return `KromaGit ${updates.latest} is available — click to update`
    case 'checking': return 'Checking for updates…'
    case 'downloading': return `Downloading update… ${Math.round(updates.progress * 100)}%`
    default: return 'Click to check for updates'
  }
})
</script>

<template>
  <div class="flex h-7 shrink-0 items-center gap-4 border-t border-line bg-bg px-3 text-[12px] text-muted">
    <template v-if="snapshot && head && !ui.home">
      <span class="flex items-center gap-1">
        <GitBranch :size="14" class="text-accent" />
        {{ snapshot.currentBranch }}
        <span v-if="head.ahead" class="text-success" :title="`${head.ahead} ahead of ${head.upstream}`">↑{{ head.ahead }}</span>
        <span v-if="head.behind" class="text-warning" :title="`${head.behind} behind ${head.upstream}`">↓{{ head.behind }}</span>
      </span>
      <span v-if="lastFetch" class="flex items-center gap-1" :title="`Last fetch: ${fullDate(lastFetch)}`"><CloudCheck :size="14" />Fetched {{ relativeTime(lastFetch) }}</span>
      <span v-else class="flex items-center gap-1"><CloudOff :size="14" />Never fetched</span>
      <span class="flex items-center gap-1"><FileDiff :size="14" />{{ changes }} {{ changes === 1 ? 'change' : 'changes' }}</span>
      <span v-if="ai.progress" class="flex items-center gap-1 text-accent-2"><Loader2 :size="14" class="animate-spin" />{{ ai.progress }}</span>
      <span v-else-if="ops.running" class="flex items-center gap-1 text-accent">
        <Loader2 :size="14" class="animate-spin" />{{ ops.running }}…
        <template v-if="progress.label">
          <span class="text-muted">{{ progress.label }}</span>
          <span v-if="progress.current?.percent != null" class="h-1 w-16 overflow-hidden rounded-full bg-surface-3"><span class="block h-full rounded-full bg-accent transition-[width] duration-150" :style="{ width: `${progress.current.percent}%` }" /></span>
        </template>
      </span>
      <span v-else-if="repos.busy" class="flex items-center gap-1 text-faint"><Loader2 :size="14" class="animate-spin" />Loading…</span>
    </template>
    <span v-if="repos.cloning" class="flex items-center gap-1 text-accent">
      <Loader2 :size="14" class="animate-spin" />Cloning…
      <template v-if="progress.label">
        <span class="text-muted">{{ progress.label }}</span>
        <span v-if="progress.current?.percent != null" class="h-1 w-16 overflow-hidden rounded-full bg-surface-3"><span class="block h-full rounded-full bg-accent transition-[width] duration-150" :style="{ width: `${progress.current.percent}%` }" /></span>
      </template>
    </span>
    <div class="flex-1" />
    <button type="button" class="flex items-center gap-1 rounded px-1 hover:bg-hover hover:text-fg" :title="settings.statusLabel ? 'Active AI provider — click to change' : 'AI is optional — click to set up a provider'" @click="ui.openSettings('ai')">
      <Sparkles :size="14" :class="settings.statusLabel ? 'text-accent-2' : 'text-faint'" />{{ settings.statusLabel ?? 'AI off' }}
    </button>
    <span class="flex items-center gap-0.5" title="Zoom (⌘/Ctrl + = / − / 0)">
      <button type="button" class="rounded px-1 hover:bg-hover hover:text-fg" title="Zoom out" @click="settings.zoomBy(-10)">−</button>
      <button type="button" class="flex items-center gap-1 rounded px-1 hover:bg-hover hover:text-fg" title="Reset zoom" @click="settings.resetZoom()"><ZoomIn :size="14" />{{ settings.settings.appearance.zoom }}%</button>
      <button type="button" class="rounded px-1 hover:bg-hover hover:text-fg" title="Zoom in" @click="settings.zoomBy(10)">+</button>
    </span>
    <button type="button" class="flex items-center rounded px-1 hover:bg-hover hover:text-fg" :title="`Theme: ${settings.settings.appearance.theme} — click to switch`" @click="settings.toggleTheme()">
      <component :is="resolvedTheme === 'light' ? Sun : Moon" :size="14" />
    </button>
    <button
      type="button"
      class="flex items-center gap-1.5 rounded px-1 font-mono hover:bg-hover hover:text-fg"
      :class="updates.status === 'available' ? 'text-accent' : 'text-faint'"
      :title="versionTitle"
      @click="updates.checkOrInstall()"
    >
      <Loader2 v-if="updates.status === 'checking' || updates.status === 'downloading'" :size="12" class="animate-spin" />
      <span v-else-if="updates.status === 'available'" class="h-1.5 w-1.5 rounded-full bg-accent" />
      v{{ updates.current }}<template v-if="updates.status === 'available'"> → {{ updates.latest }}</template>
    </button>
  </div>
</template>
