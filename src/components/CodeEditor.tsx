import { editorFilePath, isExternalFile } from '../lib/editorFilePath'
import { Component, createEffect, on, createSignal, Show, onCleanup, onMount } from 'solid-js'
import { EditorView, keymap, lineNumbers, ViewPlugin, GutterMarker, gutterLineClass, drawSelection, dropCursor, rectangularSelection, crosshairCursor, highlightSpecialChars, showTooltip, hoverTooltip, tooltips, Decoration, type DecorationSet, type Tooltip } from '@codemirror/view'
import { linter, forEachDiagnostic, type Diagnostic } from '@codemirror/lint'
import { EditorState, StateField, StateEffect, RangeSet, Facet, Text, Transaction, Compartment, type Extension } from '@codemirror/state'
import { setChatPrefillRequest } from '../store/ui'
import { mainView, setMainView } from '../store/editorView'
import { ContextMenu } from './ContextMenu'
import { copyToClipboard } from '../lib/clipboard'
import { defaultKeymap, history, historyField, historyKeymap, indentWithTab } from '@codemirror/commands'
import { syntaxHighlighting, indentOnInput, bracketMatching, foldGutter, foldKeymap, indentUnit } from '@codemirror/language'
import { verunHighlightStyle } from './verunHighlightStyle'
import { search, searchKeymap, highlightSelectionMatches, openSearchPanel } from '@codemirror/search'
import { closeBrackets, closeBracketsKeymap, autocompletion, completionKeymap } from '@codemirror/autocomplete'
import { jumpToDefinition, jumpToDefinitionKeymap, formatKeymap, LSPPlugin } from '@codemirror/lsp-client'
import { createSearchPanel, searchPanelTheme } from './SearchPanel'
import { javascript } from '@codemirror/lang-javascript'
import { python } from '@codemirror/lang-python'
import { rust } from '@codemirror/lang-rust'
import { json } from '@codemirror/lang-json'
import { html } from '@codemirror/lang-html'
import { css } from '@codemirror/lang-css'
import { markdown } from '@codemirror/lang-markdown'
import { java } from '@codemirror/lang-java'
import { cpp } from '@codemirror/lang-cpp'
import { go } from '@codemirror/lang-go'
import { php } from '@codemirror/lang-php'
import { sql } from '@codemirror/lang-sql'
import { xml } from '@codemirror/lang-xml'
import { yaml } from '@codemirror/lang-yaml'
import { sass } from '@codemirror/lang-sass'
import * as ipc from '../lib/ipc'
import { getCachedContent, setCachedContent, getCachedOriginal, setCachedOriginal } from '../store/files'
import { setTabDirty, pendingGoToLine, consumeGoToLine, setPendingGoToLine, openFilePinned, onBeforeActiveEditorChange, onTabClose, onTaskCleanup } from '../store/editorView'
import { reloadNonce, checkBeforeSave } from '../store/fileSync'
import { minimalChange } from '../lib/minimalChange'
import { getLspClient, isLspSupported, onLspClientReady, registerEditorView, unregisterEditorView } from '../lib/lsp'

// Selection-aware active line: suppresses highlight when text is selected
// so single-line selections remain visible through drawSelection()'s z-index layer.
const activeLineDeco = Decoration.line({ class: 'cm-activeLine' })

export function selectionAwareActiveLine() {
  return ViewPlugin.fromClass(class {
    decorations: DecorationSet
    constructor(view: EditorView) {
      this.decorations = this.getDeco(view)
    }
    update(update: { docChanged: boolean, selectionSet: boolean, view: EditorView }) {
      if (update.docChanged || update.selectionSet)
        this.decorations = this.getDeco(update.view)
    }
    getDeco(view: EditorView): DecorationSet {
      if (view.state.selection.ranges.some(r => !r.empty))
        return Decoration.none
      let lastLineStart = -1
      const deco: ReturnType<typeof activeLineDeco.range>[] = []
      for (const r of view.state.selection.ranges) {
        const line = view.lineBlockAt(r.head)
        if (line.from > lastLineStart) {
          deco.push(activeLineDeco.range(line.from))
          lastLineStart = line.from
        }
      }
      return Decoration.set(deco)
    }
  }, {
    decorations: v => v.decorations
  })
}

const activeLineGutterDeco = new class extends GutterMarker {
  elementClass = 'cm-activeLineGutter'
}

function selectionAwareActiveLineGutter() {
  return gutterLineClass.compute(['selection'], state => {
    if (state.selection.ranges.some(r => !r.empty))
      return RangeSet.empty
    const marks: ReturnType<typeof activeLineGutterDeco.range>[] = []
    let last = -1
    for (const range of state.selection.ranges) {
      const linePos = state.doc.lineAt(range.head).from
      if (linePos > last) {
        last = linePos
        marks.push(activeLineGutterDeco.range(linePos))
      }
    }
    return RangeSet.of(marks)
  })
}

interface Props {
  taskId: string
  relativePath: string
}

// ── Editor chrome — backgrounds, gutters, cursors ─────────────────────
// Colors route through CSS variables so light / dark modes both look right.
// The `{ dark: true }` flag is intentionally omitted — CodeMirror's built-in
// dark compensation would otherwise fight our light-mode palette.
export const verunTheme = EditorView.theme({
  '&': {
    backgroundColor: 'var(--surface-0)',
    color: 'var(--text-primary)',
    fontSize: 'var(--font-code-size, 13px)',
    height: '100%',
  },
  '.cm-scroller': {
    fontFamily: 'var(--font-code, "SF Mono", "Cascadia Code", "JetBrains Mono", "Fira Code", "Menlo", monospace)',
    lineHeight: '1.6',
    overflow: 'auto',
    scrollbarWidth: 'thin',
    scrollbarColor: 'var(--surface-3) transparent',
  },
  '.cm-content': {
    caretColor: 'var(--accent)',
    padding: '4px 0',
  },
  '.cm-cursor, .cm-dropCursor': {
    borderLeftColor: 'var(--accent)',
    borderLeftWidth: '2px',
  },
  '.cm-activeLine': {
    backgroundColor: 'var(--surface-1)',
  },
  '.cm-activeLineGutter': {
    backgroundColor: 'var(--surface-1)',
    color: 'var(--text-primary)',
  },
  '.cm-gutters': {
    backgroundColor: 'var(--surface-0)',
    color: 'var(--text-dim)',
    border: 'none',
    borderRight: '1px solid var(--border-subtle)',
    minWidth: '48px',
  },
  '.cm-lineNumbers .cm-gutterElement': {
    padding: '0 12px 0 16px',
    minWidth: '40px',
    fontSize: '12px',
    textAlign: 'right',
  },
  '.cm-foldPlaceholder': {
    backgroundColor: 'var(--surface-2)',
    border: 'none',
    color: 'var(--text-muted)',
    padding: '0 8px',
    borderRadius: '3px',
    margin: '0 4px',
  },
  '.cm-selectionBackground': {
    backgroundColor: 'rgb(var(--outline-rgb) / 0.10) !important',
  },
  '&.cm-focused .cm-selectionBackground': {
    backgroundColor: 'rgb(var(--accent-rgb) / 0.25) !important',
  },
  '.cm-selectionMatch': {
    backgroundColor: 'rgb(var(--outline-rgb) / 0.08)',
    borderRadius: '2px',
  },
  '.cm-matchingBracket': {
    backgroundColor: 'var(--surface-2)',
    outline: '1px solid var(--accent)',
    color: 'var(--text-primary) !important',
  },
  '.cm-nonmatchingBracket': {
    color: 'var(--status-error) !important',
  },
  // Search match highlighting (panel CSS is in SearchPanel.ts)
  '.cm-tooltip': {
    backgroundColor: 'var(--surface-2)',
    border: '1px solid var(--border-default)',
    borderRadius: '6px',
    boxShadow: '0 4px 16px rgb(0 0 0 / 0.25)',
  },
  '.cm-tooltip-autocomplete': {
    '& > ul > li': {
      padding: '4px 8px',
      fontSize: '12px',
      color: 'var(--text-primary)',
    },
    '& > ul > li[aria-selected]': {
      backgroundColor: 'rgb(var(--accent-rgb) / 0.2)',
      color: 'var(--text-primary)',
    },
  },
  '.cm-foldGutter': {
    width: '14px',
  },
  '.cm-foldGutter .cm-gutterElement': {
    color: 'var(--text-dim)',
    fontSize: '12px',
    padding: '0 2px',
    cursor: 'pointer',
  },
  '.cm-foldGutter .cm-gutterElement:hover': {
    color: 'var(--text-primary)',
  },
})

// ── Inline rename widget (VS Code style) ──────────────────────────────
const showRenameTooltip = StateEffect.define<Tooltip | null>()

const renameTooltipField = StateField.define<Tooltip | null>({
  create: () => null,
  update(tooltip, tr) {
    for (const e of tr.effects) {
      if (e.is(showRenameTooltip)) return e.value
    }
    return tooltip
  },
  provide: f => showTooltip.from(f),
})

function inlineRename(view: EditorView): boolean {
  const wordRange = view.state.wordAt(view.state.selection.main.head)
  const plugin = LSPPlugin.get(view)
  if (!wordRange || !plugin || !plugin.client.serverCapabilities?.renameProvider) return false

  const word = view.state.sliceDoc(wordRange.from, wordRange.to)

  view.dispatch({
    effects: showRenameTooltip.of({
      pos: wordRange.from,
      above: true,
      create: () => {
        const container = document.createElement('div')
        container.className = 'cm-rename-widget'

        const input = document.createElement('input')
        input.type = 'text'
        input.value = word
        input.className = 'cm-rename-input'
        input.setAttribute('spellcheck', 'false')

        const dismiss = () => {
          view.dispatch({ effects: showRenameTooltip.of(null) })
          view.focus()
        }

        const submit = () => {
          const newName = input.value.trim()
          dismiss()
          if (newName && newName !== word) {
            const p = LSPPlugin.get(view)
            if (!p) return
            p.client.sync()
            p.client.withMapping((mapping: any) =>
              p.client.request('textDocument/rename', {
                newName,
                position: p.toPosition(wordRange.from),
                textDocument: { uri: p.uri },
              }).then((response: any) => {
                if (!response) return
                for (const uri in response.changes) {
                  const lspChanges = response.changes[uri]
                  const file = p.client.workspace.getFile(uri)
                  if (!lspChanges.length || !file) continue
                  p.client.workspace.updateFile(uri, {
                    changes: lspChanges.map((change: any) => ({
                      from: mapping.mapPosition(uri, change.range.start),
                      to: mapping.mapPosition(uri, change.range.end),
                      insert: change.newText,
                    })),
                    userEvent: 'rename',
                  })
                }
              })
            )
          }
        }

        input.onkeydown = (e: KeyboardEvent) => {
          if (e.key === 'Enter') { e.preventDefault(); submit() }
          else if (e.key === 'Escape') { e.preventDefault(); dismiss() }
          e.stopPropagation()
        }
        input.onblur = dismiss

        container.appendChild(input)
        requestAnimationFrame(() => { input.focus(); input.select() })
        return { dom: container }
      },
    }),
  })
  return true
}

const renameWidgetTheme = EditorView.theme({
  '.cm-rename-widget': {
    backgroundColor: 'var(--surface-2)',
    border: '1px solid var(--border-default)',
    borderRadius: '4px',
    padding: '4px',
    boxShadow: '0 2px 8px rgb(0 0 0 / 0.25)',
  },
  '.cm-rename-input': {
    backgroundColor: 'var(--surface-1)',
    color: 'var(--text-primary)',
    border: '1px solid var(--border-default)',
    borderRadius: '3px',
    padding: '3px 6px',
    fontSize: '13px',
    fontFamily: 'var(--font-code, "SF Mono", "Cascadia Code", "JetBrains Mono", "Fira Code", monospace)',
    outline: 'none',
    width: '200px',
    height: '24px',
    boxSizing: 'border-box',
  },
  '.cm-rename-input:focus': {
    borderColor: 'var(--accent)',
  },
  // Position the tooltip properly
  '.cm-tooltip.cm-tooltip-above': {
    borderRadius: '4px',
  },
})

// ── Inline Find References (VS Code peek style) ────────────────────────
// The stock @codemirror/lsp-client panel renders unstyled HTML at the bottom
// of the editor. We replace it with a floating, theme-aware peek anchored at
// the cursor.

export interface ResolvedRef {
  fileName: string
  fileUri: string
  relativePath: string
  line: number
  lineText: string
  matchStart: number
  matchEnd: number
  rangeStart: { line: number; character: number }
}

export function stripCommonPrefix(uris: string[]): number {
  if (uris.length === 0) return 0
  const first = uris[0]
  let prefix = first.length
  for (let i = 1; i < uris.length; i++) {
    const uri = uris[i]
    let j = 0
    const e = Math.min(prefix, uri.length)
    while (j < e && first[j] === uri[j]) j++
    prefix = j
  }
  while (prefix > 0 && first[prefix - 1] !== '/') prefix--
  return prefix
}

export function groupReferencesByFile(refs: ResolvedRef[]): Array<{ fileName: string; fileUri: string; entries: ResolvedRef[] }> {
  const groups = new Map<string, { fileName: string; fileUri: string; entries: ResolvedRef[] }>()
  for (const ref of refs) {
    const existing = groups.get(ref.fileUri)
    if (existing) existing.entries.push(ref)
    else groups.set(ref.fileUri, { fileName: ref.fileName, fileUri: ref.fileUri, entries: [ref] })
  }
  return Array.from(groups.values())
}

const showReferencesTooltip = StateEffect.define<Tooltip | null>()

const referencesTooltipField = StateField.define<Tooltip | null>({
  create: () => null,
  update(tooltip, tr) {
    for (const e of tr.effects) {
      if (e.is(showReferencesTooltip)) return e.value
    }
    return tooltip
  },
  provide: f => showTooltip.from(f),
})

function closeReferencesPeek(view: EditorView): boolean {
  if (!view.state.field(referencesTooltipField, false)) return false
  view.dispatch({ effects: showReferencesTooltip.of(null) })
  return true
}

function inlineFindReferences(view: EditorView): boolean {
  const plugin = LSPPlugin.get(view)
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  if (!plugin || (plugin.client as any).hasCapability?.('referencesProvider') === false) return false

  const ctx = view.state.facet(editorContextFacet)
  if (!ctx) return false
  // workspace URI prefix ("file:///abs/path/to/worktree/") — everything in
  // plugin.uri up to the current file's relative path.
  const uriPrefix = plugin.uri.endsWith(ctx.relativePath)
    ? plugin.uri.slice(0, plugin.uri.length - ctx.relativePath.length)
    : ''

  plugin.client.sync()
  const cursorPos = view.state.selection.main.head
  const mapping = plugin.client.workspaceMapping()
  let tooltipStaged = false

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  plugin.client.request<any, any[] | null>('textDocument/references', {
    textDocument: { uri: plugin.uri },
    position: plugin.toPosition(cursorPos),
    context: { includeDeclaration: true },
  }).then(async (response) => {
    if (!response?.length) return

    // Cache line lookups per-file so N references in one file only fetch once.
    const docCache = new Map<string, Text>()
    const getDoc = async (uri: string): Promise<Text | null> => {
      const cached = docCache.get(uri)
      if (cached) return cached
      const file = await plugin.client.workspace.requestFile(uri)
      if (file) {
        const v = file.getView()
        const doc = v ? v.state.doc : file.doc
        docCache.set(uri, doc)
        return doc
      }
      // Fall back to disk for files not open in the workspace.
      if (!uriPrefix || !uri.startsWith(uriPrefix)) return null
      const rel = decodeURIComponent(uri.slice(uriPrefix.length))
      try {
        const text = await ipc.readWorktreeFile(ctx.taskId, rel)
        const doc = Text.of(text.split(/\r?\n/))
        docCache.set(uri, doc)
        return doc
      } catch {
        return null
      }
    }

    const resolved: ResolvedRef[] = []
    const prefixLen = stripCommonPrefix(response.map(l => l.uri))
    for (const loc of response) {
      const doc = await getDoc(loc.uri)
      if (!doc) continue
      const startLine = loc.range.start.line + 1
      if (startLine < 1 || startLine > doc.lines) continue
      const line = doc.line(startLine)
      const sameLine = loc.range.end.line === loc.range.start.line
      const matchStart = Math.max(0, Math.min(line.length, loc.range.start.character))
      const matchEnd = sameLine
        ? Math.max(matchStart, Math.min(line.length, loc.range.end.character))
        : line.length
      const relativePath = uriPrefix && loc.uri.startsWith(uriPrefix)
        ? decodeURIComponent(loc.uri.slice(uriPrefix.length))
        : loc.uri
      resolved.push({
        fileName: loc.uri.slice(prefixLen),
        fileUri: loc.uri,
        relativePath,
        line: line.number,
        lineText: line.text,
        matchStart,
        matchEnd,
        rangeStart: loc.range.start,
      })
    }
    if (!resolved.length) return
    view.dispatch({
      effects: showReferencesTooltip.of({
        pos: cursorPos,
        above: true,
        strictSide: false,
        create: () => buildReferencesPeek(view, resolved, mapping, ctx.taskId),
      }),
    })
    tooltipStaged = true
  }).catch((err) => {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    ;(plugin as any).reportError?.('Finding references failed', err)
  }).finally(() => { if (!tooltipStaged) mapping.destroy() })

  return true
}

function buildReferencesPeek(
  view: EditorView,
  refs: ResolvedRef[],
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  mapping: any,
  taskId: string,
) {
  const container = document.createElement('div')
  container.className = 'cm-references-peek'

  const groups = groupReferencesByFile(refs)
  const header = document.createElement('div')
  header.className = 'cm-references-peek-header'
  const refLabel = refs.length === 1 ? 'reference' : 'references'
  const fileLabel = groups.length === 1 ? 'file' : 'files'
  const title = document.createElement('span')
  title.textContent = `${refs.length} ${refLabel} in ${groups.length} ${fileLabel}`
  header.appendChild(title)
  const closeBtn = document.createElement('button')
  closeBtn.className = 'cm-references-peek-close'
  closeBtn.setAttribute('aria-label', 'Close')
  closeBtn.innerHTML = '&times;'
  closeBtn.addEventListener('click', () => dismiss())
  header.appendChild(closeBtn)
  container.appendChild(header)

  const list = document.createElement('div')
  list.className = 'cm-references-peek-list'
  list.setAttribute('role', 'listbox')
  list.tabIndex = 0

  const rowItems: Array<{ el: HTMLElement; ref: ResolvedRef }> = []

  for (const group of groups) {
    const fileHeader = document.createElement('div')
    fileHeader.className = 'cm-references-peek-file'
    fileHeader.textContent = group.fileName
    fileHeader.title = group.fileName
    list.appendChild(fileHeader)

    for (const ref of group.entries) {
      const row = document.createElement('div')
      row.className = 'cm-references-peek-row'
      row.setAttribute('role', 'option')

      const lineNo = document.createElement('span')
      lineNo.className = 'cm-references-peek-line'
      lineNo.textContent = String(ref.line)
      row.appendChild(lineNo)

      const snippet = document.createElement('span')
      snippet.className = 'cm-references-peek-snippet'
      const maxBefore = 40
      const maxAfter = 100
      const beforeStart = Math.max(0, ref.matchStart - maxBefore)
      const before = ref.lineText.slice(beforeStart, ref.matchStart)
      const match = ref.lineText.slice(ref.matchStart, ref.matchEnd)
      const after = ref.lineText.slice(ref.matchEnd, Math.min(ref.lineText.length, ref.matchEnd + maxAfter))
      if (beforeStart > 0) snippet.appendChild(document.createTextNode('…'))
      if (before) snippet.appendChild(document.createTextNode(before))
      const strong = document.createElement('strong')
      strong.textContent = match
      snippet.appendChild(strong)
      if (after) snippet.appendChild(document.createTextNode(after))
      row.appendChild(snippet)

      row.addEventListener('click', () => navigateTo(ref))
      rowItems.push({ el: row, ref })
      list.appendChild(row)
    }
  }

  let selected = 0
  const setSelection = (i: number) => {
    if (rowItems.length === 0) return
    selected = ((i % rowItems.length) + rowItems.length) % rowItems.length
    rowItems.forEach((it, idx) => {
      if (idx === selected) {
        it.el.setAttribute('aria-selected', 'true')
        it.el.scrollIntoView({ block: 'nearest' })
      } else {
        it.el.removeAttribute('aria-selected')
      }
    })
  }
  if (rowItems[0]) rowItems[0].el.setAttribute('aria-selected', 'true')

  const dismiss = () => {
    view.dispatch({ effects: showReferencesTooltip.of(null) })
    view.focus()
  }

  const navigateTo = (ref: ResolvedRef) => {
    // Open the file as a pinned tab and queue a go-to-line request — the
    // CodeEditor drains this on mount/effect, which handles the async tab
    // open + initial content load without racing our selection dispatch.
    const name = ref.relativePath.split('/').pop() || ref.relativePath
    openFilePinned(taskId, ref.relativePath, name)
    setPendingGoToLine({
      taskId,
      relativePath: ref.relativePath,
      line: ref.rangeStart.line + 1,
      column: ref.rangeStart.character + 1,
    })
    view.dispatch({ effects: showReferencesTooltip.of(null) })
  }

  list.addEventListener('keydown', (e: KeyboardEvent) => {
    if (e.key === 'Escape') { e.preventDefault(); dismiss() }
    else if (e.key === 'ArrowDown') { e.preventDefault(); setSelection(selected + 1) }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setSelection(selected - 1) }
    else if (e.key === 'Home') { e.preventDefault(); setSelection(0) }
    else if (e.key === 'End') { e.preventDefault(); setSelection(rowItems.length - 1) }
    else if (e.key === 'Enter') {
      e.preventDefault()
      const sel = rowItems[selected]
      if (sel) navigateTo(sel.ref)
    }
    else return
    e.stopPropagation()
  })

  container.appendChild(list)
  requestAnimationFrame(() => list.focus())

  return { dom: container, destroy: () => mapping.destroy() }
}

const referencesPeekTheme = EditorView.theme({
  '.cm-references-peek': {
    minWidth: '360px',
    maxWidth: '560px',
    maxHeight: '340px',
    display: 'flex',
    flexDirection: 'column',
    backgroundColor: 'var(--surface-2)',
    border: '1px solid var(--border-default)',
    borderRadius: '6px',
    boxShadow: '0 6px 24px rgb(0 0 0 / 0.25)',
    overflow: 'hidden',
    fontFamily: 'var(--font-ui)',
  },
  '.cm-references-peek-header': {
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: '8px',
    padding: '6px 8px 6px 10px',
    fontSize: '11px',
    fontWeight: '600',
    color: 'var(--text-muted)',
    textTransform: 'uppercase',
    letterSpacing: '0.04em',
    borderBottom: '1px solid var(--border-subtle)',
    backgroundColor: 'var(--surface-1)',
  },
  '.cm-references-peek-close': {
    background: 'transparent',
    border: 'none',
    color: 'var(--text-muted)',
    cursor: 'pointer',
    fontSize: '16px',
    lineHeight: '1',
    padding: '2px 6px',
    borderRadius: '3px',
  },
  '.cm-references-peek-close:hover': {
    backgroundColor: 'rgb(var(--outline-rgb) / 0.08)',
    color: 'var(--text-primary)',
  },
  '.cm-references-peek-list': {
    overflow: 'auto',
    padding: '4px 0',
    outline: 'none',
  },
  '.cm-references-peek-file': {
    padding: '6px 10px 2px 10px',
    fontSize: '11px',
    fontWeight: '500',
    color: 'var(--text-secondary)',
    fontFamily: 'var(--font-code)',
    opacity: '0.85',
    whiteSpace: 'nowrap',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
  },
  '.cm-references-peek-row': {
    display: 'flex',
    alignItems: 'baseline',
    gap: '10px',
    padding: '3px 10px 3px 20px',
    cursor: 'pointer',
    fontFamily: 'var(--font-code)',
    fontSize: '12px',
    color: 'var(--text-primary)',
    whiteSpace: 'nowrap',
    overflow: 'hidden',
  },
  '.cm-references-peek-row:hover': {
    backgroundColor: 'rgb(var(--outline-rgb) / 0.06)',
  },
  '.cm-references-peek-row[aria-selected="true"]': {
    backgroundColor: 'rgb(var(--accent-rgb) / 0.22)',
  },
  '.cm-references-peek-line': {
    minWidth: '30px',
    textAlign: 'right',
    color: 'var(--text-muted)',
    flexShrink: '0',
  },
  '.cm-references-peek-snippet': {
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    color: 'var(--text-secondary)',
  },
  '.cm-references-peek-snippet strong': {
    color: 'var(--accent)',
    fontWeight: '600',
    backgroundColor: 'rgb(var(--accent-rgb) / 0.15)',
    padding: '0 2px',
    borderRadius: '2px',
  },
})

// ── Cmd+hover underline (VS Code style) ─────────────────────────────
const setHoverRange = StateEffect.define<{ from: number; to: number } | null>()

const hoverUnderlineField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    for (const e of tr.effects) {
      if (e.is(setHoverRange)) {
        if (!e.value) return Decoration.none
        return RangeSet.of([
          Decoration.mark({ class: 'cm-definition-hover' }).range(e.value.from, e.value.to),
        ])
      }
    }
    return decos.map(tr.changes)
  },
  provide: f => EditorView.decorations.from(f),
})

const hoverUnderlineTheme = EditorView.theme({
  '.cm-definition-hover': {
    textDecoration: 'underline',
    cursor: 'pointer',
  },
})

// ── Editor context facet — carries taskId + relativePath to module-level
// extensions (the merged hover tooltip needs these for the "Ask agent to
// fix" action, which references the current file and task).
interface EditorContext { taskId: string; relativePath: string }
const editorContextFacet = Facet.define<EditorContext, EditorContext | null>({
  combine: (values) => values.length > 0 ? values[0] : null,
})

// ── Merged hover tooltip (diagnostic + type, single popup) ─────────────
// The LSP client's hoverTooltips() and @codemirror/lint's hover each render
// their own tooltip at the same position, so hovering an errored identifier
// stacks the type info on top of the error. We disable both (see
// `languageServerExtensions` replacement in `src/lib/lsp.ts` and the
// `linter(null, { tooltipFilter })` below) and render one merged tooltip:
// error section first, then type info, with a divider.
function renderHoverContents(plugin: any, contents: any): string {
  if (!contents) return ''
  if (Array.isArray(contents)) return contents.map(c => renderHoverContents(plugin, c)).filter(Boolean).join('<br>')
  if (typeof contents === 'string') return plugin.docToHTML(contents, 'markdown')
  if ('kind' in contents) return plugin.docToHTML(contents)
  if ('value' in contents) return plugin.docToHTML(String(contents.value ?? ''), 'markdown')
  return ''
}

type PositionedDiagnostic = Diagnostic & { from: number; to: number }

const mergedHoverTooltip = hoverTooltip(async (view, pos) => {
  // 1. Collect lint diagnostics covering `pos`
  const diags: PositionedDiagnostic[] = []
  forEachDiagnostic(view.state, (d: Diagnostic, from: number, to: number) => {
    if (pos >= from && pos <= to) diags.push({ ...d, from, to })
  })

  // 2. Fetch LSP hover (types) in parallel
  const plugin = LSPPlugin.get(view)
  let hoverHtml = ''
  let hoverFrom = pos
  let hoverTo = pos
  if (plugin && plugin.client.serverCapabilities?.hoverProvider) {
    try {
      plugin.client.sync()
      const result: any = await plugin.client.request('textDocument/hover', {
        position: plugin.toPosition(pos),
        textDocument: { uri: plugin.uri },
      })
      if (result && result.contents) {
        hoverHtml = renderHoverContents(plugin, result.contents)
        if (result.range) {
          hoverFrom = plugin.fromPosition(result.range.start)
          hoverTo = plugin.fromPosition(result.range.end)
        }
      }
    } catch { /* swallow — show diagnostics-only tooltip if types failed */ }
  }

  if (diags.length === 0 && !hoverHtml) return null

  return {
    pos: diags.length > 0 ? Math.min(diags[0].from, hoverFrom) : hoverFrom,
    end: diags.length > 0 ? Math.max(diags[diags.length - 1].to, hoverTo) : hoverTo,
    above: true,
    create: () => {
      const dom = document.createElement('div')
      dom.className = 'cm-merged-hover'
      // Cap the tooltip size to the smaller of a fixed ceiling and the
      // editor's bounds, so it never overflows its container (and also
      // stays readable on huge monitors).
      const rect = view.dom.getBoundingClientRect()
      dom.style.maxWidth = `${Math.min(560, Math.max(240, Math.floor(rect.width - 24)))}px`
      dom.style.maxHeight = `${Math.min(400, Math.max(120, Math.floor(rect.height - 48)))}px`

      const ctx = view.state.facet(editorContextFacet)

      // Scrollable content area — errors + type info scroll together,
      // action footer stays pinned at the bottom (VS Code layout).
      const scroll = document.createElement('div')
      scroll.className = 'cm-merged-hover-scroll'
      dom.appendChild(scroll)

      if (diags.length > 0) {
        const errSection = document.createElement('div')
        errSection.className = 'cm-merged-hover-errors'
        for (const d of diags) {
          const row = document.createElement('div')
          row.className = `cm-merged-hover-diagnostic cm-merged-hover-${d.severity}`
          const msg = document.createElement('span')
          msg.className = 'cm-merged-hover-message'
          msg.textContent = d.message
          row.appendChild(msg)
          if (d.source) {
            const meta = document.createElement('span')
            meta.className = 'cm-merged-hover-meta'
            meta.textContent = d.source
            row.appendChild(meta)
          }
          errSection.appendChild(row)
        }
        scroll.appendChild(errSection)
      }

      if (hoverHtml) {
        if (diags.length > 0) {
          const divider = document.createElement('div')
          divider.className = 'cm-merged-hover-divider'
          scroll.appendChild(divider)
        }
        const typeSection = document.createElement('div')
        typeSection.className = 'cm-merged-hover-type cm-lsp-documentation'
        typeSection.innerHTML = hoverHtml
        scroll.appendChild(typeSection)
      }

      // "Ask agent to fix" — pinned footer (VS Code style). Prefills the
      // message input with a template referencing the current file and the
      // diagnostic(s) at this position, then focuses the session tab. User
      // reviews and sends manually.
      if (diags.length > 0 && ctx) {
        const actions = document.createElement('div')
        actions.className = 'cm-merged-hover-actions'
        const askBtn = document.createElement('button')
        askBtn.className = 'cm-merged-hover-ask'
        askBtn.type = 'button'
        askBtn.textContent = 'Ask agent to fix'
        askBtn.onclick = (e) => {
          e.preventDefault()
          e.stopPropagation()
          const line = view.state.doc.lineAt(pos).number
          const messages = diags.map(d => `- ${d.message}`).join('\n')
          const text = diags.length === 1
            ? `Fix this error in @${ctx.relativePath} (line ${line}):\n\n${diags[0].message}`
            : `Fix these errors in @${ctx.relativePath} (line ${line}):\n\n${messages}`
          setMainView(ctx.taskId, 'session')
          setChatPrefillRequest({ text })
        }
        actions.appendChild(askBtn)
        dom.appendChild(actions)
      }

      // resize:false prevents CodeMirror from rewriting dom.style.height on
      // every measure pass. Without it, our overflow:auto scroll event
      // triggers another measure, which CM answers by resizing the tooltip
      // again — a feedback loop that manifests as a slow "animation" while
      // the popup settles. Our inline maxWidth/maxHeight already handle
      // containment.
      return { dom, resize: false }
    },
  }
}, { hideOn: tr => tr.docChanged })

const mergedHoverTheme = EditorView.theme({
  '.cm-merged-hover': {
    display: 'flex',
    flexDirection: 'column',
    fontSize: '12.5px',
    lineHeight: '1.5',
    color: 'var(--text-primary)',
    userSelect: 'text',
    WebkitUserSelect: 'text',
    cursor: 'text',
    minHeight: '0',
  },
  '.cm-merged-hover *': {
    userSelect: 'text',
    WebkitUserSelect: 'text',
  },
  '.cm-merged-hover-scroll': {
    flex: '1 1 auto',
    minHeight: '0',
    overflow: 'auto',
    padding: '6px 0',
  },
  '.cm-merged-hover-errors': {
    padding: '2px 10px 6px',
  },
  '.cm-merged-hover-diagnostic': {
    display: 'flex',
    alignItems: 'flex-start',
    gap: '7px',
    padding: '2px 0',
  },
  '.cm-merged-hover-dot': {
    display: 'inline-block',
    width: '6px',
    height: '6px',
    borderRadius: '50%',
    marginTop: '6px',
    flexShrink: '0',
  },
  '.cm-merged-hover-error .cm-merged-hover-dot': { backgroundColor: 'var(--status-error)' },
  '.cm-merged-hover-warning .cm-merged-hover-dot': { backgroundColor: '#f59e0b' },
  '.cm-merged-hover-info .cm-merged-hover-dot': { backgroundColor: 'var(--status-done)' },
  '.cm-merged-hover-hint .cm-merged-hover-dot': { backgroundColor: 'var(--text-dim)' },
  '.cm-merged-hover-message': {
    flex: '1',
    whiteSpace: 'pre-wrap',
    wordBreak: 'break-word',
  },
  '.cm-merged-hover-error .cm-merged-hover-message': { color: 'var(--status-error)' },
  '.cm-merged-hover-warning .cm-merged-hover-message': { color: '#b45309' },
  '.cm-merged-hover-meta': {
    color: 'var(--text-muted)',
    fontSize: '11px',
    marginLeft: '4px',
    flexShrink: '0',
  },
  '.cm-merged-hover-actions': {
    flex: '0 0 auto',
    padding: '6px 10px',
    display: 'flex',
    justifyContent: 'flex-end',
    gap: '6px',
    borderTop: '1px solid var(--border-default)',
    backgroundColor: 'var(--surface-1)',
  },
  '.cm-merged-hover-ask': {
    fontSize: '11.5px',
    padding: '3px 8px',
    borderRadius: '4px',
    border: '1px solid var(--border-default)',
    backgroundColor: 'var(--surface-3)',
    color: 'var(--text-primary)',
    cursor: 'pointer',
    fontFamily: 'inherit',
  },
  '.cm-merged-hover-ask:hover': {
    backgroundColor: 'var(--surface-4)',
    borderColor: 'var(--accent)',
    color: 'var(--text-primary)',
  },
  '.cm-merged-hover-divider': {
    height: '1px',
    backgroundColor: 'var(--border-default)',
    margin: '4px 0',
  },
  '.cm-merged-hover-type': {
    padding: '4px 10px',
  },
  '.cm-merged-hover-type p': { margin: '2px 0' },
  '.cm-merged-hover-type pre': {
    margin: '4px 0',
    padding: '6px 8px',
    backgroundColor: 'var(--surface-0)',
    borderRadius: '4px',
    overflow: 'auto',
  },
  '.cm-merged-hover-type code': {
    fontFamily: 'var(--font-code, "SF Mono", "Cascadia Code", "JetBrains Mono", "Fira Code", monospace)',
    fontSize: '12px',
  },
})

// ── Language detection ─────────────────────────────────────────────────
export function langFromExt(path: string): Extension | null {
  const ext = path.split('.').pop()?.toLowerCase() || ''
  const name = path.split('/').pop()?.toLowerCase() || ''

  // Check filename first for special cases
  if (name === 'dockerfile' || name.startsWith('dockerfile.')) return null
  if (name === 'makefile' || name === 'gnumakefile') return null

  switch (ext) {
    case 'js': case 'mjs': case 'cjs':
      return javascript()
    case 'ts': case 'mts': case 'cts':
      return javascript({ typescript: true })
    case 'jsx':
      return javascript({ jsx: true })
    case 'tsx':
      return javascript({ typescript: true, jsx: true })
    case 'py': case 'pyi': case 'pyw':
      return python()
    case 'rs':
      return rust()
    case 'json': case 'jsonc': case 'json5':
      return json()
    case 'html': case 'htm': case 'svelte': case 'vue':
      return html()
    case 'css':
      return css()
    case 'scss': case 'sass':
      return sass()
    case 'md': case 'mdx':
      return markdown()
    case 'java':
      return java()
    case 'c': case 'cpp': case 'h': case 'hpp': case 'cc': case 'cxx':
      return cpp()
    case 'go':
      return go()
    case 'php':
      return php()
    case 'sql':
      return sql()
    case 'xml': case 'svg': case 'xsl': case 'xsd': case 'wsdl': case 'plist':
      return xml()
    case 'yaml': case 'yml':
      return yaml()
    case 'toml':
      return json()
    default:
      return null
  }
}

// ── Build all extensions for a given file path ─────────────────────────
function buildExtensions(taskId: string, path: string, onDocChange: (content: string) => void, onSave: () => void): Extension[] {
  const exts: Extension[] = [
    // Theme & highlighting
    verunTheme,
    searchPanelTheme,
    renameWidgetTheme,
    renameTooltipField,
    referencesPeekTheme,
    referencesTooltipField,
    hoverUnderlineTheme,
    hoverUnderlineField,
    mergedHoverTheme,
    mergedHoverTooltip,
    editorContextFacet.of({ taskId, relativePath: path }),
    // Clamp tooltip positioning to the editor bounds so hover popups never
    // overflow into adjacent panels (problems panel, sidebar, etc).
    tooltips({
      tooltipSpace: (view) => {
        const r = view.dom.getBoundingClientRect()
        return { top: r.top + 4, left: r.left + 4, bottom: r.bottom - 4, right: r.right - 4 }
      },
    }),
    // Suppress @codemirror/lint's built-in diagnostic hover tooltip so it
    // doesn't stack on top of our merged tooltip. Squigglies still render.
    linter(null, { tooltipFilter: () => [] }),
    syntaxHighlighting(verunHighlightStyle),

    // Core editor features
    lineNumbers(),
    selectionAwareActiveLine(),
    selectionAwareActiveLineGutter(),
    highlightSpecialChars(),
    drawSelection(),
    dropCursor(),
    rectangularSelection(),
    crosshairCursor(),
    indentOnInput(),
    indentUnit.of('  '),
    bracketMatching(),
    closeBrackets(),
    autocompletion(),
    history(),
    search({ top: true, createPanel: createSearchPanel }),
    highlightSelectionMatches(),
    EditorView.lineWrapping,

    // Code folding
    foldGutter({
      openText: '\u25BE',
      closedText: '\u25B8',
    }),

    // Keymaps
    keymap.of([
      ...closeBracketsKeymap,
      ...defaultKeymap,
      ...searchKeymap,
      ...historyKeymap,
      ...foldKeymap,
      ...completionKeymap,
      ...jumpToDefinitionKeymap,
      ...formatKeymap,
      { key: 'Shift-F12', run: inlineFindReferences, preventDefault: true },
      { key: 'Escape', run: closeReferencesPeek },
      { key: 'F2', run: inlineRename, preventDefault: true },
      indentWithTab,
      { key: 'Mod-s', run: () => { onSave(); return true } },
    ]),

    // Cmd+Click → go to definition, Cmd+hover → underline
    (() => {
      let lastMouse: { x: number; y: number } | null = null

      const updateHover = (view: EditorView, x: number, y: number, mod: boolean) => {
        if (!mod) {
          view.dispatch({ effects: setHoverRange.of(null) })
          return
        }
        const pos = view.posAtCoords({ x, y })
        if (pos == null) { view.dispatch({ effects: setHoverRange.of(null) }); return }
        const word = view.state.wordAt(pos)
        if (!word) { view.dispatch({ effects: setHoverRange.of(null) }); return }

        // Only update if the range actually changed
        const cur = view.state.field(hoverUnderlineField)
        let same = false
        cur.between(word.from, word.to, (f, t) => { if (f === word.from && t === word.to) same = true })
        if (!same) view.dispatch({ effects: setHoverRange.of({ from: word.from, to: word.to }) })
      }

      return EditorView.domEventHandlers({
        click: (event, view) => {
          if (event.metaKey || event.ctrlKey) {
            event.preventDefault()
            view.dispatch({ effects: setHoverRange.of(null) })
            const pos = view.posAtCoords({ x: event.clientX, y: event.clientY })
            if (pos != null) {
              view.dispatch({ selection: { anchor: pos } })
              jumpToDefinition(view)
            }
            return true
          }
          return false
        },
        mousemove: (event, view) => {
          lastMouse = { x: event.clientX, y: event.clientY }
          updateHover(view, event.clientX, event.clientY, event.metaKey || event.ctrlKey)
          return false
        },
        mouseleave: (_event, view) => {
          lastMouse = null
          view.dispatch({ effects: setHoverRange.of(null) })
          return false
        },
        keydown: (event, view) => {
          if ((event.key === 'Meta' || event.key === 'Control') && lastMouse) {
            updateHover(view, lastMouse.x, lastMouse.y, true)
          }
          return false
        },
        keyup: (event, view) => {
          if (event.key === 'Meta' || event.key === 'Control') {
            view.dispatch({ effects: setHoverRange.of(null) })
          }
          return false
        },
      })
    })(),

    // Doc change listener
    EditorView.updateListener.of((update) => {
      if (update.docChanged) {
        onDocChange(update.state.doc.toString())
      }
    }),

    // Context menu handler — move cursor to click position first
    EditorView.domEventHandlers({
      contextmenu: (event, view) => {
        event.preventDefault()
        // Move cursor to right-click position so Go to Definition works on the right word,
        // but preserve an existing selection if the click landed inside it (so Copy works).
        const pos = view.posAtCoords({ x: event.clientX, y: event.clientY })
        if (pos != null) {
          const sel = view.state.selection.main
          const inside = !sel.empty && pos >= sel.from && pos <= sel.to
          if (!inside) {
            view.dispatch({ selection: { anchor: pos } })
          }
        }
        const editorEl = view.dom.closest('.code-editor-wrapper')
        if (editorEl) {
          editorEl.dispatchEvent(new CustomEvent('editor-context-menu', {
            detail: { x: event.clientX, y: event.clientY },
            bubbles: true,
          }))
        }
        return true
      },
    }),
  ]

  const lang = langFromExt(path)
  if (lang) exts.push(lang)

  return exts
}

// ── Editor state cache — preserves cursor, selection, and undo/redo across tab switches.
// We cache a JSON snapshot (not the EditorState itself) so we can rebuild a fresh
// state with live extensions on restore. Caching the EditorState directly leaks
// stale references (e.g. the LSP plugin ties to a specific LSPClient instance).
type CachedSnapshot = { doc: string; state: any /* serialized by toJSON */ }
const editorStateCache = new Map<string, CachedSnapshot>()
const scrollPositionCache = new Map<string, { top: number; left: number }>()

function cacheKey(taskId: string, relativePath: string) {
  return `${taskId}:${relativePath}`
}

function snapshotEditorState(key: string, view: EditorView) {
  editorStateCache.set(key, {
    doc: view.state.doc.toString(),
    state: view.state.toJSON({ history: historyField }),
  })
  scrollPositionCache.set(key, {
    top: view.scrollDOM.scrollTop,
    left: view.scrollDOM.scrollLeft,
  })
}

export function clearEditorStateCache(taskId: string, relativePath: string) {
  const key = cacheKey(taskId, relativePath)
  editorStateCache.delete(key)
  scrollPositionCache.delete(key)
}

/** Clear all cached editor state for a task (call on task deletion/archive). */
export function clearAllEditorStateForTask(taskId: string) {
  const prefix = `${taskId}:`
  for (const key of editorStateCache.keys()) {
    if (key.startsWith(prefix)) editorStateCache.delete(key)
  }
  for (const key of scrollPositionCache.keys()) {
    if (key.startsWith(prefix)) scrollPositionCache.delete(key)
  }
}

// ── Component ──────────────────────────────────────────────────────────
export const CodeEditor: Component<Props> = (props) => {
  const [originalContent, setOriginalContent] = createSignal('')
  const [loading, setLoading] = createSignal(true)
  const [contextMenu, setContextMenu] = createSignal<{ x: number; y: number } | null>(null)

  let editorView: EditorView | undefined
  let containerRef: HTMLDivElement | undefined
  let editorParentRef: HTMLDivElement | undefined
  // Cursor position saved at right-click time, for context menu actions
  let contextMenuCursorPos: number | null = null

  // Current content — tracked for save, not reactive for CM
  let currentContent = ''
  // Current file URI for LSP view registration
  let currentFileUri = ''
  // Current cache key for saving/restoring editor state
  let currentFileKey = ''

  const snapshotCurrentEditor = () => {
    if (!editorView || !currentFileKey) return
    snapshotEditorState(currentFileKey, editorView)
  }

  // Clear editor state cache when a tab is closed or task is deleted
  const unsubTabClose = onTabClose(clearEditorStateCache)
  const unsubTaskCleanup = onTaskCleanup(clearAllEditorStateForTask)
  const unsubBeforeActiveEditorChange = onBeforeActiveEditorChange((taskId, relativePath) => {
    if (taskId !== props.taskId) return
    if (relativePath !== props.relativePath) return
    if (mainView(props.taskId) !== props.relativePath) return
    snapshotCurrentEditor()
  })
  onCleanup(() => { unsubTabClose(); unsubTaskCleanup(); unsubBeforeActiveEditorChange() })

  const save = async () => {
    const targetTaskId = props.taskId
    const targetPath = props.relativePath
    const contentToSave = editorView ? editorView.state.doc.toString() : currentContent
    if (isExternalFile(targetPath)) return
    try {
      const task = await ipc.getTask(targetTaskId)
      if (task) {
        const ok = await checkBeforeSave(targetTaskId, targetPath, task.worktreePath, contentToSave)
        if (!ok) return // conflict dialog is now showing; resolution writes the file
      }
      await ipc.writeTextFile(targetTaskId, targetPath, contentToSave)
      if (props.taskId === targetTaskId && props.relativePath === targetPath) {
        setOriginalContent(contentToSave)
      }
      setCachedOriginal(targetTaskId, targetPath, contentToSave)
      setTabDirty(targetTaskId, targetPath, false)
    } catch (e) {
      console.error('Save failed:', e)
    }
  }

  // ── Go-to-line ──────────────────────────────────────────────────────
  // Scrolls the editor to a specific line/column and focuses it.
  const goToLine = (line: number, column: number, preserveFocus?: boolean) => {
    if (!editorView) return
    const l = Math.min(line, editorView.state.doc.lines)
    const lineInfo = editorView.state.doc.line(l)
    const col = Math.min(column - 1, lineInfo.length)
    const pos = lineInfo.from + col
    editorView.dispatch({
      selection: { anchor: pos },
      effects: EditorView.scrollIntoView(pos, { y: 'center' }),
    })
    if (!preserveFocus) editorView.focus()
  }

  // Drains the pendingGoToLine signal if it targets this file.
  const drainPendingGoToLine = () => {
    const req = pendingGoToLine(props.taskId)
    if (!req || req.relativePath !== props.relativePath) return
    if (!editorView) return
    consumeGoToLine(props.taskId)
    goToLine(req.line, req.column, req.preserveFocus)
  }

  let unsubLspReady: (() => void) | undefined
  let loadSeq = 0

  // ── Editor lifecycle ──────────────────────────────────────────────
  const createEditor = async (doc: string, path: string, worktreePath: string, seq: number) => {
    // Save outgoing editor snapshot (selection + history) as JSON so we can
    // rebuild with fresh extensions on restore — caching EditorState directly
    // pins stale plugin references (notably the LSP plugin's LSPClient).
    snapshotCurrentEditor()

    // Destroy previous instance
    unsubLspReady?.()
    unsubLspReady = undefined
    if (editorView) {
      if (currentFileUri) unregisterEditorView(currentFileUri)
      editorView.destroy()
      editorView = undefined
    }

    if (!editorParentRef || seq !== loadSeq) return

    const newKey = cacheKey(props.taskId, path)
    currentFileKey = newKey

    // Always build fresh extensions so the LSP plugin is wired to the current
    // live LSPClient, and the view/workspace references are fresh.
    const extensions = buildExtensions(
      props.taskId,
      path,
      (content) => {
        currentContent = content
        setCachedContent(props.taskId, props.relativePath, content)
        setTabDirty(props.taskId, props.relativePath, content !== originalContent())
      },
      save,
    )

    if (isExternalFile(path)) {
      extensions.push(EditorState.readOnly.of(true), EditorView.editable.of(false))
    }

    // Add LSP plugin inside a Compartment so idle-evicted or restarted servers
    // rebind transparently without recreating the editor view.
    const lspCompartment = new Compartment()
    let lspFileUri: string | null = null
    let lspLanguageId: string | null = null
    if (!isExternalFile(path) && isLspSupported(path) && worktreePath) {
      lspFileUri = `file://${editorFilePath(worktreePath, path)}`
      const ext = path.split('.').pop()?.toLowerCase() || ''
      lspLanguageId = ext === 'tsx' ? 'typescriptreact'
        : ext === 'jsx' ? 'javascriptreact'
        : ['mjs', 'cjs', 'js'].includes(ext) ? 'javascript'
        : 'typescript'
      try {
        const client = await getLspClient(props.taskId, worktreePath)
        if (seq !== loadSeq) return
        extensions.push(lspCompartment.of(client.plugin(lspFileUri, lspLanguageId)))
      } catch (e) {
        if (seq !== loadSeq) return
        console.warn('LSP not available:', e)
        extensions.push(lspCompartment.of([]))
      }
    }

    if (!editorParentRef || seq !== loadSeq) return

    // Restore selection + history from the cached snapshot if the doc still matches.
    const cached = editorStateCache.get(newKey)
    let state: EditorState
    if (cached && cached.doc === doc) {
      try {
        state = EditorState.fromJSON(cached.state, { doc, extensions }, { history: historyField })
      } catch {
        state = EditorState.create({ doc, extensions })
      }
    } else {
      state = EditorState.create({ doc, extensions })
    }

    const view = new EditorView({ state, parent: editorParentRef })
    editorView = view

    if (lspFileUri && lspLanguageId) {
      const boundUri = lspFileUri
      const boundLang = lspLanguageId
      unsubLspReady = onLspClientReady(props.taskId, (newClient) => {
        if (editorView !== view) return
        view.dispatch({
          effects: lspCompartment.reconfigure(newClient.plugin(boundUri, boundLang)),
        })
      })
    }

    // Restore scroll position after DOM layout
    const savedScroll = scrollPositionCache.get(newKey)
    if (savedScroll) {
      requestAnimationFrame(() => {
        editorView?.scrollDOM.scrollTo(savedScroll.left, savedScroll.top)
      })
    }

    if (worktreePath) {
      currentFileUri = `file://${editorFilePath(worktreePath, path)}`
      registerEditorView(currentFileUri, editorView)
    }

    // Apply any pending go-to-line now that the editor is ready.
    // Snapshot the preserveFocus flag before draining (which clears the signal).
    const pending = pendingGoToLine(props.taskId)
    const preserveFocus = !!(pending && pending.relativePath === props.relativePath && pending.preserveFocus)
    drainPendingGoToLine()

    // Auto-focus the editor so the cursor is visible and keyboard input works,
    // unless the open was a preview-style request (e.g. workspace search nav).
    if (!preserveFocus) editorView.focus()
  }

  // Load file content and (re)create the editor when the file changes
  // Also reruns when fileSync bumps the reload nonce after an external edit.
  createEffect(on(
    [() => props.relativePath, () => reloadNonce(props.taskId, props.relativePath)],
    async ([path]) => {
    const seq = ++loadSeq
    const targetTaskId = props.taskId
    const cached = getCachedContent(targetTaskId, path)
    const cachedOriginal = getCachedOriginal(targetTaskId, path)
    // The file shown changed on disk (an agent's edit): apply just the changed
    // span to the open document, keeping cursor, scroll, folds and undo.
    if (editorView && currentFileKey === cacheKey(targetTaskId, path) && cached !== undefined && cachedOriginal !== undefined) {
      setOriginalContent(cachedOriginal)
      const shown = editorView.state.doc.toString()
      if (shown !== cached) {
        editorView.dispatch({
          changes: minimalChange(shown, cached),
          // Undo must not revert the agent's edit.
          annotations: Transaction.addToHistory.of(false),
        })
      }
      currentContent = cached
      return
    }
    if (cached !== undefined && cachedOriginal !== undefined) {
      currentContent = cached
      setOriginalContent(cachedOriginal)
      try {
        const task = await ipc.getTask(targetTaskId)
        if (seq !== loadSeq) return
        await createEditor(cached, path, task?.worktreePath ?? '', seq)
      } catch {
        if (seq !== loadSeq) return
        await createEditor(cached, path, '', seq)
      }
      if (seq === loadSeq) setLoading(false)
      return
    }

    setLoading(true)
    try {
      const task = await ipc.getTask(targetTaskId)
      if (!task || seq !== loadSeq) return
      // Loading from disk — clear any stale editor state
      clearEditorStateCache(targetTaskId, path)
      const fullPath = editorFilePath(task.worktreePath, path)
      const text = await ipc.readTextFile(fullPath)
      if (seq !== loadSeq) return
      currentContent = text
      setOriginalContent(text)
      setCachedContent(targetTaskId, path, text)
      setCachedOriginal(targetTaskId, path, text)
      setTabDirty(targetTaskId, path, false)

      await createEditor(text, path, task.worktreePath, seq)
    } catch (e) {
      if (seq !== loadSeq) return
      currentContent = `Error loading file: ${e}`
      await createEditor(currentContent, path, '', seq)
    } finally {
      if (seq === loadSeq) setLoading(false)
    }
  }))

  // Cleanup — save state before destroying so it survives component remount
  onCleanup(() => {
    loadSeq++
    unsubLspReady?.()
    unsubLspReady = undefined
    snapshotCurrentEditor()
    if (currentFileUri) unregisterEditorView(currentFileUri)
    if (editorView) {
      editorView.destroy()
      editorView = undefined
    }
  })

  // React to go-to-line requests for the file already shown (no editor recreation).
  // Skip when editorView still belongs to the OLD file during an in-flight switch —
  // createEditor drains the pending after mounting the new view, which is the only
  // place preserveFocus can be honored correctly.
  createEffect(() => {
    const req = pendingGoToLine(props.taskId)
    void props.relativePath
    if (!req || !editorView) return
    if (currentFileKey !== cacheKey(props.taskId, props.relativePath)) return
    drainPendingGoToLine()
  })

  // ── Context menu actions ───────────────────────────────────────────
  const handleCut = () => {
    if (!editorView) return
    const { from, to } = editorView.state.selection.main
    const sel = editorView.state.sliceDoc(from, to)
    if (sel) {
      void copyToClipboard(sel).catch(() => {})
      editorView.dispatch(editorView.state.replaceSelection(''))
    }
    setContextMenu(null)
    editorView.focus()
  }

  const handleCopy = () => {
    if (!editorView) return
    const { from, to } = editorView.state.selection.main
    const sel = editorView.state.sliceDoc(from, to)
    if (sel) void copyToClipboard(sel).catch(() => {})
    setContextMenu(null)
    editorView.focus()
  }

  const handlePaste = async () => {
    const view = editorView
    if (!view || view.state.readOnly) return
    setContextMenu(null)
    let text = ''
    try {
      text = await navigator.clipboard.readText()
    } catch {
      try {
        text = await ipc.readClipboard()
      } catch {
        return
      }
    }
    if (!text || view !== editorView || view.state.readOnly) return
    view.dispatch(view.state.replaceSelection(text))
    view.focus()
  }

  const handleSelectAll = () => {
    if (!editorView) return
    editorView.dispatch({ selection: { anchor: 0, head: editorView.state.doc.length } })
    setContextMenu(null)
    editorView.focus()
  }

  /** Restore cursor, re-focus editor, then run action on next frame */
  const runAtContextCursor = (_actionName: string, action: (view: EditorView) => boolean | void) => {
    setContextMenu(null)
    if (!editorView || contextMenuCursorPos == null) return
    const view = editorView
    const pos = contextMenuCursorPos
    view.dispatch({ selection: { anchor: pos } })
    view.focus()
    requestAnimationFrame(() => action(view))
  }

  const handleGoToDefinition = () => {
    runAtContextCursor('GoToDefinition', (view) => jumpToDefinition(view))
  }

  const handleFindReferences = () => {
    runAtContextCursor('FindReferences', (view) => inlineFindReferences(view))
  }

  const handleRenameSymbol = () => {
    runAtContextCursor('Rename', (view) => inlineRename(view))
  }

  const handleCopyPath = () => {
    void copyToClipboard(props.relativePath).catch(() => {})
    setContextMenu(null)
  }

  const handleFind = () => {
    if (editorView) openSearchPanel(editorView)
    setContextMenu(null)
  }

  const handleRevealInFinder = async () => {
    const task = await ipc.getTask(props.taskId)
    if (task) ipc.revealInFinder(editorFilePath(task.worktreePath, props.relativePath))
    setContextMenu(null)
  }

  const hasSelection = () => {
    if (!editorView) return false
    const { from, to } = editorView.state.selection.main
    return from !== to
  }

  // Listen for context menu event from CM dom handler
  onMount(() => {
    containerRef?.addEventListener('editor-context-menu', ((e: CustomEvent) => {
      if (editorView) {
        contextMenuCursorPos = editorView.state.selection.main.head
      }
      setContextMenu({ x: e.detail.x, y: e.detail.y })
    }) as EventListener)
  })

  return (
    <div ref={containerRef} class="code-editor-wrapper h-full overflow-hidden relative">
      <div ref={editorParentRef} class="h-full" style={{ display: loading() ? 'none' : 'block' }} />
      <Show when={loading()}>
        <div class="flex items-center justify-center h-full text-text-dim text-xs">
          Loading...
        </div>
      </Show>

      {/* Context menu */}
      <ContextMenu
        open={!!contextMenu()}
        onClose={() => setContextMenu(null)}
        pos={contextMenu() || undefined}
        minWidth="min-w-44"
        items={[
          { label: 'Go to Definition', shortcut: 'F12', action: handleGoToDefinition },
          { label: 'Find References', shortcut: 'Shift+F12', action: handleFindReferences },
          { label: 'Rename Symbol', shortcut: 'F2', action: handleRenameSymbol },
          { separator: true },
          { label: 'Cut', shortcut: '\u2318X', action: handleCut, disabled: !hasSelection() },
          { label: 'Copy', shortcut: '\u2318C', action: handleCopy, disabled: !hasSelection() },
          { label: 'Paste', shortcut: '\u2318V', action: handlePaste },
          { separator: true },
          { label: 'Select All', shortcut: '\u2318A', action: handleSelectAll },
          { separator: true },
          { label: 'Find', shortcut: '\u2318F', action: handleFind },
          { label: 'Find and Replace', shortcut: '\u2318H', action: handleFind },
          { separator: true },
          { label: 'Copy Relative Path', action: handleCopyPath },
          { label: 'Reveal in Finder', action: handleRevealInFinder },
        ]}
      />
    </div>
  )
}
