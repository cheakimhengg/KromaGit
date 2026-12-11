import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { inTauri } from '@/api/git'

export interface GitProgress {
  repo: string
  phase: string
  percent: number | null
}

/** git's progress meter (e.g. "Receiving objects 45%") for the network command the user started. */
export const useProgressStore = defineStore('progress', () => {
  const current = ref<GitProgress | null>(null)
  let target: string | null = null

  /** Show progress reported for `repo`; '*' accepts any (a clone has no repo yet). */
  function track(repo: string) {
    target = repo
    current.value = null
  }

  function stop() {
    target = null
    current.value = null
  }

  function receive(p: GitProgress) {
    if (target && (target === '*' || p.repo === target)) current.value = p
  }

  if (inTauri) {
    void import('@tauri-apps/api/event')
      .then(({ listen }) => listen<GitProgress>('git://progress', ({ payload }) => receive(payload)))
      .catch(() => {})
  }

  const label = computed(() => {
    const p = current.value
    if (!p) return null
    return p.percent == null ? p.phase : `${p.phase} ${p.percent}%`
  })

  return { current, label, track, stop, receive }
})
