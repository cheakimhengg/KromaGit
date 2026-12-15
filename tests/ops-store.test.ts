import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { flushPromises } from './helpers'
import type { GitAction, OpOutcome } from '@/types/git'

const api = vi.hoisted(() => ({
  openRepo: vi.fn(),
  getCommits: vi.fn(),
  getRefs: vi.fn(),
  getStatus: vi.fn(),
  getCommitDetails: vi.fn(),
  getFileDiff: vi.fn(),
  runAction: vi.fn(),
  submodulesToPush: vi.fn(),
  openInTerminal: vi.fn(),
  openInEditor: vi.fn(),
}))

vi.mock('@/api/git', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/git')>()
  return { ...actual, gitApi: api, inTauri: false }
})

const { useOpsStore } = await import('@/stores/ops')
const { useReposStore } = await import('@/stores/repos')
const { useUiStore } = await import('@/stores/ui')
const git = await import('@/actions/git')

let head = 'h1'
const outcome = (before: string | null, after: string | null, data: string | null = null): OpOutcome => ({
  before: { oid: before, branch: 'main' },
  beforeRefs: before ? [{ name: 'refs/heads/main', oid: before }] : [],
  after: { oid: after, branch: 'main' },
  data,
  output: '',
})
const actions = () => api.runAction.mock.calls.map((c) => c[1] as GitAction)
const lastAction = () => actions()[actions().length - 1]

async function answerDialog(ok: boolean, values: Record<string, string> = {}, checks: Record<string, boolean> = {}) {
  await flushPromises(2)
  const ui = useUiStore()
  expect(ui.dialog).not.toBeNull()
  ui.closeDialog(ok ? { values, checks } : null)
}

describe('ops store', () => {
  beforeEach(async () => {
    setActivePinia(createPinia())
    localStorage.clear()
    vi.clearAllMocks()
    head = 'h1'
    api.getCommits.mockResolvedValue([])
    api.getRefs.mockResolvedValue({ branches: [], remotes: [], tags: [], stashes: [], worktrees: [], submodules: [], lastFetch: null })
    api.getStatus.mockImplementation(async () => ({
      head: { branch: 'main', oid: head, detached: false, upstream: null, ahead: 0, behind: 0 },
      staged: [], unstaged: [], operation: null,
    }))
    useReposStore()
    await flushPromises()
  })

  it('runs an action, records undo, then undoes and redoes it', async () => {
    const ops = useOpsStore()
    api.runAction.mockImplementation(async (_repo: string, a: GitAction) => {
      if (a.type === 'commit') {
        head = 'h2'
        return outcome('h1', 'h2')
      }
      if (a.type === 'reset') {
        head = a.target
        return outcome(null, a.target)
      }
      return outcome(head, head)
    })

    await git.commit('feat: x', false)
    expect(ops.nextUndo?.label).toBe('Commit')
    expect(useUiStore().toasts.some((t) => t.title === 'Committed')).toBe(true)

    await ops.undo()
    expect(lastAction()).toEqual({ type: 'reset', target: 'h1', mode: 'soft' })
    expect(ops.nextUndo).toBeNull()
    expect(ops.nextRedo?.label).toBe('Commit')

    await ops.redo()
    expect(lastAction()).toEqual({ type: 'reset', target: 'h2', mode: 'soft' })
    expect(ops.nextUndo?.label).toBe('Commit')
  })

  it('asks before restoring when HEAD moved outside the app, and keeps history if cancelled', async () => {
    const ops = useOpsStore()
    api.runAction.mockResolvedValue(outcome('h1', 'h2'))
    await git.commit('feat: x', false)
    head = 'someone-else'
    const calls = api.runAction.mock.calls.length
    const p = ops.undo()
    await answerDialog(false)
    await p
    expect(api.runAction.mock.calls.length).toBe(calls)
    expect(ops.nextUndo?.label).toBe('Commit')
    expect(ops.running).toBeNull()
  })

  it('restores branches to before the action when confirmed, and the restore can be undone', async () => {
    const ops = useOpsStore()
    api.runAction.mockResolvedValueOnce(outcome('h1', 'h2'))
    await git.commit('feat: x', false)
    head = 'outside'
    api.runAction.mockImplementation(async (_repo: string, a: GitAction) => {
      if (a.type !== 'restoreSnapshot') throw new Error('unexpected')
      const from = head
      head = a.oid ?? head
      return { before: { oid: from, branch: 'main' }, beforeRefs: [{ name: 'refs/heads/main', oid: from }], after: { oid: head, branch: a.branch }, data: null, output: 'Your uncommitted changes were saved in Stashes.' }
    })
    const p = ops.undo()
    await answerDialog(true)
    await p
    expect(lastAction()).toEqual({ type: 'restoreSnapshot', branch: 'main', oid: 'h1', refs: [{ name: 'refs/heads/main', oid: 'h1' }] })
    expect(ops.nextUndo?.label).toBe('Restore before “Commit”')
    expect(useUiStore().toasts.some((t) => t.title === 'Restored to before “Commit”' && t.detail?.includes('Stashes'))).toBe(true)

    await ops.undo()
    expect(lastAction()).toEqual({ type: 'restoreSnapshot', branch: 'main', oid: 'outside', refs: [{ name: 'refs/heads/main', oid: 'outside' }] })
    expect(head).toBe('outside')
  })

  it('still refuses to redo when HEAD moved outside the app', async () => {
    const ops = useOpsStore()
    api.runAction.mockImplementation(async (_repo: string, a: GitAction) => {
      if (a.type === 'commit') { head = 'h2'; return outcome('h1', 'h2') }
      if (a.type === 'reset') { head = a.target; return outcome(null, a.target) }
      return outcome(head, head)
    })
    await git.commit('feat: x', false)
    await ops.undo()
    head = 'someone-else'
    const calls = api.runAction.mock.calls.length
    await ops.redo()
    expect(api.runAction.mock.calls.length).toBe(calls)
    expect(ops.nextRedo).toBeNull()
    expect(useUiStore().toasts.some((t) => t.kind === 'error' && t.title.startsWith("Can't redo"))).toBe(true)
  })

  it('keeps undo history across restarts, but forgets entries older than a week', async () => {
    api.runAction.mockResolvedValue(outcome('h1', 'h2'))
    await git.commit('feat: x', false)
    const saved = JSON.parse(localStorage.getItem('kromagit.undo') ?? '{}')
    const path = Object.keys(saved)[0]
    expect(saved[path].undo[0].label).toBe('Commit')

    setActivePinia(createPinia())
    useReposStore()
    await flushPromises()
    expect(useOpsStore().nextUndo?.label).toBe('Commit')

    saved[path].undo[0].at = Date.now() - 8 * 24 * 60 * 60 * 1000
    localStorage.setItem('kromagit.undo', JSON.stringify(saved))
    setActivePinia(createPinia())
    useReposStore()
    await flushPromises()
    expect(useOpsStore().nextUndo).toBeNull()
  })

  it('undoes the very first commit by deleting HEAD instead of resetting', async () => {
    const ops = useOpsStore()
    api.runAction.mockResolvedValueOnce(outcome(null, 'h1'))
    await git.commit('first', false)
    api.runAction.mockResolvedValue(outcome('h1', null))
    await ops.undo()
    expect(lastAction()).toEqual({ type: 'deleteHeadRef' })
  })

  it('shows git errors as toasts and records no undo', async () => {
    const ops = useOpsStore()
    api.runAction.mockRejectedValue({ kind: 'git', message: 'fatal: boom' })
    await git.checkout('feature')
    const t = useUiStore().toasts.find((x) => x.kind === 'error')
    expect(t?.title).toBe('Checkout feature failed')
    expect(t?.detail).toBe('fatal: boom')
    expect(ops.nextUndo).toBeNull()
    expect(ops.running).toBeNull()
  })

  it('never discards without confirmation, and splits tracked from untracked', async () => {
    api.runAction.mockResolvedValue(outcome('h1', 'h1', 'backup-oid'))
    const files = [
      { path: 'a.ts', status: 'M' as const, additions: 1, deletions: 0 },
      { path: 'new.ts', status: '?' as const, additions: 3, deletions: 0 },
    ]
    const cancelled = git.discard(files)
    await answerDialog(false)
    await cancelled
    expect(api.runAction).not.toHaveBeenCalled()

    const confirmed = git.discard(files)
    await answerDialog(true)
    await confirmed
    expect(actions()[0]).toEqual({ type: 'discard', paths: ['a.ts'], untracked: ['new.ts'] })
    const ops = useOpsStore()
    expect(ops.nextUndo?.undo).toEqual([{ type: 'stashApplyOid', oid: 'backup-oid' }])
  })

  it('builds the right inverse for each partial-patch direction', async () => {
    const ops = useOpsStore()
    const target = { path: 'f.ts', source: 'unstaged' as const }
    const sel = [{ header: '@@ -1 +1 @@', lines: [1] }]
    api.runAction.mockResolvedValue(outcome('h1', 'h1', 'PATCH'))

    await git.applySelection(target, sel, 'stage')
    expect(ops.nextUndo?.undo).toEqual([{ type: 'applyPatch', patch: 'PATCH', cached: true, reverse: true }])

    await git.applySelection({ ...target, source: 'staged' }, sel, 'unstage')
    expect(ops.nextUndo?.undo).toEqual([{ type: 'applyPatch', patch: 'PATCH', cached: true, reverse: false }])

    const d = git.applySelection(target, sel, 'discard')
    await answerDialog(true)
    await d
    expect(ops.nextUndo?.undo).toEqual([{ type: 'applyPatch', patch: 'PATCH', cached: false, reverse: false }])
    expect(lastAction()).toMatchObject({ type: 'applySelection', source: 'unstaged', discard: true })
  })

  it('asks before force-deleting an unmerged branch', async () => {
    api.runAction
      .mockRejectedValueOnce({ kind: 'git', message: "error: the branch 'x' is not fully merged" })
      .mockResolvedValueOnce(outcome('h1', 'h1', 'tip-oid'))
    const p = git.deleteBranch('x')
    await answerDialog(true)
    await answerDialog(true)
    await p
    expect(actions()).toEqual([
      { type: 'deleteBranch', name: 'x', force: false },
      { type: 'deleteBranch', name: 'x', force: true },
    ])
    expect(useOpsStore().nextUndo?.undo).toEqual([{ type: 'restoreRef', refname: 'refs/heads/x', oid: 'tip-oid' }])
  })

  it('creates a branch from a prompt and undoes by switching back then deleting', async () => {
    api.runAction.mockResolvedValue({ before: { oid: 'h1', branch: 'main' }, beforeRefs: [], after: { oid: 'h1', branch: 'feat/a' }, data: null, output: '' })
    const p = git.createBranch()
    await answerDialog(true, { name: 'feat/a' }, { checkout: true })
    await p
    expect(actions()[0]).toEqual({ type: 'createBranch', name: 'feat/a', start: null, checkout: true })
    expect(useOpsStore().nextUndo?.undo).toEqual([
      { type: 'checkout', branch: 'main' },
      { type: 'deleteBranch', name: 'feat/a', force: true },
    ])
  })

  it('blocks a second action while one is running', async () => {
    let release!: (o: OpOutcome) => void
    api.runAction.mockReturnValueOnce(new Promise<OpOutcome>((r) => (release = r)))
    const first = git.fetchAll()
    await flushPromises(1)
    await git.fetchAll()
    expect(api.runAction).toHaveBeenCalledTimes(1)
    expect(useUiStore().toasts.some((t) => t.title === 'Please wait')).toBe(true)
    release(outcome('h1', 'h1'))
    await first
  })
})

describe('git progress', () => {
  beforeEach(() => setActivePinia(createPinia()))

  it('only shows progress for the repo being worked on, and clears when done', async () => {
    const { useProgressStore } = await import('@/stores/progress')
    const p = useProgressStore()
    p.receive({ repo: '/a', phase: 'Receiving objects', percent: 10 })
    expect(p.label).toBeNull()
    p.track('/a')
    p.receive({ repo: '/b', phase: 'Writing objects', percent: 50 })
    expect(p.label).toBeNull()
    p.receive({ repo: '/a', phase: 'Receiving objects', percent: 45 })
    expect(p.label).toBe('Receiving objects 45%')
    p.receive({ repo: '/a', phase: 'Enumerating objects', percent: null })
    expect(p.label).toBe('Enumerating objects')
    p.stop()
    expect(p.label).toBeNull()
    p.track('*')
    p.receive({ repo: '/new/clone', phase: 'Resolving deltas', percent: 100 })
    expect(p.label).toBe('Resolving deltas 100%')
  })
})

describe('push with submodules', () => {
  beforeEach(async () => {
    setActivePinia(createPinia())
    localStorage.clear()
    vi.clearAllMocks()
    api.getCommits.mockResolvedValue([])
    api.getRefs.mockResolvedValue({ branches: [], remotes: [{ name: 'origin', url: 'https://git.example.test/team/wl.git' }], tags: [], stashes: [], worktrees: [], submodules: [], lastFetch: null })
    api.getStatus.mockResolvedValue({ head: { branch: 'main', oid: 'h1', detached: false, upstream: 'origin/main', ahead: 1, behind: 0 }, staged: [], unstaged: [], operation: null })
    api.runAction.mockResolvedValue({ before: { oid: 'h1', branch: 'main' }, beforeRefs: [], after: { oid: 'h1', branch: 'main' }, data: null, output: '' })
    useReposStore()
    await flushPromises()
  })

  it('asks before also pushing a submodule, and does nothing if cancelled', async () => {
    api.submodulesToPush.mockResolvedValue([{ path: 'backend/monika', branch: 'demo', upstream: 'origin/demo', commits: 4 }])
    const p = git.push()
    await flushPromises(2)
    const d = useUiStore().dialog
    expect(d?.title).toBe('Also push backend/monika?')
    expect(d?.message).toBe('backend/monika → origin/demo (4 commits)')
    useUiStore().closeDialog(null)
    await p
    expect(api.runAction).not.toHaveBeenCalled()

    const q = git.push()
    await answerDialog(true)
    await q
    expect(lastAction()).toMatchObject({ type: 'push', force: false })
  })

  it('shows why a submodule blocks the push before pushing anything', async () => {
    api.submodulesToPush.mockRejectedValue({ kind: 'internal', message: "backend/monika points at d8a70109b, which isn't on its remote, and the submodule isn't on a branch." })
    await git.push()
    const t = useUiStore().toasts.find((x) => x.kind === 'error')
    expect(t?.title).toBe("Can't push main yet")
    expect(t?.detail).toContain('backend/monika points at d8a70109b')
    expect(api.runAction).not.toHaveBeenCalled()
  })

  it('pushes straight away when no submodule needs it', async () => {
    api.submodulesToPush.mockResolvedValue([])
    await git.push()
    expect(useUiStore().dialog).toBeNull()
    expect(lastAction()).toMatchObject({ type: 'push' })
  })
})
