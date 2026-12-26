import { Component, onMount, onCleanup, createSignal, Show, type Accessor } from 'solid-js'
import { Terminal as XTerm } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { SearchAddon } from '@xterm/addon-search'
import { createWebLinksAddon, openWebLink } from '../lib/terminalWebLinks'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import { WebglAddon } from '@xterm/addon-webgl'
import { registerXterm, getXtermEntry, consumeInitialReplay, markSeqWritten, rejoinXterm, releaseXterm } from '../store/terminals'
import { registerActiveTerminalPaste } from '../store/voice'
import type { XtermEntry } from '../store/terminals'
import * as ipc from '../lib/ipc'
import { copyToClipboard } from '../lib/clipboard'
import { isMac, modPressed } from '../lib/platform'
import { getXtermTheme, getXtermFontConfig, subscribeXtermToAppearance } from '../lib/terminalTheme'
import { createFileLinkProvider } from '../lib/terminalFileLinks'
import { openTerminalFile } from '../lib/openTerminalFile'
import { terminalPasteText } from '../lib/terminalMode'
import { openUrl } from '@tauri-apps/plugin-opener'
import { ContextMenu, type ContextMenuItem } from './ContextMenu'
import {
  TerminalLinkPopover,
  showTerminalLinkPopover,
  closeTerminalLinkPopover,
  setHoveredTerminalLink,
  getHoveredTerminalLink,
  formatTerminalFileLabel,
  revealTerminalFileLink,
  type HoveredTerminalLink,
} from './TerminalLinkPopover'
import { Copy, ClipboardPaste, Search, CheckSquare, Trash2, ExternalLink, FileText, FolderOpen } from 'lucide-solid'
import { addToast } from '../store/ui'
import '@xterm/xterm/css/xterm.css'

/**
 * Shift+Enter → ESC+CR. This is the sequence Claude Code's `/terminal-setup`
 * configures in VS Code / iTerm2, and what agent TUIs read as "insert a
 * newline" rather than "submit". Inert in a plain shell (readline leaves
 * M-RET unbound), so it is safe to apply to every terminal.
 */
export const SHIFT_ENTER_SEQUENCE = '\x1b\r'

const isShiftEnter = (e: KeyboardEvent) =>
  e.key === 'Enter' && e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey

/** Capture-phase keydown on the container — fires before xterm's textarea gets it */
export function setupCaptureKeyHandler(container: HTMLElement, term: XTerm, terminalId: string, isStopped?: Accessor<boolean>, onToggleSearch?: () => void) {
  container.addEventListener('keydown', (e: KeyboardEvent) => {
    const mod = modPressed(e)
    const key = e.key.toLowerCase()
    const inInput = (e.target as HTMLElement).tagName === 'INPUT'

    if (mod && !e.shiftKey && !e.altKey && key === 'f') {
      e.preventDefault()
      e.stopImmediatePropagation()
      onToggleSearch?.()
      return
    }
    // Let standard text-editing shortcuts pass through to input elements
    if (inInput) return

    if (mod && !e.shiftKey && !e.altKey && key === 'c') {
      e.preventDefault()
      e.stopImmediatePropagation()
      const selection = term.getSelection()
      if (selection) void copyToClipboard(selection).catch(() => {})
      return
    }
    if (mod && !e.shiftKey && !e.altKey && key === 'a') { e.preventDefault(); term.selectAll(); return }
    if (mod && !e.shiftKey && !e.altKey && key === 'k') { e.preventDefault(); term.clear(); return }
    if (mod && e.key === 'ArrowUp') { e.preventDefault(); term.scrollToTop(); return }
    if (mod && e.key === 'ArrowDown') { e.preventDefault(); term.scrollToBottom(); return }
    // Block PTY writes when stopped
    if (isStopped?.()) return
    if (mod && !e.shiftKey && !e.altKey && key === 'v') {
      e.preventDefault()
      e.stopImmediatePropagation()
      // Images and Finder files paste as quoted paths (agents attach image
      // paths). Empty pastes still go through as an empty bracketed paste so
      // TUIs can fall back to reading the pasteboard themselves.
      ipc.readClipboardPaste().then(clip => term.paste(terminalPasteText(clip))).catch(() => {})
      return
    }
    if (isShiftEnter(e)) { e.preventDefault(); ipc.ptyWrite(terminalId, SHIFT_ENTER_SEQUENCE); return }
    if (mod && e.key === 'ArrowLeft') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x01'); return }
    if (mod && e.key === 'ArrowRight') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x05'); return }
    if (mod && e.key === 'Backspace') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x15'); return }
    if (e.altKey && e.key === 'ArrowLeft') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x1bb'); return }
    if (e.altKey && e.key === 'ArrowRight') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x1bf'); return }
    if (e.altKey && e.key === 'Backspace') { e.preventDefault(); ipc.ptyWrite(terminalId, '\x17'); return }
  }, true)

  // Capture-phase DOM paste handler (right-click Paste, Edit → Paste):
  // fast-path plain text synchronously with zero IPC; delegate files/images
  // and empty/URL pastes (browser-copied images) to Rust's native pasteboard.
  container.addEventListener('paste', (e: ClipboardEvent) => {
    const inInput = (e.target as HTMLElement | null)?.tagName === 'INPUT'
    if (inInput || isStopped?.()) return
    e.preventDefault()
    e.stopImmediatePropagation()
    const dt = e.clipboardData
    const items = dt?.items ? Array.from(dt.items) : []
    const hasFile = items.some(item => item.kind === 'file')
    const text = dt?.getData('text/plain') ?? ''
    const trimmed = text.trim()
    const isSingleUrl = trimmed.length > 0 && !/\s/.test(trimmed) && (trimmed.startsWith('http://') || trimmed.startsWith('https://'))
    if (!hasFile && trimmed.length > 0 && !isSingleUrl) {
      term.paste(text)
      return
    }
    ipc.readClipboardPaste().then(clip => term.paste(terminalPasteText(clip))).catch(() => {})
  }, true)
}

export function setupXtermPassthrough(term: XTerm) {
  term.attachCustomKeyEventHandler((e: KeyboardEvent) => {
    if (e.type !== 'keydown') return true
    // Handled by the capture handler (ESC+CR); stop xterm from also sending CR.
    if (isShiftEnter(e)) return false
    if (e.ctrlKey && (e.key === '`' || e.key === '~' || e.key === 'Tab')) return false
    if (e.ctrlKey && e.key >= '1' && e.key <= '9') return false
    if (modPressed(e)) return false
    if (e.altKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'Backspace')) return false
    return true
  })
}

function attachResizeObserver(container: HTMLElement, entry: XtermEntry, terminalId: string): () => void {
  let resizeTimer: ReturnType<typeof setTimeout> | undefined
  const observer = new ResizeObserver(() => {
    if (container.clientWidth < 10 || container.clientHeight < 10) return
    clearTimeout(resizeTimer)
    resizeTimer = setTimeout(() => {
      if (container.clientWidth < 10 || container.clientHeight < 10) return
      entry.fitAddon.fit()
      ipc.ptyResize(terminalId, entry.term.rows, entry.term.cols)
    }, 100)
  })
  observer.observe(container)
  return () => {
    clearTimeout(resizeTimer)
    observer.disconnect()
  }
}

function initialFit(container: HTMLElement, entry: XtermEntry, terminalId: string) {
  // Wait for the monospace web font to load before doing the first fit -
  // otherwise xterm measures cell metrics off the fallback font, comes up
  // with a tiny cols count, sends a bad ptyResize, and the TUI inside the
  // PTY (Claude Code) reflows its output to that narrow width. Subsequent
  // refits don't unwrap the already-rendered history.
  //
  // 250ms timeout fallback: don't block forever if the font promise stalls.
  const FONT_TIMEOUT_MS = 250
  const fontsReady: Promise<unknown> =
    typeof document !== 'undefined' && document.fonts?.ready
      ? Promise.race([document.fonts.ready, new Promise(r => setTimeout(r, FONT_TIMEOUT_MS))])
      : Promise.resolve()

  fontsReady
    .then(() => requestAnimationFrame(() => {
      if (container.clientWidth < 10 || container.clientHeight < 10) return
      entry.fitAddon.fit()
      ipc.ptyResize(terminalId, entry.term.rows, entry.term.cols)
      // Position the viewport at the latest content BEFORE refresh() paints,
      // so the first frame the user sees is already at the bottom. Doing it
      // after refresh produces a one-frame flash of the top of the scrollback.
      entry.term.scrollToBottom()
      entry.term.refresh(0, entry.term.rows - 1)
      const active = document.activeElement
      if (!active || active === document.body || container.contains(active)) {
        entry.term.focus()
      }
    }))
    .catch(() => {})
}

/**
 * Replace a terminal's WebGL renderer with a fresh instance. This is how a
 * terminal is repainted, never `clearTextureAtlas()`:
 *
 * - xterm's WebGL renderers share one glyph atlas per font and theme. Clearing
 *   it from one terminal rebuilds only that terminal's cells; every other
 *   renderer keeps cells pointing at glyphs that are gone, and draws them
 *   blank or garbled (backgrounds intact) until each row changes or a resize
 *   rebuilds it. `term.refresh()` does not help: it skips cells it thinks are
 *   unchanged.
 * - A fresh renderer rebuilds every cell, on a new WebGL context, against the
 *   atlas for the current font, theme and pixel ratio (a change of any of them
 *   picks another atlas). It also takes a new theme, which xterm v6's renderer
 *   only reads when it is created.
 */
function renewRenderer(entry: XtermEntry): void {
  if (!entry.webglFactory) return
  entry.webglAddon?.dispose()
  entry.webglAddon = entry.webglFactory()
}

/**
 * Repaint when a cached glyph may be stale: the window comes back (WebKit may
 * have dropped the WebGL context while it was hidden) or the display's pixel
 * ratio changes (window dragged to another screen). VS Code and Tabby wire the
 * same triggers.
 */
function attachRendererLifecycle(entry: XtermEntry): () => void {
  const onVisibility = () => { if (!document.hidden) renewRenderer(entry) }
  document.addEventListener('visibilitychange', onVisibility)

  const dprMql = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`)
  const onDpr = () => renewRenderer(entry)
  dprMql.addEventListener('change', onDpr)

  return () => {
    document.removeEventListener('visibilitychange', onVisibility)
    dprMql.removeEventListener('change', onDpr)
  }
}

interface Props {
  terminalId: string
  /** Reactive accessor — when true, keyboard input to the PTY is blocked (scrolling still works) */
  isStopped?: Accessor<boolean>
}

const SEARCH_DECORATIONS = {
  matchBorder: '#2d6e4f',
  matchOverviewRuler: '#2d6e4f',
  activeMatchBackground: '#2d6e4f',
  activeMatchBorder: '#3a8562',
  activeMatchColorOverviewRuler: '#3a8562',
}

export const ShellTerminal: Component<Props> = (props) => {
  let containerRef!: HTMLDivElement
  let terminalRef: HTMLDivElement | undefined
  let searchInputRef: HTMLInputElement | undefined
  let detachResizeObserver: (() => void) | undefined
  let searchAddonRef: SearchAddon | undefined
  let resultsDisposable: { dispose(): void } | undefined
  let unsubAppearance: (() => void) | undefined
  let unsubLifecycle: (() => void) | undefined

  const [showSearch, setShowSearch] = createSignal(false)
  const [searchQuery, setSearchQuery] = createSignal('')
  const [resultIndex, setResultIndex] = createSignal(-1)
  const [resultCount, setResultCount] = createSignal(0)

  const searchOpts = { decorations: SEARCH_DECORATIONS }

  const closeSearch = () => {
    setShowSearch(false)
    setSearchQuery('')
    setResultIndex(-1)
    setResultCount(0)
    searchAddonRef?.clearDecorations()
    getXtermEntry(props.terminalId)?.term.focus()
  }

  const toggleSearch = () => {
    if (!showSearch()) setShowSearch(true)
    requestAnimationFrame(() => {
      searchInputRef?.focus()
      searchInputRef?.select()
    })
  }

  const findNext = () => {
    const val = searchInputRef?.value
    if (val) searchAddonRef?.findNext(val, searchOpts)
  }

  const findPrev = () => {
    const val = searchInputRef?.value
    if (val) searchAddonRef?.findPrevious(val, searchOpts)
  }

  const handleSearchKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      closeSearch()
      // That is all this Escape is for. A dialog around the terminal (the login
      // dialog) and the page behind it close on Escape too, and must not hear it.
      e.stopPropagation()
    } else if (e.key === 'Enter') {
      if (e.shiftKey) findPrev()
      else findNext()
    }
  }

  const attachResultsListener = (addon: SearchAddon) => {
    resultsDisposable?.dispose()
    resultsDisposable = addon.onDidChangeResults((e) => {
      setResultIndex(e.resultIndex)
      setResultCount(e.resultCount)
    })
  }

  onMount(() => {
    if (!terminalRef) return

    const existing = getXtermEntry(props.terminalId)

    const attachVoicePaste = (el: HTMLElement, term: XTerm) => {
      let unregisterPaste: (() => void) | undefined
      const onTermFocusIn = () => {
        unregisterPaste?.()
        unregisterPaste = registerActiveTerminalPaste((text, autoSend) => {
          if (!props.isStopped?.()) {
            term.paste(text)
            if (autoSend) ipc.ptyWrite(props.terminalId, '\r')
          }
        })
      }
      const onTermFocusOut = () => {
        unregisterPaste?.()
        unregisterPaste = undefined
      }
      el.addEventListener('focusin', onTermFocusIn)
      el.addEventListener('focusout', onTermFocusOut)
      onCleanup(() => {
        el.removeEventListener('focusin', onTermFocusIn)
        el.removeEventListener('focusout', onTermFocusOut)
        unregisterPaste?.()
        unregisterPaste = undefined
      })
    }

    if (existing) {
      rejoinXterm(props.terminalId)
      const el = existing.term.element
      if (el) terminalRef.appendChild(el)
      attachVoicePaste(terminalRef, existing.term)
      searchAddonRef = existing.searchAddon
      if (searchAddonRef) attachResultsListener(searchAddonRef)
      setupCaptureKeyHandler(containerRef, existing.term, props.terminalId, props.isStopped, toggleSearch)
      // Don't re-fit on rejoin. The xterm and PTY were already correctly
      // sized when this terminal was first mounted; calling fitAddon.fit()
      // here measures the just-attached container before its flex layout
      // has settled, computes a tiny cols count, and emits a narrow
      // ptyResize. The TUI inside (Claude Code) reflows to that narrow
      // width, writes the narrow output into xterm's scrollback, and the
      // history stays wrapped forever. Let the ResizeObserver handle any
      // real size changes instead.
      // Hidden, it missed whatever happened to the shared glyph atlas meanwhile
      // (another terminal cleared it, or it grew and merged pages): its cells
      // may point at glyphs that are gone. A fresh renderer redraws them all.
      renewRenderer(existing)
      requestAnimationFrame(() => {
        existing.term.scrollToBottom()
        existing.term.focus()
      })
      detachResizeObserver = attachResizeObserver(terminalRef, existing, props.terminalId)
      unsubAppearance = subscribeXtermToAppearance(
        existing.term,
        () => {
          existing.fitAddon.fit()
          ipc.ptyResize(props.terminalId, existing.term.rows, existing.term.cols)
        },
        () => renewRenderer(existing),
      )
      unsubLifecycle = attachRendererLifecycle(existing)
      return
    }

    const fontCfg = getXtermFontConfig()
    // Renderer config: `customGlyphs` + `rescaleOverlappingGlyphs` combined
    // with the WebGL addon are known to leave stale glyphs after mid-session
    // content reflow (TUIs like Claude Code, vim, fzf trigger this). The
    // artifacts only clear on a window resize because that re-blits every
    // cell. VS Code hit the same bug and disables both flags by default.
    // Keep WebGL for performance, drop the fragile glyph flags.
    const term = new XTerm({
      theme: getXtermTheme(),
      fontFamily: fontCfg.fontFamily,
      fontSize: fontCfg.fontSize,
      lineHeight: 1.0,
      cursorBlink: fontCfg.cursorBlink,
      cursorStyle: 'block',
      cursorInactiveStyle: 'outline',
      scrollback: 10000,
      allowProposedApi: true,
      macOptionIsMeta: isMac,
      drawBoldTextInBrightColors: false,
    })

    const fitAddon = new FitAddon()
    const searchAddon = new SearchAddon()
    searchAddonRef = searchAddon
    attachResultsListener(searchAddon)
    term.loadAddon(fitAddon)
    term.loadAddon(searchAddon)
    const openLinkPopover = (state: Parameters<typeof showTerminalLinkPopover>[0]) => {
      // xterm invokes link `activate` during `mouseup`; defer past the paired
      // `click` event so Popover's backdrop `onClick` doesn't close it immediately.
      setTimeout(() => showTerminalLinkPopover(state), 0)
    }
    const onWebModClick = (e: MouseEvent, uri: string) => {
      openLinkPopover({
        terminalId: props.terminalId,
        kind: 'web',
        uri,
        x: e.clientX,
        y: e.clientY + 6,
      })
    }
    const webHooks = {
      hover: (_e: MouseEvent, uri: string) => setHoveredTerminalLink(props.terminalId, { kind: 'web', uri }),
      leave: () => setHoveredTerminalLink(props.terminalId, null),
      hasSelection: () => term.hasSelection(),
    }
    term.options.linkHandler = {
      activate: (e, uri) => openWebLink(e, uri, onWebModClick, webHooks.hasSelection),
      hover: webHooks.hover,
      leave: webHooks.leave,
    }
    term.loadAddon(createWebLinksAddon(onWebModClick, webHooks))
    term.registerLinkProvider(createFileLinkProvider(
      term,
      link => { void openTerminalFile(props.terminalId, link) },
      async link => { await ipc.resolveTerminalFile(props.terminalId, link.path); return true },
      {
        onModClick: (e, link) => {
          openLinkPopover({
            terminalId: props.terminalId,
            kind: 'file',
            link,
            x: e.clientX,
            y: e.clientY + 6,
          })
        },
        onHover: (link) => setHoveredTerminalLink(props.terminalId, { kind: 'file', link }),
        onLeave: () => setHoveredTerminalLink(props.terminalId, null),
      },
    ))
    const unicode11 = new Unicode11Addon()
    term.loadAddon(unicode11)
    term.unicode.activeVersion = '11'
    setupXtermPassthrough(term)
    setupCaptureKeyHandler(containerRef, term, props.terminalId, props.isStopped, toggleSearch)
    term.onData((data) => {
      if (props.isStopped?.()) return
      ipc.ptyWrite(props.terminalId, data)
    })

    term.open(terminalRef)
    attachVoicePaste(terminalRef, term)

    // Replay any buffered scrollback BEFORE registering xterm. registerXterm
    // subscribes from this replay checkpoint, catching up output produced
    // since the snapshot without replaying it twice.
    const replay = consumeInitialReplay(props.terminalId)
    if (replay) {
      term.write(replay.data)
      markSeqWritten(props.terminalId, replay.seq)
    }
    // Factored so the appearance subscriber can re-create a fresh WebGL
    // renderer instance when the theme flips. xterm v6's WebglRenderer caches
    // its texture atlas + glyph state across `term.options.theme = ...`
    // assignments, so without a swap, running terminals keep painting the
    // colors they were started with.
    const makeWebgl = (): WebglAddon | undefined => {
      try {
        const webgl = new WebglAddon()
        // VS Code pattern: dispose on context loss so xterm falls back to the
        // DOM renderer instead of leaving a dead GL context behind. Critical
        // on macOS WebKit (Tauri) where the OS occasionally drops contexts on
        // sleep / Mission Control / display switches.
        webgl.onContextLoss(() => webgl.dispose())
        term.loadAddon(webgl)
        return webgl
      } catch {
        // WebGL not available — xterm auto-falls back to the DOM renderer.
        return undefined
      }
    }
    const initialWebgl = makeWebgl()

    // The registry's entry is the one every later renderer swap updates.
    const entry = registerXterm(props.terminalId, term, fitAddon, searchAddon, initialWebgl, makeWebgl)
    initialFit(terminalRef, entry, props.terminalId)
    detachResizeObserver = attachResizeObserver(terminalRef, entry, props.terminalId)
    unsubAppearance = subscribeXtermToAppearance(
      term,
      () => {
        fitAddon.fit()
        ipc.ptyResize(props.terminalId, term.rows, term.cols)
      },
      () => renewRenderer(entry),
    )
    unsubLifecycle = attachRendererLifecycle(entry)
  })

  onCleanup(() => {
    // Hidden xterms stop parsing output; the store may dispose this one later
    // (LRU) and a remount redraws it from the Rust replay buffer.
    setHoveredTerminalLink(props.terminalId, null)
    releaseXterm(props.terminalId)
    detachResizeObserver?.()
    resultsDisposable?.dispose()
    unsubAppearance?.()
    unsubLifecycle?.()
  })

  const [contextMenu, setContextMenu] = createSignal<{ x: number; y: number; link: HoveredTerminalLink | null } | null>(null)
  const mod = isMac ? '⌘' : 'Ctrl+'

  const terminalMenuItems = (): ContextMenuItem[] => {
    const term = getXtermEntry(props.terminalId)?.term
    const selection = term?.getSelection() ?? ''
    const stopped = !!props.isStopped?.()
    const link = contextMenu()?.link ?? null
    const linkItems: ContextMenuItem[] = []
    if (link?.kind === 'web') {
      linkItems.push(
        {
          label: 'Open Link',
          icon: ExternalLink,
          action: () => { void openUrl(link.uri) },
        },
        {
          label: 'Copy Link',
          icon: Copy,
          action: () => {
            void copyToClipboard(link.uri).then(() => addToast('Link copied', 'info')).catch(() => {})
          },
        },
        { separator: true },
      )
    } else if (link?.kind === 'file') {
      const label = formatTerminalFileLabel(link.link)
      linkItems.push(
        {
          label: 'Open File',
          icon: FileText,
          action: () => { void openTerminalFile(props.terminalId, link.link) },
        },
        {
          label: 'Reveal in Finder',
          icon: FolderOpen,
          action: () => { void revealTerminalFileLink(props.terminalId, link.link) },
        },
        {
          label: 'Copy Path',
          icon: Copy,
          action: () => {
            void copyToClipboard(label).then(() => addToast('Path copied', 'info')).catch(() => {})
          },
        },
        { separator: true },
      )
    }
    return [
      ...linkItems,
      {
        label: 'Copy',
        icon: Copy,
        shortcut: `${mod}C`,
        disabled: !selection,
        action: () => {
          if (selection) void copyToClipboard(selection).catch(() => {})
          term?.focus()
        },
      },
      {
        label: 'Paste',
        icon: ClipboardPaste,
        shortcut: `${mod}V`,
        disabled: stopped || !term,
        action: () => {
          if (!term || stopped) return
          void ipc.readClipboardPaste()
            .then((clip) => term.paste(terminalPasteText(clip)))
            .catch(() => {})
          term.focus()
        },
      },
      { separator: true },
      {
        label: 'Find…',
        icon: Search,
        shortcut: `${mod}F`,
        action: () => toggleSearch(),
      },
      {
        label: 'Select All',
        icon: CheckSquare,
        disabled: !term,
        action: () => {
          term?.selectAll()
          term?.focus()
        },
      },
      {
        label: 'Clear',
        icon: Trash2,
        disabled: stopped || !term,
        action: () => {
          term?.clear()
          term?.focus()
        },
      },
    ]
  }

  return (
    <div ref={containerRef} class="w-full h-full relative">
      <Show when={showSearch()}>
        <div class="absolute top-2 right-3 z-20 flex items-center gap-1 bg-surface-2 border border-border rounded-lg px-2 py-1 shadow-lg">
          <input
            ref={searchInputRef}
            class="bg-transparent text-sm text-text-primary outline-none w-52 placeholder-text-dim"
            placeholder="Find in terminal..."
            value={searchQuery()}
            onKeyDown={handleSearchKeyDown}
            onInput={(e) => {
              const val = e.currentTarget.value
              setSearchQuery(val)
              if (val) searchAddonRef?.findPrevious(val, searchOpts)
              else { searchAddonRef?.clearDecorations(); setResultIndex(-1); setResultCount(0) }
            }}
          />
          <span class="text-[11px] text-text-dim whitespace-nowrap w-16 text-right">
            {searchQuery() ? (resultCount() === 0 ? 'No results' : `${resultIndex() + 1} of ${resultCount()}`) : '\u00A0'}
          </span>
          <button
            class="p-0.5 text-text-dim hover:text-text-muted transition-colors disabled:opacity-30"
            onClick={findPrev}
            disabled={resultCount() === 0}
            title="Previous (Shift+Enter)"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m18 15-6-6-6 6"/></svg>
          </button>
          <button
            class="p-0.5 text-text-dim hover:text-text-muted transition-colors disabled:opacity-30"
            onClick={findNext}
            disabled={resultCount() === 0}
            title="Next (Enter)"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>
          </button>
          <button
            class="p-0.5 text-text-dim hover:text-text-muted transition-colors"
            onClick={closeSearch}
            title="Close (Esc)"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>
          </button>
        </div>
      </Show>
      <div
        ref={terminalRef}
        class="w-full h-full shell-terminal"
        style={{ "background-color": "var(--surface-0)", cursor: "default" }}
        onContextMenu={(e) => {
          e.preventDefault()
          closeTerminalLinkPopover(props.terminalId)
          setContextMenu({ x: e.clientX, y: e.clientY, link: getHoveredTerminalLink(props.terminalId) })
        }}
      />
      <TerminalLinkPopover terminalId={props.terminalId} />
      <ContextMenu
        open={!!contextMenu()}
        pos={contextMenu() ?? undefined}
        items={terminalMenuItems()}
        onClose={() => setContextMenu(null)}
        minWidth="min-w-44"
      />
    </div>
  )
}
