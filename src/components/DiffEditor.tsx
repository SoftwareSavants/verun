import { Component, createSignal, createEffect, on, onCleanup, Show } from 'solid-js'
import { MergeView, unifiedMergeView } from '@codemirror/merge'
import { EditorState, StateEffect, StateField, RangeSetBuilder, type Extension } from '@codemirror/state'
import { EditorView, lineNumbers, drawSelection, highlightSpecialChars, keymap, gutter, GutterMarker, Decoration, WidgetType, type DecorationSet } from '@codemirror/view'
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands'
import { syntaxHighlighting, foldGutter, bracketMatching, indentOnInput } from '@codemirror/language'
import { search, searchKeymap } from '@codemirror/search'
import { Loader2, AlertCircle, Columns2, Rows2, FileText, MessageSquarePlus, Send, Trash2 } from 'lucide-solid'
import * as ipc from '../lib/ipc'
import type { DiffContents } from '../types'
import { openFilePinned, setMainView, type DiffSource } from '../store/editorView'
import { setChatPrefillRequest } from '../store/ui'
import {
  addReviewComment,
  updateReviewComment,
  removeReviewComment,
  clearReviewComments,
  reviewCommentsForTask,
  reviewCommentsForFile,
  formatReviewCommentsForChat,
  type DiffReviewComment,
  type DiffSide,
} from '../store/diffReview'
import { langFromExt, verunTheme, selectionAwareActiveLine } from './CodeEditor'
import { verunHighlightStyle } from './verunHighlightStyle'
import { BreadcrumbBar } from './BreadcrumbBar'
import { createSearchPanel, searchPanelTheme } from './SearchPanel'

interface Props {
  taskId: string
  source: DiffSource
  relativePath: string
}

const STATUS_LABELS: Record<string, string> = { A: 'Added', M: 'Modified', D: 'Deleted', R: 'Renamed' }
const STATUS_COLORS: Record<string, string> = {
  A: 'text-emerald-400',
  M: 'text-amber-400',
  D: 'text-red-400',
  R: 'text-blue-400',
}

// Override @codemirror/merge's default change indicators (a 2px bottom
// gradient that reads as a wavy underline) with solid GitHub/VS Code-style
// background fills on changed lines and per-character changes.
// Exported for unit tests — @codemirror/merge's default `&light`/`&dark`
// selectors are gated on `.cm-dark` which verunTheme intentionally doesn't
// add, so the collapsed-lines override must use theme-aware CSS vars.
export const MERGE_OVERRIDE_SPEC: Record<string, Record<string, string>> = {
  // Per-character changes — solid background, no underline gradient
  '&.cm-merge-a .cm-changedText, &.cm-merge-a .cm-deletedChunk .cm-deletedText, & .cm-deletedChunk .cm-deletedText': {
    background: 'rgba(248, 81, 73, 0.4)',
    backgroundImage: 'none',
  },
  '&.cm-merge-b .cm-changedText': {
    background: 'rgba(63, 185, 80, 0.4)',
    backgroundImage: 'none',
  },
  '&.cm-merge-b .cm-deletedText': {
    background: 'rgba(248, 81, 73, 0.4)',
    backgroundImage: 'none',
  },
  // Whole-line tinting
  '&.cm-merge-a .cm-changedLine, & .cm-deletedChunk, & .cm-deletedLine': {
    backgroundColor: 'rgba(248, 81, 73, 0.12)',
  },
  '&.cm-merge-b .cm-changedLine, & .cm-inlineChangedLine, & .cm-insertedLine': {
    backgroundColor: 'rgba(63, 185, 80, 0.12)',
  },
  // Gutter markers
  '&.cm-merge-a .cm-changedLineGutter, & .cm-deletedLineGutter': {
    background: 'rgba(248, 81, 73, 0.6)',
  },
  '&.cm-merge-b .cm-changedLineGutter': {
    background: 'rgba(63, 185, 80, 0.6)',
  },
  // "X unchanged lines" collapsed pill — replace @codemirror/merge's default
  // gradient (scoped to `&light`/`&dark` via `.cm-dark`, which we don't set)
  // with theme-aware vars so it flips correctly with `[data-theme]`.
  '.cm-collapsedLines': {
    color: 'var(--text-muted)',
    background: 'linear-gradient(to bottom, transparent 0, var(--surface-2) 30%, var(--surface-2) 70%, transparent 100%)',
  },
  // Inline code review gutter + block widgets
  '.cm-review-gutter': {
    width: '22px',
    cursor: 'pointer',
    userSelect: 'none',
  },
  '.cm-review-gutter .cm-gutterElement': {
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    padding: '0',
  },
  '.cm-review-add-btn': {
    width: '16px',
    height: '16px',
    borderRadius: '4px',
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    fontSize: '12px',
    lineHeight: '1',
    color: 'var(--accent)',
    backgroundColor: 'transparent',
    opacity: '0',
    transition: 'opacity 100ms ease, background-color 100ms ease',
  },
  '.cm-review-gutter .cm-gutterElement:hover .cm-review-add-btn': {
    opacity: '1',
    backgroundColor: 'color-mix(in srgb, var(--accent) 18%, transparent)',
  },
  '.cm-review-add-btn.has-comments': {
    opacity: '1',
    fontSize: '10px',
    fontWeight: '600',
    backgroundColor: 'color-mix(in srgb, var(--accent) 22%, transparent)',
  },
  '.cm-review-card': {
    margin: '4px 12px 6px 12px',
    padding: '8px 10px',
    borderRadius: '8px',
    backgroundColor: 'var(--surface-2)',
    border: '1px solid var(--border-subtle)',
    fontFamily: 'var(--font-sans, Inter, system-ui, sans-serif)',
    fontSize: '12px',
    lineHeight: '1.45',
    color: 'var(--text-primary)',
    whiteSpace: 'normal',
  },
}
const mergeOverrideTheme = EditorView.theme(MERGE_OVERRIDE_SPEC)

interface ReviewDraft {
  side: DiffSide
  startLine: number
  endLine: number
  lineText: string
  editingId?: string
  initialBody?: string
}

interface ReviewRenderState {
  comments: DiffReviewComment[]
  draft: ReviewDraft | null
}

const setReviewRenderState = StateEffect.define<ReviewRenderState>()

class ReviewGutterMarker extends GutterMarker {
  constructor(private count: number) { super() }
  eq(other: ReviewGutterMarker) { return this.count === other.count }
  toDOM() {
    const btn = document.createElement('span')
    btn.className = this.count > 0 ? 'cm-review-add-btn has-comments' : 'cm-review-add-btn'
    btn.textContent = this.count > 0 ? String(this.count) : '+'
    btn.title = this.count > 0 ? `${this.count} comment(s) — click to add another` : 'Add review comment'
    return btn
  }
}

interface ReviewCallbacks {
  onStartDraft: (side: DiffSide, startLine: number, endLine: number, lineText: string) => void
  onSubmitDraft: (draft: ReviewDraft, body: string) => void
  onCancelDraft: () => void
  onEditComment: (comment: DiffReviewComment) => void
  onDeleteComment: (id: string) => void
}

class SavedCommentWidget extends WidgetType {
  constructor(
    private comment: DiffReviewComment,
    private callbacks: ReviewCallbacks,
  ) { super() }

  eq(other: SavedCommentWidget) {
    return this.comment.id === other.comment.id && this.comment.body === other.comment.body
  }

  toDOM() {
    const wrap = document.createElement('div')
    wrap.className = 'cm-review-card'
    wrap.dataset.reviewCommentId = this.comment.id

    const header = document.createElement('div')
    header.style.cssText = 'display:flex;align-items:center;gap:8px;margin-bottom:4px;font-size:11px;color:var(--text-dim);'
    const loc = this.comment.startLine === this.comment.endLine
      ? `Line ${this.comment.startLine}`
      : `Lines ${this.comment.startLine}-${this.comment.endLine}`
    const locSpan = document.createElement('span')
    locSpan.style.cssText = 'font-family:var(--font-mono,monospace);color:var(--accent);font-weight:500;'
    locSpan.textContent = this.comment.side === 'old' ? `${loc} (removed)` : loc
    header.appendChild(locSpan)

    const spacer = document.createElement('span')
    spacer.style.flex = '1'
    header.appendChild(spacer)

    const editBtn = document.createElement('button')
    editBtn.type = 'button'
    editBtn.textContent = 'Edit'
    editBtn.style.cssText = 'background:none;border:none;color:var(--text-dim);cursor:pointer;font-size:11px;padding:1px 4px;'
    editBtn.addEventListener('click', (e) => {
      e.stopPropagation()
      this.callbacks.onEditComment(this.comment)
    })
    header.appendChild(editBtn)

    const delBtn = document.createElement('button')
    delBtn.type = 'button'
    delBtn.textContent = 'Delete'
    delBtn.style.cssText = 'background:none;border:none;color:var(--text-dim);cursor:pointer;font-size:11px;padding:1px 4px;'
    delBtn.addEventListener('click', (e) => {
      e.stopPropagation()
      this.callbacks.onDeleteComment(this.comment.id)
    })
    header.appendChild(delBtn)

    const body = document.createElement('div')
    body.style.cssText = 'white-space:pre-wrap;word-break:break-word;color:var(--text-primary);'
    body.textContent = this.comment.body

    wrap.appendChild(header)
    wrap.appendChild(body)
    return wrap
  }

  ignoreEvent() { return true }
}

class DraftCommentWidget extends WidgetType {
  constructor(
    private draft: ReviewDraft,
    private callbacks: ReviewCallbacks,
  ) { super() }

  eq(other: DraftCommentWidget) {
    return this.draft.side === other.draft.side
      && this.draft.startLine === other.draft.startLine
      && this.draft.endLine === other.draft.endLine
      && this.draft.editingId === other.draft.editingId
  }

  toDOM() {
    const wrap = document.createElement('div')
    wrap.className = 'cm-review-card'
    wrap.dataset.reviewDraft = 'true'

    const title = document.createElement('div')
    title.style.cssText = 'font-size:11px;color:var(--text-dim);margin-bottom:6px;font-family:var(--font-mono,monospace);'
    const loc = this.draft.startLine === this.draft.endLine
      ? `Line ${this.draft.startLine}`
      : `Lines ${this.draft.startLine}-${this.draft.endLine}`
    title.textContent = this.draft.editingId ? `Edit comment on ${loc}` : `Comment on ${loc}`
    wrap.appendChild(title)

    const ta = document.createElement('textarea')
    ta.rows = 2
    ta.placeholder = 'Leave a review comment… (⌘Enter to save, Esc to cancel)'
    ta.value = this.draft.initialBody ?? ''
    ta.style.cssText = 'width:100%;box-sizing:border-box;resize:vertical;padding:6px 8px;border-radius:6px;background:var(--surface-0);color:var(--text-primary);border:1px solid var(--border-subtle);font-family:inherit;font-size:12px;line-height:1.4;outline:none;'

    const submit = () => {
      const text = ta.value.trim()
      if (!text) return
      this.callbacks.onSubmitDraft(this.draft, text)
    }

    ta.addEventListener('keydown', (e) => {
      e.stopPropagation()
      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
        e.preventDefault()
        submit()
      } else if (e.key === 'Escape') {
        e.preventDefault()
        this.callbacks.onCancelDraft()
      }
    })
    wrap.appendChild(ta)

    const actions = document.createElement('div')
    actions.style.cssText = 'display:flex;justify-content:flex-end;gap:6px;margin-top:6px;'

    const cancelBtn = document.createElement('button')
    cancelBtn.type = 'button'
    cancelBtn.textContent = 'Cancel'
    cancelBtn.style.cssText = 'padding:3px 8px;border-radius:5px;border:1px solid var(--border-subtle);background:transparent;color:var(--text-muted);font-size:11px;cursor:pointer;'
    cancelBtn.addEventListener('click', (e) => {
      e.stopPropagation()
      this.callbacks.onCancelDraft()
    })

    const saveBtn = document.createElement('button')
    saveBtn.type = 'button'
    saveBtn.textContent = this.draft.editingId ? 'Save' : 'Add comment'
    saveBtn.style.cssText = 'padding:3px 10px;border-radius:5px;border:none;background:var(--accent);color:#000;font-weight:500;font-size:11px;cursor:pointer;'
    saveBtn.addEventListener('click', (e) => {
      e.stopPropagation()
      submit()
    })

    actions.appendChild(cancelBtn)
    actions.appendChild(saveBtn)
    wrap.appendChild(actions)

    queueMicrotask(() => {
      ta.focus()
      ta.selectionStart = ta.selectionEnd = ta.value.length
    })
    return wrap
  }

  ignoreEvent() { return true }
}

function buildReviewExtension(side: DiffSide, callbacks: ReviewCallbacks): Extension[] {
  const reviewStateField = StateField.define<ReviewRenderState>({
    create: () => ({ comments: [], draft: null }),
    update(value, tr) {
      for (const eff of tr.effects) {
        if (eff.is(setReviewRenderState)) return eff.value
      }
      return value
    },
  })

  const reviewDecos = StateField.define<DecorationSet>({
    create: () => Decoration.none,
    update(decos, tr) {
      let changed = false
      for (const eff of tr.effects) {
        if (eff.is(setReviewRenderState)) changed = true
      }
      if (!changed && !tr.docChanged) return decos

      const state = tr.state.field(reviewStateField)
      const doc = tr.state.doc
      const builder = new RangeSetBuilder<Decoration>()

      // Collect per-line block widgets sorted by line end pos
      type Entry = { pos: number; order: number; deco: Decoration }
      const entries: Entry[] = []
      const sideComments = state.comments.filter(c => c.side === side)
      for (let i = 0; i < sideComments.length; i++) {
        const c = sideComments[i]
        if (state.draft?.editingId === c.id) continue
        const lineNo = Math.min(Math.max(1, c.endLine), doc.lines)
        const pos = doc.line(lineNo).to
        entries.push({
          pos,
          order: i,
          deco: Decoration.widget({
            widget: new SavedCommentWidget(c, callbacks),
            block: true,
            side: 1,
          }),
        })
      }

      if (state.draft && state.draft.side === side) {
        const lineNo = Math.min(Math.max(1, state.draft.endLine), doc.lines)
        const pos = doc.line(lineNo).to
        entries.push({
          pos,
          order: 10_000,
          deco: Decoration.widget({
            widget: new DraftCommentWidget(state.draft, callbacks),
            block: true,
            side: 1,
          }),
        })
      }

      entries.sort((a, b) => a.pos - b.pos || a.order - b.order)
      for (const e of entries) builder.add(e.pos, e.pos, e.deco)
      return builder.finish()
    },
    provide: (f) => EditorView.decorations.from(f),
  })

  const reviewGutter = gutter({
    class: 'cm-review-gutter',
    lineMarker(view, line) {
      const lineNo = view.state.doc.lineAt(line.from).number
      const list = view.state.field(reviewStateField).comments
      let count = 0
      for (const c of list) {
        if (c.side === side && c.endLine === lineNo) count++
      }
      return new ReviewGutterMarker(count)
    },
    lineMarkerChange(update) {
      return update.transactions.some(tr => tr.effects.some(e => e.is(setReviewRenderState)))
    },
    domEventHandlers: {
      mousedown(view, line) {
        const clickedLine = view.state.doc.lineAt(line.from).number
        const sel = view.state.selection.main
        let startLine = clickedLine
        let endLine = clickedLine
        if (!sel.empty) {
          const selStart = view.state.doc.lineAt(sel.from).number
          const selEnd = view.state.doc.lineAt(Math.max(sel.from, sel.to - (sel.to > sel.from && view.state.doc.lineAt(sel.to).from === sel.to ? 1 : 0))).number
          if (clickedLine >= selStart && clickedLine <= selEnd) {
            startLine = selStart
            endLine = selEnd
          }
        }
        const fromPos = view.state.doc.line(startLine).from
        const toPos = view.state.doc.line(endLine).to
        const lineText = view.state.sliceDoc(fromPos, toPos)
        callbacks.onStartDraft(side, startLine, endLine, lineText)
        return true
      },
    },
  })

  return [reviewStateField, reviewDecos, reviewGutter]
}

function buildSideExtensions(path: string, readOnly: boolean, side: DiffSide, callbacks: ReviewCallbacks): Extension[] {
  const lang = langFromExt(path)
  return [
    verunTheme,
    mergeOverrideTheme,
    searchPanelTheme,
    syntaxHighlighting(verunHighlightStyle),
    ...buildReviewExtension(side, callbacks),
    lineNumbers(),
    selectionAwareActiveLine(),
    highlightSpecialChars(),
    drawSelection(),
    indentOnInput(),
    bracketMatching(),
    foldGutter({ openText: '\u25BE', closedText: '\u25B8' }),
    history(),
    search({ top: true, createPanel: createSearchPanel }),
    EditorView.lineWrapping,
    EditorState.readOnly.of(readOnly),
    keymap.of([...defaultKeymap, ...searchKeymap, ...historyKeymap]),
    ...(lang ? [lang] : []),
  ]
}

export const DiffEditor: Component<Props> = (props) => {
  const [loading, setLoading] = createSignal(true)
  const [error, setError] = createSignal<string | null>(null)
  const [contents, setContents] = createSignal<DiffContents | null>(null)
  const [orientation, setOrientation] = createSignal<'a-b' | 'inline'>('a-b')
  const [activeDraft, setActiveDraft] = createSignal<ReviewDraft | null>(null)

  let containerEl: HTMLDivElement | undefined
  let mergeView: MergeView | undefined
  let unifiedView: EditorView | undefined
  let detachAnchor: (() => void) | undefined

  const fileComments = () => reviewCommentsForFile(props.taskId, props.relativePath)
  const taskComments = () => reviewCommentsForTask(props.taskId)

  const syncReviewViews = () => {
    const payload: ReviewRenderState = { comments: fileComments(), draft: activeDraft() }
    const eff = setReviewRenderState.of(payload)
    if (mergeView) {
      mergeView.a.dispatch({ effects: eff })
      mergeView.b.dispatch({ effects: eff })
    }
    if (unifiedView) {
      unifiedView.dispatch({ effects: eff })
    }
  }

  const reviewCallbacks: ReviewCallbacks = {
    onStartDraft(side, startLine, endLine, lineText) {
      setActiveDraft({ side, startLine, endLine, lineText })
    },
    onSubmitDraft(draft, body) {
      if (draft.editingId) {
        updateReviewComment(draft.editingId, body)
      } else {
        addReviewComment({
          taskId: props.taskId,
          relativePath: props.relativePath,
          side: draft.side,
          startLine: draft.startLine,
          endLine: draft.endLine,
          lineText: draft.lineText,
          body,
        })
      }
      setActiveDraft(null)
    },
    onCancelDraft() {
      setActiveDraft(null)
    },
    onEditComment(comment) {
      setActiveDraft({
        side: comment.side,
        startLine: comment.startLine,
        endLine: comment.endLine,
        lineText: comment.lineText,
        editingId: comment.id,
        initialBody: comment.body,
      })
    },
    onDeleteComment(id) {
      removeReviewComment(id)
    },
  }

  const handleCommentSelection = () => {
    const pickView = (): { view: EditorView; side: DiffSide } | null => {
      if (unifiedView) return { view: unifiedView, side: 'new' }
      if (mergeView) {
        if (!mergeView.a.state.selection.main.empty) return { view: mergeView.a, side: 'old' }
        return { view: mergeView.b, side: 'new' }
      }
      return null
    }
    const target = pickView()
    if (!target) return
    const { view, side } = target
    const sel = view.state.selection.main
    const startLine = view.state.doc.lineAt(sel.from).number
    const endPos = !sel.empty && view.state.doc.lineAt(sel.to).from === sel.to ? sel.to - 1 : sel.to
    const endLine = view.state.doc.lineAt(Math.max(sel.from, endPos)).number
    const fromPos = view.state.doc.line(startLine).from
    const toPos = view.state.doc.line(endLine).to
    setActiveDraft({
      side,
      startLine,
      endLine,
      lineText: view.state.sliceDoc(fromPos, toPos),
    })
  }

  const handleSendReviewToChat = () => {
    const items = taskComments()
    if (items.length === 0) return
    const formatted = formatReviewCommentsForChat(items)
    clearReviewComments(props.taskId)
    setActiveDraft(null)
    setMainView(props.taskId, 'session')
    setChatPrefillRequest({ text: formatted, mode: 'append' })
  }

  // Keep the visible spot pinned when the user expands a "X unchanged lines"
  // collapsed region. Two gotchas:
  //   1. CodeMirror disables overflow-anchor on its scroller, so the browser
  //      won't auto-pin content when the doc grows above the viewport.
  //   2. In MergeView, each side's `.cm-scroller` has `overflow-y: visible`
  //      and the actual scrolling happens on the outer wrapper. So
  //      `view.scrollDOM` is not the right element to adjust — we have to
  //      walk up to the nearest real scroll container.
  const findScroller = (el: HTMLElement): HTMLElement | null => {
    let cur: HTMLElement | null = el
    while (cur) {
      const s = getComputedStyle(cur)
      if ((s.overflowY === 'auto' || s.overflowY === 'scroll') && cur.scrollHeight > cur.clientHeight) return cur
      cur = cur.parentElement
    }
    return null
  }

  const installScrollAnchor = (root: HTMLElement) => {
    const onMouseDown = (event: MouseEvent) => {
      const target = event.target as HTMLElement | null
      const pill = target?.closest('.cm-collapsedLines') as HTMLElement | null
      if (!pill) return
      const view = EditorView.findFromDOM(pill)
      if (!view) return
      const pos = view.posAtDOM(pill)
      const scroller = findScroller(pill)
      if (!scroller) return
      const oldTop = pill.getBoundingClientRect().top
      const oldScrollTop = scroller.scrollTop

      // The merge view dispatches the uncollapse on both sibling editors and
      // re-measures asynchronously. A single rAF can land before the layout
      // settles, so retry until coordsAtPos returns a stable answer (or we
      // give up after a few frames).
      let tries = 0
      const reanchor = () => {
        tries++
        const coords = view.coordsAtPos(pos)
        if (!coords) {
          if (tries < 6) requestAnimationFrame(reanchor)
          return
        }
        const newTop = coords.top
        const delta = newTop - oldTop
        if (Math.abs(delta) < 0.5) return
        scroller.scrollTop = oldScrollTop + delta
        if (tries < 4) requestAnimationFrame(reanchor)
      }
      requestAnimationFrame(reanchor)
    }
    root.addEventListener('mousedown', onMouseDown, true)
    return () => root.removeEventListener('mousedown', onMouseDown, true)
  }

  const sourceKey = () => {
    const s = props.source
    switch (s.type) {
      case 'commit':   return `c:${s.commitHash}`
      case 'staged':   return 'staged'
      case 'unstaged': return 'unstaged'
      default:         return 'w'
    }
  }

  const fetchContents = async () => {
    setLoading(true)
    setError(null)
    try {
      let c: DiffContents
      const s = props.source
      switch (s.type) {
        case 'working':  c = await ipc.getFileDiffContents(props.taskId, props.relativePath); break
        case 'staged':   c = await ipc.getStagedDiffContents(props.taskId, props.relativePath); break
        case 'unstaged': c = await ipc.getUnstagedDiffContents(props.taskId, props.relativePath); break
        case 'commit':   c = await ipc.getCommitFileContents(props.taskId, s.commitHash, props.relativePath); break
      }
      setContents(c)
    } catch (e) {
      setError(String(e))
    } finally {
      setLoading(false)
    }
  }

  const destroy = () => {
    if (detachAnchor) { detachAnchor(); detachAnchor = undefined }
    if (mergeView) { mergeView.destroy(); mergeView = undefined }
    if (unifiedView) { unifiedView.destroy(); unifiedView = undefined }
  }

  const mount = () => {
    destroy()
    const c = contents()
    if (!c || !containerEl || c.binary) return
    const orient = orientation()
    if (orient === 'inline') {
      unifiedView = new EditorView({
        state: EditorState.create({
          doc: c.newText,
          extensions: [
            ...buildSideExtensions(props.relativePath, true, 'new', reviewCallbacks),
            unifiedMergeView({
              original: c.oldText,
              highlightChanges: true,
              gutter: true,
              mergeControls: false,
              collapseUnchanged: { margin: 3, minSize: 4 },
            }),
          ],
        }),
        parent: containerEl,
      })
      detachAnchor = installScrollAnchor(containerEl)
      syncReviewViews()
      return
    }
    detachAnchor = installScrollAnchor(containerEl)
    mergeView = new MergeView({
      a: { doc: c.oldText, extensions: buildSideExtensions(props.relativePath, true, 'old', reviewCallbacks) },
      b: { doc: c.newText, extensions: buildSideExtensions(props.relativePath, true, 'new', reviewCallbacks) },
      parent: containerEl,
      orientation: 'a-b',
      highlightChanges: true,
      gutter: true,
      collapseUnchanged: { margin: 3, minSize: 4 },
    })
    syncReviewViews()
  }

  createEffect(on(() => [props.taskId, props.relativePath, sourceKey()], () => {
    setActiveDraft(null)
    void fetchContents()
  }))
  createEffect(on(contents, mount))
  createEffect(on(orientation, mount, { defer: true }))
  createEffect(() => {
    void fileComments()
    void activeDraft()
    syncReviewViews()
  })
  onCleanup(destroy)

  return (
    <div class="flex flex-col h-full">
      <div class="flex items-center gap-2 px-3 py-1.5 shrink-0">
        <BreadcrumbBar taskId={props.taskId} currentPath={props.relativePath} />
        <Show when={contents()}>
          <span class={`text-[11px] font-medium ${STATUS_COLORS[contents()!.status] || 'text-text-dim'}`}>
            {STATUS_LABELS[contents()!.status] || contents()!.status}
          </span>
        </Show>
        <Show when={props.source.type === 'commit'}>
          <span class="text-[11px] text-text-dim font-mono">
            @ {(props.source as { type: 'commit'; commitHash: string }).commitHash.slice(0, 7)}
          </span>
        </Show>
        <div class="flex-1" />
        <Show when={!loading() && !error() && !contents()?.binary}>
          <button
            class="flex items-center gap-1 px-2 py-0.5 rounded text-[11px] text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
            title="Add review comment on current line or selection"
            onClick={handleCommentSelection}
          >
            <MessageSquarePlus size={12} />
            Comment
          </button>
        </Show>
        <Show when={taskComments().length > 0}>
          <div class="flex items-center gap-1">
            <button
              class="flex items-center gap-1.5 px-2.5 py-0.5 rounded text-[11px] font-medium bg-accent text-surface-0 hover:opacity-90 transition-opacity"
              title="Send all pending review comments to the active chat composer"
              onClick={handleSendReviewToChat}
            >
              <Send size={11} />
              Send {taskComments().length} {taskComments().length === 1 ? 'comment' : 'comments'} to chat
            </button>
            <button
              class="p-1 rounded text-text-dim hover:text-status-error hover:bg-surface-2 transition-colors"
              title="Clear pending review comments"
              onClick={() => { clearReviewComments(props.taskId); setActiveDraft(null) }}
            >
              <Trash2 size={11} />
            </button>
          </div>
        </Show>
        <button
          class="flex items-center gap-1 px-2 py-0.5 rounded text-[11px] text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
          title="Open file"
          onClick={() => {
            const name = props.relativePath.split('/').pop() ?? props.relativePath
            openFilePinned(props.taskId, props.relativePath, name)
          }}
        >
          <FileText size={12} />
          Open file
        </button>
        <div class="flex items-center bg-surface-2 rounded-md p-0.5 gap-0.5">
          <button
            class={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] transition-colors ${
              orientation() !== 'inline' ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-muted'
            }`}
            onClick={() => setOrientation('a-b')}
            title="Side by side"
          >
            <Columns2 size={12} />
            Side by side
          </button>
          <button
            class={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] transition-colors ${
              orientation() === 'inline' ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-muted'
            }`}
            onClick={() => setOrientation('inline')}
            title="Inline"
          >
            <Rows2 size={12} />
            Inline
          </button>
        </div>
      </div>

      <Show when={loading()}>
        <div class="flex-1 flex items-center justify-center">
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </div>
      </Show>

      <Show when={error()}>
        <div class="flex-1 flex flex-col items-center justify-center gap-2 text-text-dim">
          <AlertCircle size={24} />
          <span class="text-xs">{error()}</span>
        </div>
      </Show>

      <Show when={!loading() && !error() && contents()?.binary}>
        <div class="flex-1 flex flex-col items-center justify-center gap-2 text-text-dim">
          <AlertCircle size={20} />
          <span class="text-xs">Binary file — no preview</span>
        </div>
      </Show>

      <div
        ref={containerEl}
        class="diff-editor-host flex-1 overflow-auto"
        style={{ display: !loading() && !error() && !contents()?.binary ? '' : 'none' }}
      />
    </div>
  )
}
