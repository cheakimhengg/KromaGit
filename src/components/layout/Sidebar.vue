<script setup lang="ts">
import { computed, ref } from 'vue'
import {
  Archive, ArchiveRestore, Boxes, Check, Cloud, Copy, FolderTree, GitBranch, GitBranchPlus, GitMerge, GitPullRequestArrow, Globe,
  ChevronsDownUp, Pencil, Search, Tag as TagIcon, Trash2, ArrowUpFromLine, ArrowDownToLine, FolderOpen,
} from '@/lib/icons'
import SidebarSection from './SidebarSection.vue'
import RefTree from './RefTree.vue'
import { buildRefTree, matchesFilter } from '@/lib/ref-tree'
import { relativeTime } from '@/lib/format'
import { useReposStore } from '@/stores/repos'
import { useUiStore, type MenuItem } from '@/stores/ui'
import type { Branch, Stash, Submodule, Tag, Worktree } from '@/types/git'
import * as git from '@/actions/git'

const repos = useReposStore()
const ui = useUiStore()
const filter = ref('')
const snapshot = computed(() => repos.active?.snapshot ?? null)
const filtering = computed(() => filter.value.trim() !== '')

const localBranches = computed(() => (snapshot.value?.branches ?? []).filter((b) => matchesFilter(b.name, filter.value)))
const branchTree = computed(() => buildRefTree(localBranches.value, (b) => b.name))

const remotes = computed(() =>
  (snapshot.value?.remotes ?? []).map((r) => {
    const names = r.branches.filter((b) => matchesFilter(`${r.name}/${b}`, filter.value))
    return { remote: r, count: names.length, tree: buildRefTree(names, (n) => n) }
  }),
)
const remoteCount = computed(() => remotes.value.reduce((n, r) => n + r.count, 0))
const tags = computed(() => (snapshot.value?.tags ?? []).filter((t) => matchesFilter(t.name, filter.value)))
const stashes = computed(() => (snapshot.value?.stashes ?? []).filter((s) => matchesFilter(s.message, filter.value)))
const worktrees = computed(() => (snapshot.value?.worktrees ?? []).filter((w) => matchesFilter(`${w.path} ${w.branch}`, filter.value)))
const submodules = computed(() => (snapshot.value?.submodules ?? []).filter((s) => matchesFilter(s.path, filter.value)))

function branchMenu(e: MouseEvent, b: Branch) {
  const current = snapshot.value?.currentBranch ?? 'HEAD'
  const items: MenuItem[] = []
  if (!b.current) {
    items.push(
      { label: `Checkout ${b.name}`, icon: Check, action: () => git.checkout(b.name) },
      { separator: true },
      { label: `Merge ${b.name} into ${current}`, icon: GitMerge, action: () => git.merge(b.name) },
      { label: `Fast-forward ${current} to ${b.name}`, icon: ArrowUpFromLine, action: () => git.fastForward(b.name) },
      { label: `Rebase ${current} onto ${b.name}`, icon: GitPullRequestArrow, action: () => git.rebase(b.name) },
      { separator: true },
    )
  }
  items.push(
    { label: 'New branch from here…', icon: GitBranchPlus, action: () => git.createBranch({ ref: b.name, label: b.name }) },
    { label: 'Rename…', icon: Pencil, action: () => git.renameBranch(b.name) },
    { label: b.upstream ? 'Push' : 'Push and set upstream', icon: ArrowUpFromLine, action: () => git.pushBranch(b) },
    { label: 'Copy name', icon: Copy, action: () => git.copyText(b.name) },
  )
  if (!b.current) items.push({ separator: true }, { label: `Delete ${b.name}…`, icon: Trash2, danger: true, action: () => git.deleteBranch(b.name) })
  ui.openMenu(e, items)
}

function remoteMenu(e: MouseEvent, remote: string, branch: string) {
  const full = `${remote}/${branch}`
  const current = snapshot.value?.currentBranch ?? 'HEAD'
  ui.openMenu(e, [
    { label: `Checkout ${branch} (tracking ${full})`, icon: Check, action: () => git.checkoutRemote(full, remote) },
    { separator: true },
    { label: `Merge ${full} into ${current}`, icon: GitMerge, action: () => git.merge(full) },
    { label: `Fast-forward ${current} to ${full}`, icon: ArrowUpFromLine, action: () => git.fastForward(full) },
    { label: `Rebase ${current} onto ${full}`, icon: GitPullRequestArrow, action: () => git.rebase(full) },
    { separator: true },
    { label: 'Copy name', icon: Copy, action: () => git.copyText(full) },
    { separator: true },
    { label: `Delete ${full} on remote…`, icon: Trash2, danger: true, action: () => git.deleteRemoteBranch(remote, branch) },
  ])
}

function tagMenu(e: MouseEvent, t: Tag) {
  ui.openMenu(e, [
    { label: `Checkout ${t.name}`, icon: Check, action: () => git.checkoutCommit(t.hash) },
    { label: 'New branch from tag…', icon: GitBranchPlus, action: () => git.createBranch({ ref: t.name, label: t.name }) },
    { label: 'Copy name', icon: Copy, action: () => git.copyText(t.name) },
    { separator: true },
    { label: `Delete ${t.name}…`, icon: Trash2, danger: true, action: () => git.deleteTag(t.name) },
  ])
}

const inRepo = (rel: string) => `${(repos.activeTab?.path ?? '').replace(/[\\/]+$/, '')}/${rel}`

async function copyText(text: string) {
  await navigator.clipboard.writeText(text).catch(() => undefined)
  ui.toast({ kind: 'success', title: 'Path copied' }, 1500)
}

function openSubmodule(s: Submodule) {
  if (s.status === 'uninitialized') void git.updateSubmodule(s.path)
  else void repos.openRepoAt(inRepo(s.path))
}

function submoduleMenu(e: MouseEvent, s: Submodule) {
  const uninit = s.status === 'uninitialized'
  ui.openMenu(e, [
    { heading: true, mono: true, label: s.path },
    { label: 'Open as repository', icon: FolderOpen, disabled: uninit, action: () => repos.openRepoAt(inRepo(s.path)) },
    { label: uninit ? 'Initialize and check out' : 'Update (checkout recorded commit)', icon: ArrowDownToLine, action: () => git.updateSubmodule(s.path) },
    { separator: true },
    { label: 'Copy path', icon: Copy, action: () => copyText(inRepo(s.path)) },
  ])
}

function worktreeMenu(e: MouseEvent, w: Worktree) {
  const here = (repos.activeTab?.path ?? '').replace(/\/+$/, '') === w.path.replace(/\/+$/, '')
  ui.openMenu(e, [
    { heading: true, mono: true, label: w.path },
    { label: 'Open as repository', icon: FolderOpen, disabled: w.isMain || here || w.prunable, action: () => repos.openRepoAt(w.path) },
    { label: 'Copy path', icon: Copy, action: () => copyText(w.path) },
    { separator: true },
    w.prunable
      ? { label: 'Clean up (folder is gone)', icon: Trash2, action: () => git.removeWorktree(w) }
      : { label: 'Remove worktree…', icon: Trash2, danger: true, disabled: w.isMain || here, action: () => git.removeWorktree(w) },
  ])
}

function stashMenu(e: MouseEvent, s: Stash) {
  ui.openMenu(e, [
    { label: 'Pop (apply and remove)', icon: ArchiveRestore, action: () => git.stashPop(s.index) },
    { label: 'Apply (keep stash)', icon: Archive, action: () => git.stashApply(s.index) },
    { separator: true },
    { label: 'Drop…', icon: Trash2, danger: true, action: () => git.stashDrop(s.index, s.message) },
  ])
}

const SECTIONS: [string, boolean][] = [
  ['Branches', true], ['Remotes', true], ['Tags', false], ['Stashes', true], ['Worktrees', false], ['Submodules', false],
]
const anySectionOpen = computed(() => SECTIONS.some(([t, d]) => ui.sidebarSections[t] ?? d))
function collapseAllSections() {
  for (const [t] of SECTIONS) ui.sidebarSections[t] = false
}
</script>

<template>
  <aside class="flex h-full flex-col border-r border-line bg-surface">
    <div class="flex h-11 shrink-0 items-center gap-1 border-b border-line px-2">
      <div class="relative flex-1">
        <Search :size="13" class="gw-search-icon" />
        <input v-model="filter" class="gw-input gw-search" placeholder="Filter refs…" spellcheck="false" />
      </div>
      <button
        type="button" class="rounded p-1.5 text-faint hover:bg-hover hover:text-fg disabled:opacity-30 disabled:hover:bg-transparent"
        :disabled="!anySectionOpen"
        title="Collapse all sections"
        @click="collapseAllSections"
      >
        <ChevronsDownUp :size="16" />
      </button>
    </div>

    <div v-if="snapshot" class="min-h-0 flex-1 overflow-y-auto px-1.5 pb-3">
      <SidebarSection title="Branches" :icon="GitBranch" :count="localBranches.length">
        <RefTree
          :nodes="branchTree"
          :force-open="filtering"
          :drag-ref="(b: Branch) => ({ kind: 'local', name: b.name })"
          @select="(b: Branch) => !b.current && git.checkout(b.name)"
          @menu="(e: MouseEvent, b: Branch) => branchMenu(e, b)"
        >
          <template #leaf="{ item, label }">
            <Check v-if="item.current" :size="14" :stroke-width="2.25" class="shrink-0 text-accent" />
            <GitBranch v-else :size="14" class="shrink-0 text-faint" />
            <span class="flex-1 truncate" :class="item.current ? 'font-semibold text-fg' : 'text-fg/85'">{{ label }}</span>
            <span v-if="item.upstreamGone" class="rounded bg-danger/15 px-1 text-[10px] text-danger" title="Upstream branch was deleted">gone</span>
            <span v-if="item.ahead" class="font-mono text-[11px] text-success" :title="`${item.ahead} ahead of ${item.upstream ?? 'upstream'}`">↑{{ item.ahead }}</span>
            <span v-if="item.behind" class="font-mono text-[11px] text-warning" :title="`${item.behind} behind ${item.upstream ?? 'upstream'}`">↓{{ item.behind }}</span>
          </template>
        </RefTree>
      </SidebarSection>

      <SidebarSection title="Remotes" :icon="Cloud" :count="remoteCount">
        <div v-for="r in remotes" :key="r.remote.name">
          <div class="flex h-7 shrink-0 items-center whitespace-nowrap gap-1.5 px-2 text-[13px] text-muted" :title="r.remote.url">
            <Globe :size="14" class="text-faint" /><span class="flex-1 truncate">{{ r.remote.name }}</span>
          </div>
          <RefTree
            :nodes="r.tree"
            :base-depth="1"
            :force-open="filtering"
            :drag-ref="(n: string) => ({ kind: 'remote', name: `${r.remote.name}/${n}` })"
            @select="(n: string) => git.checkoutRemote(`${r.remote.name}/${n}`, r.remote.name)"
            @menu="(e: MouseEvent, n: string) => remoteMenu(e, r.remote.name, n)"
          >
            <template #leaf="{ label }">
              <GitBranch :size="14" class="shrink-0 text-faint" /><span class="truncate text-fg/85">{{ label }}</span>
            </template>
          </RefTree>
        </div>
      </SidebarSection>

      <SidebarSection title="Tags" :icon="TagIcon" :count="tags.length" :default-open="false">
        <div
          v-for="t in tags" :key="t.name"
          class="flex h-7 shrink-0 items-center whitespace-nowrap gap-1.5 rounded pr-2 pl-5 text-[13px] hover:bg-hover"
          @contextmenu="tagMenu($event, t)"
          @dblclick="git.checkoutCommit(t.hash)"
        >
          <TagIcon :size="14" class="shrink-0 text-faint" /><span class="flex-1 truncate text-fg/85">{{ t.name }}</span>
          <span class="font-mono text-[11px] text-faint">{{ t.hash.slice(0, 7) }}</span>
        </div>
      </SidebarSection>

      <SidebarSection title="Stashes" :icon="Archive" :count="stashes.length">
        <div v-for="s in stashes" :key="s.index" class="flex h-7 cursor-pointer items-center gap-1.5 rounded pr-2 pl-5 text-[13px] hover:bg-hover" :title="`${s.message} — right-click for actions`" @contextmenu="stashMenu($event, s)">
          <Archive :size="14" class="shrink-0 text-faint" />
          <span class="flex-1 truncate text-fg/85">{{ s.message }}</span>
          <span class="shrink-0 text-[11px] text-faint">{{ relativeTime(s.date) }}</span>
        </div>
      </SidebarSection>

      <SidebarSection title="Worktrees" :icon="FolderTree" :count="worktrees.length" :default-open="false">
        <div
          v-for="w in worktrees" :key="w.path"
          class="flex h-7 shrink-0 cursor-pointer items-center whitespace-nowrap gap-1.5 rounded pr-2 pl-5 text-[13px] hover:bg-hover"
          :title="w.prunable ? `${w.path} — folder is gone; right-click to clean up` : w.isMain ? w.path : `${w.path} — double-click to open`"
          @dblclick="!w.isMain && !w.prunable && repos.openRepoAt(w.path)"
          @contextmenu="worktreeMenu($event, w)"
        >
          <FolderTree :size="14" class="shrink-0 text-faint" />
          <span class="flex-1 truncate" :class="w.prunable ? 'text-faint line-through' : 'text-fg/85'">{{ w.path.split('/').pop() }}</span>
          <span class="truncate text-[11px]" :class="w.prunable ? 'text-warning' : 'text-faint'">{{ w.prunable ? 'missing' : w.branch }}</span>
        </div>
      </SidebarSection>

      <SidebarSection title="Submodules" :icon="Boxes" :count="submodules.length" :default-open="false">
        <div
          v-for="s in submodules" :key="s.path"
          class="flex h-7 shrink-0 cursor-pointer items-center whitespace-nowrap gap-1.5 rounded pr-2 pl-5 text-[13px] hover:bg-hover"
          :title="s.status === 'uninitialized' ? `${s.path} — not checked out yet; double-click to initialize` : `${s.path} — double-click to open`"
          @dblclick="openSubmodule(s)"
          @contextmenu="submoduleMenu($event, s)"
        >
          <Boxes :size="14" class="shrink-0 text-faint" />
          <span class="flex-1 truncate" :class="s.status === 'uninitialized' ? 'text-faint' : 'text-fg/85'">{{ s.path }}</span>
          <span v-if="s.status === 'modified'" class="h-1.5 w-1.5 rounded-full bg-warning" title="Points to a different commit than recorded" />
          <span v-else-if="s.status === 'uninitialized'" class="text-[11px] text-faint">not checked out</span>
        </div>
      </SidebarSection>
    </div>
  </aside>
</template>
