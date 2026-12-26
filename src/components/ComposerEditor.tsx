import { Component, createEffect, createSignal, on, onCleanup, onMount } from 'solid-js'
import { ContextMenu, type ContextMenuItem } from './ContextMenu'
import { Scissors, Copy, ClipboardPaste, CheckSquare } from 'lucide-solid'
import { isMac } from '../lib/platform'
import * as ipc from '../lib/ipc'
import { copyToClipboard } from '../lib/clipboard'
import {
  Decoration,
  EditorView,
  WidgetType,
  drawSelection,
  dropCursor,
  keymap,
  type Command as CmCommand,
  type DecorationSet,
} from '@codemirror/view'
import {
  Compartment,
  EditorState,
  Prec,
  RangeSetBuilder,
  StateEffect,
  StateField,
} from '@codemirror/state'
import {
  defaultKeymap,
  history,
  historyField,
  historyKeymap,
  insertNewline,
} from '@codemirror/commands'
import { modPressed } from '../lib/platform'
import { extractDroppedText } from '../lib/composerDrop'
import { findImageRefRanges } from '../lib/imageRefs'
import { getBlobObjectUrl, peekBlobObjectUrl } from '../lib/blobCache'
import type { AttachmentRef } from '../types'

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
  images?: AttachmentRef[]
  placeholder?: string
  editable?: boolean
  onChange: (value: string) => void
  onSelectionChange?: (pos: number) => void
  onKeyDown?: (e: KeyboardEvent) => void
  onPaste?: (e: ClipboardEvent) => void
  onDropFiles?: (files: FileList) => void
  onFocus?: () => void
  onBlur?: () => void
  onMentionClick?: (filePath: string) => void
  onImageClick?: (index: number, att: AttachmentRef) => void
  onRemoveImage?: (index: number) => void
  onImageHover?: (att: AttachmentRef, index: number, rect: DOMRect) => void
  onImageHoverEnd?: () => void
  ref?: (handle: ComposerEditorHandle) => void
}

const MAX_CACHED_STATES = 30
// Cache serializable JSON (doc + undo/redo history + selection) rather than raw
// EditorState instances, so remounting ComposerEditor always binds fresh
// extensions/listeners to the live component instance.
interface CachedComposerState {
  doc: string
  stateJson: unknown
  scrollTop: number
}
const sessionStateCache = new Map<string, CachedComposerState>()

export function clearComposerState(sessionId: string) {
  sessionStateCache.delete(sessionId)
}

function normalizeNewlines(text: string): string {
  return text.replace(/\r\n?/g, '\n')
}

const setImagesEffect = StateEffect.define<AttachmentRef[]>()

const FILE_ICON_SVG =
  '<svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/></svg>'

const CLOSE_ICON_SVG =
  '<svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'

const IMAGE_PLACEHOLDER_SVG =
  '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/></svg>'

interface ChipCallbacks {
  onOpenMention: (path: string) => void
  onRemoveRange: (from: number, to: number) => void
  onImageClick: (index: number, att: AttachmentRef) => void
  onRemoveImage: (index: number) => void
  onImageHover: (att: AttachmentRef, index: number, rect: DOMRect) => void
  onImageHoverEnd: () => void
}

class MentionBadgeWidget extends WidgetType {
  constructor(
    readonly path: string,
    readonly from: number,
    readonly to: number,
    readonly callbacks: ChipCallbacks,
  ) {
    super()
  }

  eq(other: MentionBadgeWidget): boolean {
    return other.path === this.path && other.from === this.from && other.to === this.to
  }

  toDOM(): HTMLElement {
    const span = document.createElement('span')
    span.dataset.mention = this.path
    span.className = 'cm-verun-chip cm-verun-file-chip'
    const mod = typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform) ? '⌘' : 'Ctrl'
    span.title = `${this.path} (${mod}-click to open)`

    const icon = document.createElement('span')
    icon.className = 'cm-verun-chip-icon'
    icon.innerHTML = FILE_ICON_SVG
    span.appendChild(icon)

    const parts = this.path.split('/')
    const basename = parts.pop() ?? this.path
    const dir = parts.length > 0 ? `${parts[parts.length - 1]}/` : ''

    const nameEl = document.createElement('span')
    nameEl.className = 'cm-verun-chip-name'
    nameEl.textContent = basename
    span.appendChild(nameEl)

    if (dir) {
      const dirEl = document.createElement('span')
      dirEl.className = 'cm-verun-chip-dir'
      dirEl.textContent = dir
      span.appendChild(dirEl)
    }

    const removeBtn = document.createElement('button')
    removeBtn.type = 'button'
    removeBtn.className = 'cm-verun-chip-remove'
    removeBtn.title = 'Remove file mention'
    removeBtn.setAttribute('aria-label', `Remove ${basename}`)
    removeBtn.innerHTML = CLOSE_ICON_SVG
    removeBtn.addEventListener('mousedown', (e) => {
      e.preventDefault()
      e.stopPropagation()
    })
    removeBtn.addEventListener('click', (e) => {
      e.preventDefault()
      e.stopPropagation()
      this.callbacks.onRemoveRange(this.from, this.to)
    })
    span.appendChild(removeBtn)

    span.addEventListener('mousedown', (e) => {
      if ((e.target as HTMLElement | null)?.closest('.cm-verun-chip-remove')) return
      if (modPressed(e)) {
        e.preventDefault()
        e.stopPropagation()
        this.callbacks.onOpenMention(this.path)
      }
    })
    return span
  }

  ignoreEvent(event: Event): boolean {
    if (event.type !== 'mousedown' && event.type !== 'click') return false
    const target = event.target as HTMLElement | null
    if (target?.closest('.cm-verun-chip-remove')) return true
    return event.type === 'mousedown' && modPressed(event as MouseEvent)
  }
}

class ImageBadgeWidget extends WidgetType {
  constructor(
    readonly index: number,
    readonly attachment: AttachmentRef,
    readonly callbacks: ChipCallbacks,
  ) {
    super()
  }

  eq(other: ImageBadgeWidget): boolean {
    return (
      other.index === this.index
      && other.attachment.hash === this.attachment.hash
      && other.attachment.name === this.attachment.name
    )
  }

  toDOM(): HTMLElement {
    const span = document.createElement('span')
    span.dataset.imageRef = String(this.index)
    span.dataset.imageHash = this.attachment.hash
    span.className = 'cm-verun-chip cm-verun-image-chip'
    span.title = `${this.attachment.name} — click to inspect`

    const thumbWrap = document.createElement('span')
    thumbWrap.className = 'cm-verun-image-thumb'
    const cachedUrl = peekBlobObjectUrl(this.attachment.hash)
    if (cachedUrl) {
      const img = document.createElement('img')
      img.src = cachedUrl
      img.alt = this.attachment.name
      thumbWrap.appendChild(img)
    } else {
      thumbWrap.innerHTML = IMAGE_PLACEHOLDER_SVG
      const hash = this.attachment.hash
      const mime = this.attachment.mimeType
      const alt = this.attachment.name
      void getBlobObjectUrl(hash, mime).then((url) => {
        if (!span.isConnected) return
        const img = document.createElement('img')
        img.src = url
        img.alt = alt
        thumbWrap.replaceChildren(img)
      }).catch(() => {})
    }
    span.appendChild(thumbWrap)

    const label = document.createElement('span')
    label.className = 'cm-verun-chip-name'
    label.textContent = `Image #${this.index}`
    span.appendChild(label)

    const removeBtn = document.createElement('button')
    removeBtn.type = 'button'
    removeBtn.className = 'cm-verun-chip-remove'
    removeBtn.title = `Remove Image #${this.index}`
    removeBtn.setAttribute('aria-label', `Remove Image #${this.index}`)
    removeBtn.innerHTML = CLOSE_ICON_SVG
    removeBtn.addEventListener('mousedown', (e) => {
      e.preventDefault()
      e.stopPropagation()
    })
    removeBtn.addEventListener('click', (e) => {
      e.preventDefault()
      e.stopPropagation()
      this.callbacks.onImageHoverEnd()
      this.callbacks.onRemoveImage(this.index)
    })
    span.appendChild(removeBtn)

    span.addEventListener('mouseenter', () => {
      this.callbacks.onImageHover(this.attachment, this.index, span.getBoundingClientRect())
    })
    span.addEventListener('mouseleave', () => {
      this.callbacks.onImageHoverEnd()
    })
    span.addEventListener('mousedown', (e) => {
      if ((e.target as HTMLElement | null)?.closest('.cm-verun-chip-remove')) return
      e.preventDefault()
      e.stopPropagation()
    })
    span.addEventListener('click', (e) => {
      if ((e.target as HTMLElement | null)?.closest('.cm-verun-chip-remove')) return
      e.preventDefault()
      e.stopPropagation()
      this.callbacks.onImageHoverEnd()
      this.callbacks.onImageClick(this.index, this.attachment)
    })

    return span
  }

  ignoreEvent(event: Event): boolean {
    return (
      event.type === 'mousedown'
      || event.type === 'click'
      || event.type === 'mouseenter'
      || event.type === 'mouseleave'
    )
  }
}

function buildChipDecorations(
  state: EditorState,
  images: AttachmentRef[],
  callbacks: ChipCallbacks,
): DecorationSet {
  const doc = state.doc.toString()
  const sel = state.selection.main
  const editingCursor = sel.empty ? sel.head : undefined

  type DecoEntry = { from: number; to: number; deco: Decoration }
  const entries: DecoEntry[] = []

  for (const r of findMentionRanges(doc, editingCursor)) {
    entries.push({
      from: r.from,
      to: r.to,
      deco: Decoration.replace({
        widget: new MentionBadgeWidget(r.path, r.from, r.to, callbacks),
      }),
    })
  }

  if (images.length > 0) {
    for (const r of findImageRefRanges(doc)) {
      const att = images[r.index - 1]
      if (!att) continue
      entries.push({
        from: r.from,
        to: r.to,
        deco: Decoration.replace({
          widget: new ImageBadgeWidget(r.index, att, callbacks),
        }),
      })
    }
  }

  entries.sort((a, b) => a.from - b.from || a.to - b.to)
  const builder = new RangeSetBuilder<Decoration>()
  let lastTo = -1
  for (const e of entries) {
    if (e.from < lastTo) continue
    builder.add(e.from, e.to, e.deco)
    lastTo = e.to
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
    lineHeight: '1.55',
    fontFamily: 'inherit',
  },
  '.cm-content': {
    padding: '12px 14px 8px 14px',
    minHeight: '4.5em',
  },
  '.cm-cursor, .cm-dropCursor': {
    borderLeftColor: 'var(--text-primary)',
    borderLeftWidth: '1.5px',
  },
  '&.cm-focused .cm-selectionBackground, .cm-selectionBackground': {
    backgroundColor: 'color-mix(in srgb, var(--accent) 24%, transparent)',
  },
  '.cm-line': { padding: '0' },
  '.cm-placeholder': { color: 'var(--text-dim)' },
  // Inline file & image badges
  '.cm-verun-chip': {
    display: 'inline-flex',
    alignItems: 'center',
    gap: '4px',
    height: '22px',
    padding: '0 6px',
    margin: '0 2px',
    borderRadius: '6px',
    fontSize: '12px',
    lineHeight: '1',
    verticalAlign: '-4px',
    cursor: 'pointer',
    userSelect: 'none',
    maxWidth: '240px',
    transition: 'background-color 120ms ease, border-color 120ms ease',
  },
  '.cm-verun-file-chip': {
    backgroundColor: 'color-mix(in srgb, var(--accent) 10%, var(--surface-1))',
    border: '1px solid color-mix(in srgb, var(--accent) 24%, transparent)',
    color: 'var(--accent)',
    fontFamily: 'var(--font-mono, ui-monospace, monospace)',
  },
  '.cm-verun-file-chip:hover': {
    backgroundColor: 'color-mix(in srgb, var(--accent) 16%, var(--surface-1))',
    borderColor: 'color-mix(in srgb, var(--accent) 38%, transparent)',
  },
  '.cm-verun-image-chip': {
    backgroundColor: 'var(--surface-2)',
    border: '1px solid var(--border-subtle)',
    color: 'var(--text-primary)',
    paddingLeft: '3px',
    gap: '5px',
  },
  '.cm-verun-image-chip:hover': {
    backgroundColor: 'var(--surface-3)',
    borderColor: 'var(--border-active)',
  },
  '.cm-verun-image-thumb': {
    width: '16px',
    height: '16px',
    borderRadius: '4px',
    overflow: 'hidden',
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    flexShrink: '0',
    backgroundColor: 'var(--surface-0)',
    color: 'var(--text-dim)',
  },
  '.cm-verun-image-thumb img': {
    width: '100%',
    height: '100%',
    objectFit: 'cover',
    display: 'block',
  },
  '.cm-verun-chip-icon': {
    display: 'inline-flex',
    alignItems: 'center',
    flexShrink: '0',
    opacity: '0.8',
  },
  '.cm-verun-chip-name': {
    fontWeight: '500',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    whiteSpace: 'nowrap',
  },
  '.cm-verun-chip-dir': {
    fontSize: '11px',
    color: 'var(--text-dim)',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    whiteSpace: 'nowrap',
    maxWidth: '90px',
  },
  '.cm-verun-chip-remove': {
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    width: '14px',
    height: '14px',
    padding: '0',
    marginLeft: '1px',
    border: 'none',
    borderRadius: '4px',
    background: 'transparent',
    color: 'var(--text-dim)',
    cursor: 'pointer',
    flexShrink: '0',
    opacity: '0.6',
    transition: 'opacity 100ms ease, background-color 100ms ease, color 100ms ease',
  },
  '.cm-verun-chip:hover .cm-verun-chip-remove': {
    opacity: '1',
  },
  '.cm-verun-chip-remove:hover': {
    backgroundColor: 'color-mix(in srgb, var(--text-primary) 12%, transparent)',
    color: 'var(--text-primary)',
  },
})

export const ComposerEditor: Component<Props> = (props) => {
  let hostEl!: HTMLDivElement
  let view: EditorView | undefined
  let activeSessionId: string | null = props.sessionId
  let suppressChange = false

  const editableComp = new Compartment()

  const callbacks: ChipCallbacks = {
    onOpenMention: (path) => props.onMentionClick?.(path),
    onRemoveRange: (from, to) => {
      if (!view) return
      const doc = view.state.doc.toString()
      const delTo = doc[to] === ' ' ? to + 1 : to
      view.dispatch({
        changes: { from, to: delTo, insert: '' },
        selection: { anchor: from },
        userEvent: 'delete',
      })
      view.focus()
    },
    onImageClick: (index, att) => props.onImageClick?.(index, att),
    onRemoveImage: (index) => props.onRemoveImage?.(index),
    onImageHover: (att, index, rect) => props.onImageHover?.(att, index, rect),
    onImageHoverEnd: () => props.onImageHoverEnd?.(),
  }

  const imagesField = StateField.define<AttachmentRef[]>({
    create: () => props.images ?? [],
    update(val, tr) {
      for (const eff of tr.effects) {
        if (eff.is(setImagesEffect)) return eff.value
      }
      return val
    },
  })

  const chipField = StateField.define<DecorationSet>({
    create(state) {
      return buildChipDecorations(state, state.field(imagesField), callbacks)
    },
    update(decos, tr) {
      const imagesChanged = tr.effects.some(e => e.is(setImagesEffect))
      if (tr.docChanged || tr.selection || imagesChanged) {
        return buildChipDecorations(tr.state, tr.state.field(imagesField), callbacks)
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
    drawSelection(),
    dropCursor(),
    EditorView.lineWrapping,
    EditorView.contentAttributes.of({
      spellcheck: 'true',
      autocorrect: 'on',
      autocapitalize: 'sentences',
    }),
    editableComp.of(EditorView.editable.of(props.editable !== false)),
    history(),
    imagesField,
    chipField,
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
        drop(e, v) {
          if (props.editable === false) return false
          const dt = e.dataTransfer
          if (!dt) return false
          if (dt.files && dt.files.length > 0) {
            e.preventDefault()
            props.onDropFiles?.(dt.files)
            return true
          }
          // Let CodeMirror's built-in drop handler process standard "Text" drops
          // (preserves drag-moving selected text inside the editor).
          if (dt.getData('Text')) return false
          const raw = extractDroppedText(dt)
          if (!raw) return false
          e.preventDefault()
          const text = normalizeNewlines(raw)
          const pos = v.posAtCoords({ x: e.clientX, y: e.clientY }, false)
          const sel = v.state.selection.main
          const from = pos ?? sel.from
          const to = pos ?? sel.to
          v.focus()
          v.dispatch({
            changes: { from, to, insert: text },
            selection: { anchor: from + text.length },
            scrollIntoView: true,
            userEvent: 'input.drop',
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

  const restoreOrCreateState = (sid: string | null, normalized: string): { state: EditorState; scrollTop: number } => {
    const cached = sid ? sessionStateCache.get(sid) : undefined
    if (cached && cached.doc === normalized) {
      try {
        const state = EditorState.fromJSON(
          cached.stateJson,
          { doc: normalized, extensions: createExtensions() },
          { history: historyField },
        )
        return { state, scrollTop: cached.scrollTop }
      } catch {
        // Fall through to fresh state if snapshot format changed
      }
    }
    return { state: createFreshState(normalized), scrollTop: 0 }
  }

  const saveCurrentSession = () => {
    if (!view || !activeSessionId) return
    sessionStateCache.delete(activeSessionId)
    try {
      sessionStateCache.set(activeSessionId, {
        doc: view.state.doc.toString(),
        stateJson: view.state.toJSON({ history: historyField }),
        scrollTop: view.scrollDOM.scrollTop,
      })
    } catch {
      return
    }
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
          selection: opts?.moveCursorToEnd
            ? { anchor: normalized.length }
            : normalized.length === 0
              ? { anchor: 0 }
              : undefined,
        })
        if (normalized.length === 0) {
          view.scrollDOM.scrollTop = 0
        }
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
      suppressChange = true
      try {
        const { state, scrollTop } = restoreOrCreateState(nextSid, normalized)
        view.setState(state)
        if (scrollTop > 0) {
          view.scrollDOM.scrollTop = scrollTop
        } else if (normalized.length > 0 && view.state.selection.main.head === 0) {
          view.dispatch({ selection: { anchor: normalized.length } })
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
    const normalized = normalizeNewlines(props.value)
    const { state, scrollTop } = restoreOrCreateState(props.sessionId, normalized)
    view = new EditorView({
      state,
      parent: hostEl,
    })
    if (scrollTop > 0) view.scrollDOM.scrollTop = scrollTop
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

  createEffect(
    on(
      () => props.images ?? [],
      (imgs) => {
        view?.dispatch({
          effects: setImagesEffect.of(imgs),
        })
      },
      { defer: true },
    ),
  )

  onCleanup(() => {
    props.onImageHoverEnd?.()
    saveCurrentSession()
    view?.destroy()
    view = undefined
  })

  const [contextMenu, setContextMenu] = createSignal<{ x: number; y: number } | null>(null)
  const mod = isMac ? '⌘' : 'Ctrl+'

  const composerMenuItems = (): ContextMenuItem[] => {
    const sel = view?.state.selection.main
    const hasSelection = !!sel && !sel.empty
    const editable = props.editable !== false
    return [
      {
        label: 'Cut',
        icon: Scissors,
        shortcut: `${mod}X`,
        disabled: !hasSelection || !editable,
        action: () => {
          if (!view || !sel || sel.empty) return
          const text = view.state.sliceDoc(sel.from, sel.to)
          void copyToClipboard(text).catch(() => {})
          view.dispatch({ changes: { from: sel.from, to: sel.to, insert: '' }, userEvent: 'delete.cut' })
          view.focus()
        },
      },
      {
        label: 'Copy',
        icon: Copy,
        shortcut: `${mod}C`,
        disabled: !hasSelection,
        action: () => {
          if (!view || !sel || sel.empty) return
          const text = view.state.sliceDoc(sel.from, sel.to)
          void copyToClipboard(text).catch(() => {})
          view.focus()
        },
      },
      {
        label: 'Paste',
        icon: ClipboardPaste,
        shortcut: `${mod}V`,
        disabled: !editable,
        action: () => {
          if (!view || !editable) return
          const targetView = view
          void navigator.clipboard.readText()
            .catch(() => ipc.readClipboard())
            .then((raw) => {
              if (!raw) return
              const insert = normalizeNewlines(raw)
              const cur = targetView.state.selection.main
              targetView.dispatch({
                changes: { from: cur.from, to: cur.to, insert },
                selection: { anchor: cur.from + insert.length },
                scrollIntoView: true,
                userEvent: 'input.paste',
              })
              targetView.focus()
            })
            .catch(() => {})
        },
      },
      { separator: true },
      {
        label: 'Select All',
        icon: CheckSquare,
        shortcut: `${mod}A`,
        disabled: !view || view.state.doc.length === 0,
        action: () => {
          if (!view) return
          view.dispatch({ selection: { anchor: 0, head: view.state.doc.length } })
          view.focus()
        },
      },
    ]
  }

  return (
    <>
      <div
        ref={hostEl}
        class="w-full min-w-0 composer-editor"
        onContextMenu={(e) => {
          e.preventDefault()
          setContextMenu({ x: e.clientX, y: e.clientY })
        }}
      />
      <ContextMenu
        open={!!contextMenu()}
        pos={contextMenu() ?? undefined}
        items={composerMenuItems()}
        onClose={() => setContextMenu(null)}
        minWidth="min-w-40"
      />
    </>
  )
}
