import { reactive } from 'vue'

export interface DragRef {
  kind: 'local' | 'remote'
  name: string
}

/** The branch being dragged (sidebar or graph) and the branch under the pointer; App draws the ghost from this. */
export const refDrag = reactive<{ ref: DragRef | null; x: number; y: number; target: DragRef | null }>({ ref: null, x: 0, y: 0, target: null })

let dropHandler: ((source: DragRef, target: DragRef, e: PointerEvent) => void) | null = null
export function onRefDrop(fn: typeof dropHandler) {
  dropHandler = fn
}

/** Marks an element as a branch that can be dragged and dropped on. */
export function refAttrs(r: DragRef) {
  return { 'data-ref-kind': r.kind, 'data-ref-name': r.name }
}

const sameRef = (a: DragRef, b: DragRef) => a.kind === b.kind && a.name === b.name

function refAt(x: number, y: number): { el: Element; ref: DragRef } | null {
  const el = document.elementFromPoint(x, y)?.closest('[data-ref-name]')
  const kind = el?.getAttribute('data-ref-kind')
  const name = el?.getAttribute('data-ref-name')
  if (!el || !name || (kind !== 'local' && kind !== 'remote')) return null
  return { el, ref: { kind, name } }
}

/** Pointer-based so it works the same in every webview; a short move threshold keeps clicks and double-clicks working. */
export function startRefDrag(e: PointerEvent, r: DragRef) {
  if (e.button !== 0 || e.ctrlKey || e.metaKey) return
  const sx = e.clientX
  const sy = e.clientY
  let active = false
  let overEl: Element | null = null

  const setOver = (el: Element | null) => {
    if (el === overEl) return
    overEl?.classList.remove('kg-drop-target')
    el?.classList.add('kg-drop-target')
    overEl = el
  }
  const cleanup = () => {
    window.removeEventListener('pointermove', move)
    window.removeEventListener('pointerup', up)
    window.removeEventListener('keydown', key, true)
    setOver(null)
    refDrag.ref = null
    refDrag.target = null
    document.body.classList.remove('kg-dragging-ref')
  }
  const move = (ev: PointerEvent) => {
    if (!active) {
      if (Math.hypot(ev.clientX - sx, ev.clientY - sy) < 6) return
      active = true
      refDrag.ref = r
      window.getSelection()?.removeAllRanges()
      document.body.classList.add('kg-dragging-ref')
    }
    refDrag.x = ev.clientX
    refDrag.y = ev.clientY
    const hit = refAt(ev.clientX, ev.clientY)
    const valid = hit && !sameRef(hit.ref, r) ? hit : null
    setOver(valid?.el ?? null)
    refDrag.target = valid?.ref ?? null
  }
  const up = (ev: PointerEvent) => {
    const target = refDrag.target
    const wasActive = active
    cleanup()
    if (!wasActive) return
    const swallow = (c: Event) => {
      c.stopPropagation()
      c.preventDefault()
    }
    window.addEventListener('click', swallow, { capture: true, once: true })
    setTimeout(() => window.removeEventListener('click', swallow, { capture: true }), 0)
    if (target && dropHandler) dropHandler(r, target, ev)
  }
  const key = (ev: KeyboardEvent) => {
    if (ev.key !== 'Escape' || !active) return
    ev.stopPropagation()
    cleanup()
  }
  window.addEventListener('pointermove', move)
  window.addEventListener('pointerup', up)
  window.addEventListener('keydown', key, true)
}
