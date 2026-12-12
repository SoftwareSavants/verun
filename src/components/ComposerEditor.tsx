import { Component, createEffect, on, onCleanup, onMount } from 'solid-js'
import {
  Decoration,
  EditorView,
  WidgetType,
  keymap,
  type Command as CmCommand,
  type DecorationSet,
} from '@codemirror/view'
import { Compartment, EditorState, Prec, RangeSetBuilder, StateField } from '@codemirror/state'
import { defaultKeymap, history, historyKeymap, insertNewline } from '@codemirror/commands'
import { modPressed } from '../lib/platform'

// jsdom omits Range.prototype.getClientRects/getBoundingClientRect, which
// CodeMirror's rAF measurement pass calls. Polyfill only when missing.
if (typeof Range !== 'undefined') {
  if (!Range.prototype.getClientRects) {
    Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} } as unknown as DOMRectList)
  }
  if (!Range.prototype.getBoundingClientRect) {
    Range.prototype.getBoundingClientRect = () => ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0, toJSON: () => ({}) } as DOMRect)
  }
}

export interface MentionRange {
  from: number
  to: number
  path: string
}

// Match `@"path with spaces"` or `@path/file.ext` only at start-of-text or after whitespace.
// Never matches mid-word `@` such as email addresses (`me@x.com`).
const MENTION_SCAN_RE = /(?:^|(?<=\s))(@(?:"([^"]+)"|([^\s]+)))/g

function looksLikePathToken(token: string): boolean {
  if (token === '.' || token === '..') return false
  return token.includes('/') || token.includes('.')
}

/**
 * Find `@mention` spans in `text` that should render as inline atomic chips.
 * When `editingCursor` is supplied, any unquoted token currently containing or
 * touching the cursor is left as editable plain text so `@file` autocomplete
 * stays live while typing.
 */
export function findMentionRanges(text: string, editingCursor?: number): MentionRange[] {
  const ranges: MentionRange[] = []
  for (const m of text.matchAll(MENTION_SCAN_RE)) {
    const token = m[1]
    const quoted = m[2]
    const bare = m[3]
    const from = m.index!
    const to = from + token.length
    if (quoted !== undefined) {
      ranges.push({ from, to, path: quoted })
    } else if (bare !== undefined && looksLikePathToken(bare)) {
      if (editingCursor !== undefined && editingCursor >= from && editingCursor <= to) {
        continue
      }
      ranges.push({ from, to, path: bare })
    }
  }
  return ranges
}

export interface ComposerEditorHandle {
  getValue: () => string
  setValue: (text: string, opts?: { moveCursorToEnd?: boolean; resetHistory?: boolean }) => void
  switchSession: (sessionId: string | null, initialText: string) => void
  getSelection: () => { from: number; to: number }
  setSelection: (from: number, to?: number) => void
  insertText: (text: string, range?: { from: number; to: number }) => void
  replaceRange: (from: number, to: number, insert: string, cursorPos?: number) => void
  runCommand: (cmd: CmCommand) => boolean
  focus: () => void
  hasFocus: () => boolean
  isAtStart: () => boolean
  dom: () => HTMLElement | undefined
}

interface Props {
  sessionId: string | null
  value: string
  placeholder?: string
  editable?: boolean
  onChange: (value: string) => void
  onSelectionChange?: (pos: number) => void
  onKeyDown?: (e: KeyboardEvent) => void
  onPaste?: (e: ClipboardEvent) => void
  onFocus?: () => void
  onBlur?: () => void
  onMentionClick?: (filePath: string) => void
  ref?: (handle: ComposerEditorHandle) => void
}

const MAX_CACHED_STATES = 30
const sessionStateCache = new Map<string, { state: EditorState; scrollTop: number }>()

export function clearComposerState(sessionId: string) {
  sessionStateCache.delete(sessionId)
}

function normalizeNewlines(text: string): string {
  return text.replace(/\r\n?/g, '\n')
}

class MentionBadgeWidget extends WidgetType {
  constructor(
    readonly path: string,
    readonly onOpen?: (path: string) => void,
  ) {
    super()
  }

  eq(other: MentionBadgeWidget): boolean {
    return other.path === this.path
  }

  toDOM(): HTMLElement {
    const span = document.createElement('span')
    span.dataset.mention = this.path
    span.className =
      'inline-flex items-center gap-1 rounded-md font-mono ring-1 px-1.5 py-0.5 text-xs bg-accent/10 ring-accent/15 hover:bg-accent/20 transition-colors cursor-pointer align-baseline mx-0.5 select-none'
    const mod = typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform) ? '⌘' : 'Ctrl'
    span.title = `${this.path} (${mod}-click to open)`
    span.textContent = this.path.split('/').pop() ?? this.path
    span.addEventListener('mousedown', (e) => {
      if (modPressed(e)) {
        e.preventDefault()
        e.stopPropagation()
        this.onOpen?.(this.path)
      }
    })
    return span
  }

  ignoreEvent(event: Event): boolean {
    return event.type === 'mousedown' && modPressed(event as MouseEvent)
  }
}

function buildMentionDecorations(state: EditorState, onOpen?: (path: string) => void): DecorationSet {
  const doc = state.doc.toString()
  const sel = state.selection.main
  const editingCursor = sel.empty ? sel.head : undefined
  const ranges = findMentionRanges(doc, editingCursor)
  const builder = new RangeSetBuilder<Decoration>()
  for (const r of ranges) {
    builder.add(
      r.from,
      r.to,
      Decoration.replace({
        widget: new MentionBadgeWidget(r.path, onOpen),
      }),
    )
  }
  return builder.finish()
}

const composerTheme = EditorView.theme({
  '&': {
    fontSize: '0.875rem',
    fontFamily: 'var(--font-ui, inherit)',
    color: 'var(--text-primary)',
    backgroundColor: 'transparent',
    userSelect: 'text',
    cursor: 'text',
  },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': {
    minHeight: '4.5em',
    maxHeight: '200px',
    overflowY: 'auto',
    overflowX: 'hidden',
    lineHeight: '1.5',
    fontFamily: 'inherit',
  },
  '.cm-content': {
    padding: '12px 14px 8px 14px',
    caretColor: 'var(--text-primary)',
    minHeight: '4.5em',
  },
  '.cm-line': { padding: '0' },
  '.cm-placeholder': { color: 'var(--text-dim)' },
})

export const ComposerEditor: Component<Props> = (props) => {
  let hostEl!: HTMLDivElement
  let view: EditorView | undefined
  let activeSessionId: string | null = props.sessionId
  let suppressChange = false

  const editableComp = new Compartment()

  const onOpenMention = (path: string) => props.onMentionClick?.(path)

  const mentionField = StateField.define<DecorationSet>({
    create(state) {
      return buildMentionDecorations(state, onOpenMention)
    },
    update(decos, tr) {
      if (tr.docChanged || tr.selection) {
        return buildMentionDecorations(tr.state, onOpenMention)
      }
      return decos
    },
    provide: (field) => [
      EditorView.decorations.from(field),
      EditorView.atomicRanges.of((v) => v.state.field(field)),
    ],
  })

  const createExtensions = () => [
    composerTheme,
    EditorView.lineWrapping,
    EditorView.contentAttributes.of({
      spellcheck: 'true',
      autocorrect: 'on',
      autocapitalize: 'sentences',
    }),
    editableComp.of(EditorView.editable.of(props.editable !== false)),
    history(),
    mentionField,
    Prec.high(
      keymap.of([
        {
          key: 'Shift-Enter',
          run: insertNewline,
        },
      ]),
    ),
    keymap.of([...historyKeymap, ...defaultKeymap]),
    Prec.high(
      EditorView.domEventHandlers({
        keydown(e) {
          if (e.isComposing || e.keyCode === 229) return false
          props.onKeyDown?.(e)
          if (e.defaultPrevented) return true
          return false
        },
        paste(e, v) {
          props.onPaste?.(e)
          if (e.defaultPrevented) return true
          const dt = e.clipboardData
          if (!dt) return false
          e.preventDefault()
          const raw = dt.getData('text/plain')
          if (!raw) return true
          const text = normalizeNewlines(raw)
          const sel = v.state.selection.main
          const nextPos = sel.from + text.length
          v.dispatch({
            changes: { from: sel.from, to: sel.to, insert: text },
            selection: { anchor: nextPos },
            scrollIntoView: true,
            userEvent: 'input.paste',
          })
          return true
        },
        input(e, v) {
          // Support synthetic jsdom input events (`el.textContent = ...; fireEvent.input(el)`)
          // without interfering with native browser editing.
          if (e.isTrusted) return false
          const domText = v.contentDOM.textContent ?? ''
          const docText = v.state.doc.toString()
          if (domText !== docText) {
            v.dispatch({
              changes: { from: 0, to: docText.length, insert: domText },
              selection: { anchor: domText.length },
            })
          }
          return false
        },
        focus() {
          props.onFocus?.()
          return false
        },
        blur() {
          props.onBlur?.()
          return false
        },
      }),
    ),
    EditorView.updateListener.of((update) => {
      if (suppressChange) return
      if (update.docChanged) {
        props.onChange(update.state.doc.toString())
      }
      if (update.selectionSet || update.docChanged) {
        props.onSelectionChange?.(update.state.selection.main.head)
      }
    }),
  ]

  const createFreshState = (doc: string) =>
    EditorState.create({
      doc: normalizeNewlines(doc),
      extensions: createExtensions(),
    })

  const saveCurrentSession = () => {
    if (!view || !activeSessionId) return
    sessionStateCache.delete(activeSessionId)
    sessionStateCache.set(activeSessionId, {
      state: view.state,
      scrollTop: view.scrollDOM.scrollTop,
    })
    if (sessionStateCache.size > MAX_CACHED_STATES) {
      const oldest = sessionStateCache.keys().next().value
      if (oldest !== undefined) sessionStateCache.delete(oldest)
    }
  }

  const handle: ComposerEditorHandle = {
    getValue: () => view?.state.doc.toString() ?? '',
    setValue: (text, opts) => {
      if (!view) return
      const normalized = normalizeNewlines(text)
      const current = view.state.doc.toString()
      if (opts?.resetHistory) {
        suppressChange = true
        try {
          view.setState(createFreshState(normalized))
          if (opts.moveCursorToEnd) {
            view.dispatch({ selection: { anchor: normalized.length } })
          }
        } finally {
          suppressChange = false
        }
        return
      }
      if (current === normalized) {
        if (opts?.moveCursorToEnd) {
          view.dispatch({ selection: { anchor: normalized.length } })
        }
        return
      }
      suppressChange = true
      try {
        view.dispatch({
          changes: { from: 0, to: current.length, insert: normalized },
          selection: opts?.moveCursorToEnd ? { anchor: normalized.length } : undefined,
        })
      } finally {
        suppressChange = false
      }
    },
    switchSession: (nextSid, initialText) => {
      if (!view) {
        activeSessionId = nextSid
        return
      }
      saveCurrentSession()
      activeSessionId = nextSid
      const normalized = normalizeNewlines(initialText)
      const cached = nextSid ? sessionStateCache.get(nextSid) : undefined
      suppressChange = true
      try {
        if (cached && cached.state.doc.toString() === normalized) {
          view.setState(cached.state)
          // Re-sync reactive compartments after restoring cached state
          view.dispatch({
            effects: [
              editableComp.reconfigure(EditorView.editable.of(props.editable !== false)),
            ],
          })
          view.scrollDOM.scrollTop = cached.scrollTop
        } else {
          view.setState(createFreshState(normalized))
          if (normalized.length > 0) {
            view.dispatch({ selection: { anchor: normalized.length } })
          }
        }
      } finally {
        suppressChange = false
      }
    },
    getSelection: () => {
      if (!view) return { from: 0, to: 0 }
      const sel = view.state.selection.main
      return { from: sel.from, to: sel.to }
    },
    setSelection: (from, to) => {
      if (!view) return
      const len = view.state.doc.length
      const a = Math.max(0, Math.min(len, from))
      const b = to === undefined ? a : Math.max(0, Math.min(len, to))
      view.dispatch({ selection: { anchor: a, head: b } })
    },
    insertText: (raw, range) => {
      if (!view) return
      const text = normalizeNewlines(raw)
      const sel = view.state.selection.main
      const from = range ? Math.max(0, Math.min(view.state.doc.length, range.from)) : sel.from
      const to = range ? Math.max(from, Math.min(view.state.doc.length, range.to)) : sel.to
      const nextPos = from + text.length
      view.dispatch({
        changes: { from, to, insert: text },
        selection: { anchor: nextPos },
        scrollIntoView: true,
        userEvent: 'input',
      })
    },
    replaceRange: (from, to, raw, cursorPos) => {
      if (!view) return
      const insert = normalizeNewlines(raw)
      const len = view.state.doc.length
      const safeFrom = Math.max(0, Math.min(len, from))
      const safeTo = Math.max(safeFrom, Math.min(len, to))
      const nextPos = cursorPos ?? safeFrom + insert.length
      view.dispatch({
        changes: { from: safeFrom, to: safeTo, insert },
        selection: { anchor: nextPos },
        scrollIntoView: true,
        userEvent: 'input.complete',
      })
    },
    runCommand: (cmd) => (view ? cmd(view) : false),
    focus: () => view?.focus(),
    hasFocus: () => !!view && (view.hasFocus || document.activeElement === view.contentDOM || view.dom.contains(document.activeElement)),
    isAtStart: () => (view ? view.state.selection.main.head === 0 && view.state.selection.main.empty : true),
    dom: () => view?.contentDOM,
  }

  onMount(() => {
    view = new EditorView({
      state: createFreshState(props.value),
      parent: hostEl,
    })
    props.ref?.(handle)
  })

  createEffect(
    on(
      () => props.editable,
      (ed) => {
        view?.dispatch({
          effects: editableComp.reconfigure(EditorView.editable.of(ed !== false)),
        })
      },
      { defer: true },
    ),
  )

  onCleanup(() => {
    saveCurrentSession()
    view?.destroy()
    view = undefined
  })

  return <div ref={hostEl} class="w-full min-w-0 composer-editor" />
}
