import { Component, createSignal, onMount, onCleanup, Show } from 'solid-js'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { Loader2 } from 'lucide-solid'
import { ShellTerminal } from './ShellTerminal'
import * as ipc from '../lib/ipc'
import { notifyAccountError } from '../lib/accountErrors'
import { formatDroppedPathsForTerminal, takePendingTerminalPrompt } from '../lib/terminalMode'
import type { PtyExitedEvent } from '../types'
import { terminalShowsOutput } from '../store/terminals'
import { outputItems } from '../store/sessions'
import { pendingUsageLimit } from '../lib/usageLimit'
import { pendingWakeupFor } from '../store/wakeups'
import { ContinueOnAccount, continueChoices } from './ContinueOnAccount'
import { ContinueAfterReset, resetTimeForSession } from './ContinueAfterReset'

interface TauriDragDropPayload {
  paths: string[]
  position?: { x: number; y: number }
}

interface Props {
  sessionId: string
}

/**
 * Host a Claude Code TUI inside a real PTY. Opens `claude --resume <id>`
 * via the backend, receives a terminal id, and mounts a shared ShellTerminal
 * against it. If Claude exits (Ctrl+D / /exit / crash) we surface a reconnect
 * action so the user can respawn it without flipping the view-mode toggle.
 */
export const SessionTerminal: Component<Props> = (props) => {
  let root!: HTMLDivElement
  let disposed = false
  const [terminalId, setTerminalId] = createSignal<string | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  const [exited, setExited] = createSignal(false)

  async function openTerminal() {
    setError(null)
    setExited(false)
    setTerminalId(null)
    try {
      const res = await ipc.claudeTerminalOpen(props.sessionId, 24, 80, takePendingTerminalPrompt(props.sessionId))
      setTerminalId(res.terminalId)
    } catch (e) {
      // A signed-out or removed account gets a toast with a way to fix it. The
      // pane offers Reconnect, for trying again once the account works.
      if (notifyAccountError(e)) {
        setExited(true)
        return
      }
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  onMount(() => {
    void openTerminal()
  })

  let unlisten: UnlistenFn | undefined
  void listen<PtyExitedEvent>('pty-exited', (event) => {
    if (event.payload.terminalId === terminalId()) {
      setExited(true)
      setTerminalId(null)
    }
  }).then((fn) => {
    if (disposed) fn()
    else unlisten = fn
  })

  // Native drop events are scoped to their originating webview. Hidden
  // terminals must not consume them; convert physical coordinates to CSS
  // pixels at drop time so display scale and layout changes remain correct.
  let unlistenDrop: UnlistenFn | undefined
  void listen<TauriDragDropPayload>('tauri://drag-drop', (event) => {
    const tid = terminalId()
    const paths = event.payload.paths ?? []
    if (disposed || !tid || paths.length === 0 || !root?.getClientRects().length) return
    if (document.querySelector('[data-new-task-palette]')) return
    const position = event.payload.position
    if (position) {
      const scale = window.devicePixelRatio || 1
      const x = position.x / scale
      const y = position.y / scale
      const rect = root.getBoundingClientRect()
      if (x < rect.left || x >= rect.right || y < rect.top || y >= rect.bottom) return
    }
    ipc.ptyWrite(tid, formatDroppedPathsForTerminal(paths)).catch(() => {})
  }, { target: { kind: 'Webview', label: getCurrentWebview().label } }).then((fn) => {
    if (disposed) fn()
    else unlistenDrop = fn
  })

  onCleanup(() => {
    disposed = true
    unlisten?.()
    unlistenDrop?.()
    // Don't close the Claude PTY on unmount. The backend's `claude_terminal_open`
    // is idempotent per session (returns the existing handle when called again),
    // and ShellTerminal rejoins the existing xterm via the terminals registry —
    // so switching session tabs / toggling UI↔Terminal preserves the running
    // TUI instead of respawning `claude --resume` each time. Real cleanup
    // happens when the session itself is closed (`close_all_for_task`) or when
    // the PTY exits (`drop_if_stale`).
  })

  return (
    <div ref={root} class="w-full h-full flex flex-col bg-surface-0">
      <Show
        when={!error()}
        fallback={
          <div class="flex-1 flex items-center justify-center p-6 text-sm text-status-error">
            {error()}
          </div>
        }
      >
        <Show
          when={!exited()}
          fallback={
            <div class="flex-1 flex flex-col items-center justify-center gap-3 p-6 text-sm text-text-muted">
              <div>Claude Code exited.</div>
              <button
                class="px-3 py-1.5 text-xs font-medium rounded-md bg-accent/10 text-accent hover:bg-accent/20 transition-colors"
                onClick={() => void openTerminal()}
              >
                Reconnect
              </button>
            </div>
          }
        >
          <Show
            when={terminalId()}
            fallback={
              <div class="flex-1 flex items-center justify-center p-6 text-sm text-text-dim">
                Starting Claude Code...
              </div>
            }
          >
            {(id) => (
              <div class="flex-1 min-h-0 relative">
                <ShellTerminal terminalId={id()} />
                {/* Claude ran out of usage on this account: the terminal can't
                    offer a way out, so float one, styled like the side question pill. */}
                <Show when={(() => {
                  const limit = pendingUsageLimit(outputItems[props.sessionId] ?? [])
                  if (!limit) return null
                  const hasAction =
                    continueChoices(props.sessionId).length > 0
                    || resetTimeForSession(props.sessionId, limit) !== null
                    || pendingWakeupFor(props.sessionId) !== null
                  return hasAction ? limit : null
                })()}>
                  {(limit) => (
                    <div class="absolute top-3 right-4 z-10 flex items-center gap-1.5 flex-wrap justify-end animate-in" title={limit()}>
                      <span class="h-7 px-2.5 flex items-center rounded-full bg-surface-2 ring-1 ring-status-waiting/30 shadow-lg text-[11px] text-status-waiting whitespace-nowrap">Usage limit reached</span>
                      <ContinueOnAccount sessionId={props.sessionId} message="continue" variant="floating" />
                      <ContinueAfterReset sessionId={props.sessionId} limitMessage={limit()} prompt="continue" variant="floating" />
                    </div>
                  )}
                </Show>
                {/* Covers the gap between spawning the PTY and Claude's first
                    frame; a rejoined xterm already shows its output. */}
                <Show when={!terminalShowsOutput(id())}>
                  <div
                    data-testid="claude-terminal-loading"
                    class="absolute inset-0 grid place-items-center bg-surface-0 pointer-events-none transition-opacity duration-200"
                  >
                    <div class="flex items-center gap-2 text-text-dim text-sm">
                      <Loader2 size={14} class="animate-spin" />
                      <span>Starting Claude Code…</span>
                    </div>
                  </div>
                </Show>
              </div>
            )}
          </Show>
        </Show>
      </Show>
    </div>
  )
}
