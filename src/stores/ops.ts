import { defineStore } from 'pinia'
import { computed, reactive, ref, watch } from 'vue'
import { errorMessage, gitApi } from '@/api/git'
import type { GitAction, OpOutcome, RefTip } from '@/types/git'
import { useReposStore } from './repos'
import { useUiStore } from './ui'
import { useSettingsStore } from './settings'
import { useProgressStore } from './progress'

/** HEAD and every local branch just before an action: what "Restore anyway" goes back to. */
export interface Snapshot {
  branch: string | null
  oid: string | null
  refs: RefTip[]
}

export interface UndoEntry {
  label: string
  undo: GitAction[]
  redo: GitAction[]
  /** HEAD must still be here, otherwise the repo changed underneath us and undo is unsafe */
  guardOid: string | null
  message?: string
  snapshot?: Snapshot
  /** when it was recorded (ms); old entries are dropped because git may prune their backups */
  at?: number
}

export interface UndoPlan {
  undo: GitAction[]
  redo: GitAction[]
  /** a commit's message: undo puts it back in the commit box, redo takes it out again */
  message?: string
}

export interface RunOptions {
  /** what to re-read afterwards */
  refresh?: 'status' | 'all'
  /** build an inverse from the outcome; return null when the action cannot be undone */
  undo?: (outcome: OpOutcome) => UndoPlan | null
  /** success toast text; false for none */
  success?: string | false
  /** handle an error yourself; return true when handled (no error toast) */
  onError?: (message: string) => boolean | Promise<boolean>
}

const MAX_UNDO = 50
const SNAPSHOTS_KEPT = 10
const STORE_KEY = 'kromagit.undo'
const MAX_AGE = 7 * 24 * 60 * 60 * 1000

interface Stack { undo: UndoEntry[]; redo: UndoEntry[] }

function readAll(): Record<string, Stack> {
  try {
    const v = JSON.parse(localStorage.getItem(STORE_KEY) ?? '{}')
    return v && typeof v === 'object' ? v : {}
  } catch {
    return {}
  }
}

function loadStack(path: string): Stack {
  const s = readAll()[path]
  const fresh = (e: UndoEntry) => Date.now() - (e.at ?? 0) < MAX_AGE
  if (s && Array.isArray(s.undo) && Array.isArray(s.redo)) return { undo: s.undo.filter(fresh), redo: s.redo.filter(fresh) }
  return { undo: [], redo: [] }
}

function saveStacks(stacks: Map<string, Stack>) {
  const all = readAll()
  for (const [path, s] of stacks) {
    if (s.undo.length || s.redo.length) all[path] = { undo: s.undo, redo: s.redo }
    else delete all[path]
  }
  try {
    localStorage.setItem(STORE_KEY, JSON.stringify(all))
  } catch {
    const lean = Object.fromEntries(Object.entries(all).map(([k, s]) => [k, { undo: s.undo.map(({ snapshot: _, ...e }) => e), redo: s.redo.map(({ snapshot: _, ...e }) => e) }]))
    try {
      localStorage.setItem(STORE_KEY, JSON.stringify(lean))
    } catch {
      /* storage full: history still works for this session */
    }
  }
}

const snapshotOf = (o: OpOutcome): Snapshot | undefined =>
  Array.isArray(o.beforeRefs) ? { branch: o.before.branch, oid: o.before.oid, refs: o.beforeRefs } : undefined

function record(stack: Stack, entry: UndoEntry) {
  stack.undo.push(entry)
  if (stack.undo.length > MAX_UNDO) stack.undo.shift()
  const cut = stack.undo.length - SNAPSHOTS_KEPT
  for (let i = 0; i < cut; i++) delete stack.undo[i].snapshot
}

export const useOpsStore = defineStore('ops', () => {
  const running = ref<string | null>(null)
  const stacks = reactive(new Map<string, Stack>())

  function stackFor(path: string) {
    let s = stacks.get(path)
    if (!s) {
      stacks.set(path, loadStack(path))
      s = stacks.get(path)!
    }
    return s
  }

  watch(() => useReposStore().activeTab?.path, (path) => { if (path) stackFor(path) }, { immediate: true })
  watch(stacks, (m) => saveStacks(m), { deep: true })

  const activeStack = computed(() => {
    const path = useReposStore().activeTab?.path
    return path ? stacks.get(path) ?? null : null
  })
  const last = <T,>(arr: T[] | undefined): T | null => (arr && arr.length ? arr[arr.length - 1] : null)
  const nextUndo = computed(() => last(activeStack.value?.undo))
  const nextRedo = computed(() => last(activeStack.value?.redo))

  /**
   * Runs one git action for the active repo. Only ever called from a user click
   * (after any confirmation dialog), never in the background.
   */
  async function run(label: string, action: GitAction, opts: RunOptions = {}): Promise<OpOutcome | null> {
    const repos = useReposStore()
    const ui = useUiStore()
    const tab = repos.activeTab
    if (!tab) return null
    if (running.value) {
      ui.toast({ kind: 'info', title: 'Please wait', detail: `${running.value} is still running.` })
      return null
    }
    running.value = label
    let outcome: OpOutcome | null = null
    try {
      await repos.backgroundDone(tab.id)
      useProgressStore().track(tab.path)
      outcome = await gitApi.runAction(tab.path, action)
      const plan = opts.undo?.(outcome) ?? null
      const stack = stackFor(tab.path)
      if (plan) record(stack, { label, ...plan, guardOid: outcome.after.oid, snapshot: snapshotOf(outcome), at: Date.now() })
      stack.redo = []
      const restoreIssue = /conflict with the new code|could not be put back/.test(outcome.output)
      const review = useSettingsStore().settings.general.reviewLink ? reviewLink(outcome.output) : null
      const reviewAction = review && { label: review.label, run: () => void gitApi.openUrl(review.url).catch(() => {}) }
      if (restoreIssue) {
        ui.toast({ kind: 'info', title: `${opts.success ?? label}, but your changes need attention`, detail: lastLine(outcome.output) }, 10000)
      } else if (opts.success !== false) {
        ui.toast({ kind: 'success', title: opts.success ?? label, detail: lastLine(outcome.output), ...(reviewAction ? { action: reviewAction } : {}) }, reviewAction ? 8000 : 2500)
      }
    } catch (e) {
      const msg = errorMessage(e)
      running.value = null
      const handled = opts.onError ? await opts.onError(msg) : false
      if (!handled) ui.toast({ kind: 'error', title: `${label} failed`, detail: msg }, 9000)
    } finally {
      running.value = null
      useProgressStore().stop()
      await repos.refresh(tab.id, opts.refresh ?? 'all')
    }
    return outcome
  }

  async function replay(direction: 'undo' | 'redo') {
    const repos = useReposStore()
    const ui = useUiStore()
    const tab = repos.activeTab
    if (!tab || running.value) return
    const stack = stackFor(tab.path)
    const list = direction === 'undo' ? stack.undo : stack.redo
    const entry = list.length ? list[list.length - 1] : null
    if (!entry) return

    running.value = `${direction === 'undo' ? 'Undo' : 'Redo'} ${entry.label}`
    try {
      const status = await gitApi.getStatus(tab.path)
      if ((status.head.oid ?? null) !== entry.guardOid) {
        if (direction === 'undo' && entry.snapshot) {
          running.value = null
          await restoreAnyway(tab.path, stack, entry, entry.snapshot)
          return
        }
        stack.undo = []
        stack.redo = []
        ui.toast({
          kind: 'error',
          title: `Can't ${direction} “${entry.label}”`,
          detail: 'The repository changed since then (new commits or a checkout), so it is no longer safe. History cleared.',
        }, 8000)
        return
      }
      let last: OpOutcome | null = null
      for (const action of direction === 'undo' ? entry.undo : entry.redo) {
        last = await gitApi.runAction(tab.path, action)
      }
      const guardOid = last ? last.after.oid : entry.guardOid
      if (direction === 'undo') {
        stack.undo.pop()
        stack.redo.push({ ...entry, guardOid, at: Date.now() })
      } else {
        stack.redo.pop()
        stack.undo.push({ ...entry, guardOid, at: Date.now() })
      }
      if (entry.message) ui.commitMessage = { tabId: tab.id, text: entry.message, action: direction === 'undo' ? 'restore' : 'clear', n: Date.now() }
      ui.toast({ kind: 'success', title: `${direction === 'undo' ? 'Undid' : 'Redid'}: ${entry.label}` }, 2500)
    } catch (e) {
      ui.toast({ kind: 'error', title: `${direction === 'undo' ? 'Undo' : 'Redo'} failed`, detail: errorMessage(e) }, 9000)
    } finally {
      running.value = null
      await repos.refresh(tab.id, 'all')
    }
  }

  /**
   * The repo changed outside KromaGit since `entry`: offer to put HEAD and every
   * local branch back to just before it (uncommitted work is stashed first).
   * The restore is itself undoable.
   */
  async function restoreAnyway(path: string, stack: Stack, entry: UndoEntry, snap: Snapshot) {
    const ui = useUiStore()
    const ok = await ui.confirm({
      title: `Restore to before “${entry.label}”?`,
      message: 'The repo changed outside KromaGit. Branches go back; uncommitted work is saved in Stashes.',
      confirmLabel: 'Restore',
      danger: true,
    })
    if (!ok || running.value || stack.undo[stack.undo.length - 1] !== entry) return
    running.value = `Restore before ${entry.label}`
    try {
      const o = await gitApi.runAction(path, { type: 'restoreSnapshot', ...snap })
      const now: Snapshot = { branch: o.before.branch, oid: o.before.oid, refs: o.beforeRefs }
      stack.undo.pop()
      record(stack, {
        label: `Restore before “${entry.label}”`,
        undo: [{ type: 'restoreSnapshot', ...now }],
        redo: [{ type: 'restoreSnapshot', ...snap }],
        guardOid: o.after.oid,
        snapshot: now,
        at: Date.now(),
      })
      stack.redo = []
      ui.toast({ kind: 'success', title: `Restored to before “${entry.label}”`, detail: lastLine(o.output) }, 6000)
    } catch (e) {
      ui.toast({ kind: 'error', title: 'Restore failed', detail: errorMessage(e) }, 9000)
    } finally {
      running.value = null
    }
  }

  /**
   * Runs a multi-step flow (e.g. applying a split plan) as one operation:
   * one running state, one refresh, and one undo entry built by `fn`.
   * Stops at the first failing step; earlier steps stay applied (and undoable).
   */
  async function batch(
    label: string,
    fn: (exec: (action: GitAction) => Promise<OpOutcome>, startOid: string | null) => Promise<UndoPlan | null>,
    successText?: string,
  ): Promise<boolean> {
    const repos = useReposStore()
    const ui = useUiStore()
    const tab = repos.activeTab
    if (!tab) return false
    if (running.value) {
      ui.toast({ kind: 'info', title: 'Please wait', detail: `${running.value} is still running.` })
      return false
    }
    running.value = label
    const stack = stackFor(tab.path)
    let lastOid: string | null = null
    let plan: UndoPlan | null = null
    let ok = false
    let snapshot: Snapshot | undefined
    const exec = async (action: GitAction) => {
      const o = await gitApi.runAction(tab.path, action)
      snapshot ??= snapshotOf(o)
      lastOid = o.after.oid
      return o
    }
    try {
      const start = (await gitApi.getStatus(tab.path)).head.oid ?? null
      lastOid = start
      try {
        plan = await fn(exec, start)
        ok = true
        ui.toast({ kind: 'success', title: successText ?? label }, 3000)
      } catch (e) {
        ui.toast({ kind: 'error', title: `${label} stopped`, detail: `${errorMessage(e)}${start !== lastOid ? ' Steps already done are kept; use Undo to roll them back.' : ''}` }, 10000)
        if (start && start !== lastOid) plan = { undo: [{ type: 'reset', target: start, mode: 'mixed' }], redo: [] }
      }
      if (plan) {
        record(stack, { label, ...plan, guardOid: lastOid, snapshot, at: Date.now() })
        stack.redo = []
      }
    } catch (e) {
      ui.toast({ kind: 'error', title: `${label} failed`, detail: errorMessage(e) }, 9000)
    } finally {
      running.value = null
      await repos.refresh(tab.id, 'all')
    }
    return ok
  }

  return { running, stacks, nextUndo, nextRedo, run, batch, undo: () => replay('undo'), redo: () => replay('redo') }
})

/** git's plumbing chatter (branch updates, server banners, tracking notes) is not worth showing in a message */
const CHATTER = /( -> )|^(From |To |remote:|Fetching submodule |warning: redirecting to |branch '.*' set up to track|Switched to (a new )?branch|Your branch is up to date|Already on |Dropped refs\/stash|Saved working directory|Successfully rebased|HEAD is now at |Date: )/
const FRIENDLY: Record<string, string> = {
  'Everything up-to-date': 'The remote already had these commits.',
  'Already up to date.': 'Already up to date.',
}
export function lastLine(output: string): string | undefined {
  const lines = output.split('\n').map((l) => l.trim()).filter((l) => l && (!CHATTER.test(l) || l.startsWith('!')))
  const last = lines[lines.length - 1]
  return last && (FRIENDLY[last] ?? last)
}

/** Long-lived branches everyone pushes to; a merge request *from* them is never what you want after a push. */
const SHARED_BRANCH = /^(main|master|production|prod|staging|stage|demo|develop|dev|release|releases?\/.+)$/i

function sourceBranch(url: string): string | null {
  try {
    const u = new URL(url)
    const gl = u.searchParams.get('merge_request[source_branch]')
    if (gl) return gl
    const gh = /\/pull\/new\/(.+)$/.exec(u.pathname)
    if (gh) return decodeURIComponent(gh[1])
    return u.searchParams.get('source') ?? null
  } catch {
    return null
  }
}

/** The "create a merge/pull request" link GitLab, GitHub and Bitbucket print after pushing a branch. */
export function reviewLink(output: string): { label: string; url: string } | null {
  const m = /^remote:\s+(https?:\/\/\S*(?:merge_requests\/new|\/pull\/new\/|pull-requests\/new)\S*)/m.exec(output)
  if (!m) return null
  const branch = sourceBranch(m[1])
  if (branch && SHARED_BRANCH.test(branch)) return null
  return { label: m[1].includes('merge_requests') ? 'Create merge request' : 'Create pull request', url: m[1] }
}
