import { batch, createSignal } from 'solid-js'
import { createStore, produce } from 'solid-js/store'
import { listen } from '@tauri-apps/api/event'
import * as ipc from '../lib/ipc'
import { notifyAccountError } from '../lib/accountErrors'
import type { TerminalInstance, PtyOutputEvent, PtyExitedEvent, PtySpawnResult } from '../types'
import type { Terminal as XTerm } from '@xterm/xterm'
import type { FitAddon } from '@xterm/addon-fit'
import type { SearchAddon } from '@xterm/addon-search'
import type { WebglAddon } from '@xterm/addon-webgl'
import { activeTerminalForTask, setActiveTerminalForTaskContext } from './taskContext'

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

const [terminals, setTerminals] = createStore<TerminalInstance[]>([])

// Tasks being deleted — suppress auto-spawn for these
const deletingTasks = new Set<string>()

// Terminal exit status: terminalId → exit code (undefined = still running, null = unknown)
const [terminalExitCodes, setTerminalExitCodes] = createSignal<Record<string, number | null>>({})

// Live error detection + bounded ANSI-stripped tail for start-command terminals.
const MAX_RECENT_OUTPUT = 8192
// eslint-disable-next-line no-control-regex
const ANSI_RE = /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])/g
const ERROR_LINE_RE =
  /\b(?:error:|err!|fatal:|failed to compile|syntaxerror|typeerror|referenceerror|rangeerror|uncaught |unhandled |panicked at|eaddrinuse|enoent|eacces|module not found|cannot find module|traceback \(most recent call last\)|segmentation fault|exited with code )\b|error\[/i

const recentOutputByTerminal = new Map<string, string>()
const [erroredTerminals, setErroredTerminals] = createSignal<ReadonlySet<string>>(new Set())

export function stripAnsi(raw: string): string {
  return raw.replace(ANSI_RE, '').replace(/\r/g, '')
}

export function terminalHasError(terminalId: string): boolean {
  return erroredTerminals().has(terminalId)
}

export function terminalRecentOutput(terminalId: string): string {
  return recentOutputByTerminal.get(terminalId) ?? ''
}

export function clearTerminalError(terminalId: string) {
  if (!erroredTerminals().has(terminalId)) return
  const next = new Set(erroredTerminals())
  next.delete(terminalId)
  setErroredTerminals(next)
}

function recordTerminalOutput(terminalId: string, rawData: string) {
  const term = terminals.find(t => t.id === terminalId)
  if (!term?.isStartCommand && !term?.hookType) return
  const clean = stripAnsi(rawData)
  if (!clean) return
  const prev = recentOutputByTerminal.get(terminalId) ?? ''
  const combined = prev + clean
  recentOutputByTerminal.set(
    terminalId,
    combined.length > MAX_RECENT_OUTPUT ? combined.slice(-MAX_RECENT_OUTPUT) : combined,
  )
  if (!erroredTerminals().has(terminalId) && ERROR_LINE_RE.test(clean)) {
    const next = new Set(erroredTerminals())
    next.add(terminalId)
    setErroredTerminals(next)
  }
}

function forgetTerminalOutput(terminalId: string) {
  recentOutputByTerminal.delete(terminalId)
  clearTerminalError(terminalId)
}

// Tasks that have completed hydration (fetched existing PTYs from Rust). Used by
// TerminalPanel to suppress auto-spawn until we know whether any PTYs already exist.
const [hydratedTaskIds, setHydratedTaskIds] = createSignal<Set<string>>(new Set())

export interface XtermEntry {
  term: XTerm
  fitAddon: FitAddon
  searchAddon?: SearchAddon
  /** Factory + handle for the WebGL renderer addon. Stored so the appearance
   *  subscriber can dispose-and-reload it when the theme flips — xterm v6's
   *  WebGL renderer caches its texture atlas + glyph state per renderer
   *  instance, and a fresh instance is the canonical way to make running
   *  terminals adopt new colors (setting `term.options.theme` updates the
   *  options but the visible canvas keeps the old palette). */
  webglFactory?: () => WebglAddon | undefined
  webglAddon?: WebglAddon
}
const xtermInstances = new Map<string, XtermEntry>()

// Highest replay/live byte offset already queued into each xterm.
const lastSeqWritten = new Map<string, number>()
// Terminals whose xterm has output on screen, for views that wait on the first frame.
const [showingOutput, setShowingOutput] = createSignal<ReadonlySet<string>>(new Set())

/** The terminal's xterm has output written to it: a replay, or live output.
 *  A view rejoining a live xterm has it at once, though no new output comes. */
export function terminalShowsOutput(terminalId: string): boolean {
  return showingOutput().has(terminalId)
}

function noteWritten(terminalId: string, seq: number) {
  const prev = lastSeqWritten.get(terminalId) ?? 0
  if (seq > prev) lastSeqWritten.set(terminalId, seq)
  if (seq > 0 && !showingOutput().has(terminalId)) setShowingOutput(new Set(showingOutput()).add(terminalId))
}

function forgetWritten(terminalId: string) {
  lastSeqWritten.delete(terminalId)
  if (!showingOutput().has(terminalId)) return
  const next = new Set(showingOutput())
  next.delete(terminalId)
  setShowingOutput(next)
}

export function resumeTerminalOutput(terminalId: string) {
  ipc.ptyListen(terminalId, lastSeqWritten.get(terminalId) ?? 0)
    .catch(err => console.error('Failed to subscribe to terminal output:', err))
}

// ---------------------------------------------------------------------------
// Accessors
// ---------------------------------------------------------------------------

export { terminals, terminalExitCodes }

export function terminalsForTask(taskId: string): TerminalInstance[] {
  return terminals.filter(t => t.taskId === taskId)
}

export function activeTerminalId(taskId: string): string | null {
  return activeTerminalForTask(taskId)
}

export function setActiveTerminalForTask(taskId: string, terminalId: string | null) {
  setActiveTerminalForTaskContext(taskId, terminalId)
}

// ---------------------------------------------------------------------------
// xterm instance registry
// ---------------------------------------------------------------------------

/** Consume any replay scrollback attached to this terminal. Called exactly once
 *  by ShellTerminal.onMount: returns the data to write into xterm and clears
 *  the store entry so a re-mount doesn't double-replay. */
export function consumeInitialReplay(terminalId: string): { data: string; seq: number } | null {
  const idx = terminals.findIndex(t => t.id === terminalId)
  if (idx < 0) return null
  const replay = terminals[idx].initialReplay
  if (!replay) return null
  setTerminals(idx, 'initialReplay', undefined)
  return replay
}

/** Record the highest seq already written to xterm for this terminal — live
 *  events with seq <= this are dropped as duplicates of the replay. */
export function markSeqWritten(terminalId: string, seq: number) {
  noteWritten(terminalId, seq)
}

export function registerXterm(
  terminalId: string,
  term: XTerm,
  fitAddon: FitAddon,
  searchAddon?: SearchAddon,
  webglAddon?: WebglAddon,
  webglFactory?: () => WebglAddon | undefined,
): XtermEntry {
  const entry: XtermEntry = { term, fitAddon, searchAddon, webglAddon, webglFactory }
  xtermInstances.set(terminalId, entry)
  rejoinXterm(terminalId)
  return entry
}

export function getXtermEntry(terminalId: string): XtermEntry | undefined {
  return xtermInstances.get(terminalId)
}

// ---------------------------------------------------------------------------
// xterm lifetime (issue #109)
// ---------------------------------------------------------------------------

/** Hidden (unmounted) xterms kept alive for instant re-show. Older ones are
 *  disposed and redraw from the Rust replay buffer when viewed again. */
export const MAX_LIVE_XTERMS = 6
// Ids whose ShellTerminal view is currently mounted. Never evicted.
const mountedXterms = new Set<string>()
// Least recently used first.
const xtermLru: string[] = []

function touchXterm(terminalId: string) {
  const i = xtermLru.indexOf(terminalId)
  if (i >= 0) xtermLru.splice(i, 1)
  xtermLru.push(terminalId)
}

function forgetXterm(terminalId: string) {
  mountedXterms.delete(terminalId)
  const i = xtermLru.indexOf(terminalId)
  if (i >= 0) xtermLru.splice(i, 1)
}

function evictXterms() {
  let live = xtermLru.filter(id => xtermInstances.has(id) && !mountedXterms.has(id)).length
  for (const id of [...xtermLru]) {
    if (live <= MAX_LIVE_XTERMS) break
    // Exited hook/start-command logs may have no native replay left to redraw from.
    if (mountedXterms.has(id) || keptAfterExit.has(id) || id in terminalExitCodes()) continue
    const entry = xtermInstances.get(id)
    if (!entry) continue
    entry.term.dispose()
    xtermInstances.delete(id)
    // Next view builds a fresh xterm that replays from the start of the buffer.
    forgetWritten(id)
    forgetXterm(id)
    live--
  }
}

/** A ShellTerminal view (re)mounted an existing xterm: resume its output. */
export function rejoinXterm(terminalId: string) {
  mountedXterms.add(terminalId)
  touchXterm(terminalId)
  resumeTerminalOutput(terminalId)
}

/** A ShellTerminal view unmounted: stop the Rust side streaming output into a
 *  hidden xterm (it catches up from the replay buffer on rejoin), then trim
 *  the pool of hidden xterms. */
export function releaseXterm(terminalId: string) {
  mountedXterms.delete(terminalId)
  if (!xtermInstances.has(terminalId)) return
  touchXterm(terminalId)
  ipc.ptyUnlisten(terminalId).catch(() => {})
  evictXterms()
}

// ---------------------------------------------------------------------------
// Focus & refit
// ---------------------------------------------------------------------------

/** Refit + refresh a terminal entry (e.g. after becoming visible) */
function refitEntry(entry: XtermEntry) {
  entry.fitAddon.fit()
  entry.term.refresh(0, entry.term.rows - 1)
}

export function focusActiveTerminal(taskId: string) {
  const tid = activeTerminalId(taskId)
  if (!tid) return
  const entry = xtermInstances.get(tid)
  if (!entry) return
  resumeTerminalOutput(tid)
  refitEntry(entry)
  entry.term.focus()
}

export function refitActiveTerminal(taskId: string) {
  const tid = activeTerminalId(taskId)
  if (!tid) return
  const entry = xtermInstances.get(tid)
  if (entry) {
    resumeTerminalOutput(tid)
    refitEntry(entry)
  }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/** Inject fake running start-command terminals for demo/screenshot mode. */
export function seedDemoStartCommands(taskIds: string[]) {
  setTerminals(produce(t => {
    for (const taskId of taskIds) {
      t.push({ id: `demo-pty-${taskId}`, taskId, name: 'Dev Server', isStartCommand: true })
    }
  }))
}

/**
 * Opens a terminal on the task. Resolves `null` when the project's accounts
 * stopped it (a secret the keychain won't give, an account that is gone): the
 * spawn runs on their env, so it fails with an account error. The user has been
 * shown the account toast with a way to fix it, and there is no terminal. Any
 * other error is thrown.
 */
export async function spawnTerminal(taskId: string, rows: number, cols: number, initialCommand?: string, isStartCommand?: boolean): Promise<TerminalInstance | null> {
  // `directCommand` controls how the shell is invoked (login vs. sh -c). For
  // start commands we pass both so Rust can label the handle correctly.
  let result: PtySpawnResult
  try {
    result = await ipc.ptySpawn(taskId, rows, cols, initialCommand, isStartCommand || undefined, isStartCommand || undefined)
  } catch (e) {
    if (notifyAccountError(e)) return null
    throw e
  }
  const name = isStartCommand ? 'Dev Server' : result.shellName
  const instance: TerminalInstance = { id: result.terminalId, taskId, name, isStartCommand }
  // Batch so the <For> in TerminalPanel mounts the new ShellTerminal with
  // activeId already pointing at it — otherwise xterm.js initializes inside
  // a display:none wrapper and never refits when the wrapper later flips visible.
  batch(() => {
    if (isStartCommand) {
      setTerminals(produce(t => t.unshift(instance)))
    } else {
      setTerminals(produce(t => t.push(instance)))
    }
    setActiveTerminalForTask(taskId, result.terminalId)
  })
  return instance
}

export const isTaskHydrated = (taskId: string) => hydratedTaskIds().has(taskId)

/** Fetch the Rust-side PTY snapshot for this task and reconcile the store:
 *  add PTYs that are new to this window (carrying a replay buffer so xterm can
 *  redraw scrollback on mount) and remove PTYs that no longer exist (e.g.
 *  closed in another window). Idempotent; safe to call on every task switch
 *  and whenever a sibling window closes. */
export async function hydrateTerminalsForTask(taskId: string): Promise<void> {
  let entries: Awaited<ReturnType<typeof ipc.ptyListForTask>> = []
  try {
    entries = await ipc.ptyListForTask(taskId)
  } catch (err) {
    console.error('hydrateTerminalsForTask failed:', err)
    // Bail out: without a snapshot we can't tell stale from live, so leaving
    // the store untouched is safer than pruning.
    setHydratedTaskIds(prev => {
      if (prev.has(taskId)) return prev
      const next = new Set(prev)
      next.add(taskId)
      return next
    })
    return
  }

  const backendIds = new Set(entries.map(e => e.terminalId))
  // Prune: terminals in our store for this task that the backend no longer
  // knows about (closed in another window, or backend process ended).
  // suppressAutoSpawn: re-hydration should never materialize a brand-new shell
  // just because every PTY we were tracking turned out to be gone — the live
  // entries below (or TerminalPanel's own gate) will handle that.
  const stale = terminals.filter(t => t.taskId === taskId && !backendIds.has(t.id))
  for (const t of stale) removeTerminal(t.id, { suppressAutoSpawn: true, closeNative: false })

  for (const e of entries) {
    if (terminals.find(t => t.id === e.terminalId)) continue
    const hookType = e.hookType === 'setup' || e.hookType === 'destroy' ? e.hookType : undefined
    const instance: TerminalInstance = {
      id: e.terminalId,
      taskId: e.taskId,
      name: e.name,
      isStartCommand: e.isStartCommand || undefined,
      hookType,
      initialReplay: e.bufferedOutput ? { data: e.bufferedOutput, seq: e.seq } : undefined,
    }
    if (e.isStartCommand || hookType) {
      setTerminals(produce(t => t.unshift(instance)))
      if (e.bufferedOutput) recordTerminalOutput(e.terminalId, e.bufferedOutput)
    } else {
      setTerminals(produce(t => t.push(instance)))
    }
    if (!activeTerminalForTask(taskId)) {
      setActiveTerminalForTask(taskId, e.terminalId)
    }
  }

  setHydratedTaskIds(prev => {
    if (prev.has(taskId)) return prev
    const next = new Set(prev)
    next.add(taskId)
    return next
  })
}

/** Check if a start command terminal exists for this task */
export function startCommandTerminalId(taskId: string): string | null {
  const t = terminals.find(t => t.taskId === taskId && t.isStartCommand)
  return t?.id ?? null
}

/** Whether a terminal has exited (exit code tracked) */
export function isTerminalStopped(terminalId: string): boolean {
  return terminalId in terminalExitCodes()
}

/** Whether the start command for a task is currently running (exists and not exited) */
export function isStartCommandRunning(taskId: string): boolean {
  const tid = startCommandTerminalId(taskId)
  return tid != null && !isTerminalStopped(tid)
}

/** Spawn the start command in a new terminal, removing any dead previous one first.
 *  Wraps the command so the shell exits when it finishes — this way pty-exited fires
 *  and the terminal correctly transitions to stopped state (e.g. on Ctrl+C or crash).
 *  Resolves `null` when the project's accounts stopped it, as `spawnTerminal` does. */
export async function spawnStartCommand(taskId: string, command: string): Promise<TerminalInstance | null> {
  // Remove any existing (stopped) start command terminal
  const existing = startCommandTerminalId(taskId)
  if (existing) {
    if (!isTerminalStopped(existing)) {
      // Still running — close it first
      await closeTerminal(existing)
    } else {
      removeTerminal(existing)
    }
  }
  return spawnTerminal(taskId, 24, 80, command, true)
}

/** Stop a running start command terminal (keeps it visible in stopped state) */
export async function stopStartCommand(taskId: string) {
  const tid = startCommandTerminalId(taskId)
  if (tid && !isTerminalStopped(tid)) {
    await ipc.ptyClose(tid)
    // Don't call removeTerminal — the pty-exited handler will mark it as stopped
  }
}

/** Register a hook terminal (PTY already spawned by backend via run_hook). Inserts at position 0. */
export function registerHookTerminal(taskId: string, terminalId: string, hookType: 'setup' | 'destroy') {
  // Remove any existing hook terminal of the same type for this task
  for (const old of terminals.filter(t => t.taskId === taskId && t.hookType === hookType && t.id !== terminalId)) {
    removeTerminal(old.id)
  }
  if (terminals.some(t => t.id === terminalId)) return
  const name = hookType === 'setup' ? 'Setup' : 'Destroy'
  const instance: TerminalInstance = { id: terminalId, taskId, name, hookType }
  setTerminals(produce(t => t.unshift(instance)))
  setActiveTerminalForTask(taskId, terminalId)
}

export async function closeTerminal(terminalId: string) {
  await ipc.ptyClose(terminalId)
  removeTerminal(terminalId, { closeNative: false })
}

function removeTerminal(terminalId: string, opts: { suppressAutoSpawn?: boolean; closeNative?: boolean } = {}) {
  forgetWritten(terminalId)
  const term = terminals.find(t => t.id === terminalId)
  if (term && opts.closeNative !== false) {
    ipc.ptyClose(terminalId).catch(err => console.error('Failed to release terminal:', err))
  }
  const taskId = term?.taskId
  const isSpecial = !!term?.hookType || !!term?.isStartCommand

  // Clean up exit code & error tail tracking
  setTerminalExitCodes(prev => { const next = { ...prev }; delete next[terminalId]; return next })
  forgetTerminalOutput(terminalId)

  setTerminals(prev => prev.filter(t => t.id !== terminalId))
  xtermInstances.get(terminalId)?.term.dispose()
  xtermInstances.delete(terminalId)
  forgetXterm(terminalId)

  if (taskId && activeTerminalId(taskId) === terminalId) {
    const remaining = terminals.filter(t => t.taskId === taskId && t.id !== terminalId)
    if (remaining.length > 0) {
      setActiveTerminalForTask(taskId, remaining[remaining.length - 1].id)
    } else if (!deletingTasks.has(taskId) && !isSpecial && !opts.suppressAutoSpawn) {
      spawnTerminal(taskId, 24, 80)
    }
  }
}

/** Clean up all terminals for a task being deleted */
export function closeTerminalsForTask(taskId: string) {
  deletingTasks.add(taskId)
  const ids = terminals.filter(t => t.taskId === taskId).map(t => t.id)
  for (const id of ids) {
    forgetWritten(id)
    forgetTerminalOutput(id)
    xtermInstances.get(id)?.term.dispose()
    xtermInstances.delete(id)
    forgetXterm(id)
  }
  setTerminals(prev => prev.filter(t => t.taskId !== taskId))
  setHydratedTaskIds(prev => {
    if (!prev.has(taskId)) return prev
    const next = new Set(prev)
    next.delete(taskId)
    return next
  })
  // deletingTasks cleanup delayed to let async pty-exited events arrive
  setTimeout(() => deletingTasks.delete(taskId), 2000)
}

// ---------------------------------------------------------------------------
// Terminals kept past their exit
// ---------------------------------------------------------------------------

// Ids of terminals whose xterm survives the exit of their process. A terminal
// that is not a task's (the account login dialog's is one) is disposed when its
// process ends: nothing shows it any more. A host that shows what the command
// printed after it ended opts out here, and disposes the xterm itself when done.
const keptAfterExit = new Set<string>()

/**
 * Keeps the xterm of `terminalId` when its process exits, until
 * `releaseKeptTerminal`. Call it once the id is known and before the terminal
 * is mounted: an exit that came earlier found no xterm to dispose.
 */
export function keepTerminalAfterExit(terminalId: string) {
  keptAfterExit.add(terminalId)
}

/**
 * Ends `keepTerminalAfterExit` and disposes the xterm, as the exit would have.
 * The PTY is the host's to close. Does nothing for a terminal that was not kept.
 */
export function releaseKeptTerminal(terminalId: string) {
  if (!keptAfterExit.delete(terminalId)) return
  removeTerminal(terminalId, { closeNative: false })
}

// ---------------------------------------------------------------------------
// Event listeners
// ---------------------------------------------------------------------------

export async function initTerminalListeners() {
  await listen<PtyOutputEvent>('pty-output', (event) => {
    const { terminalId, data, seq, sequence } = event.payload
    recordTerminalOutput(terminalId, data)
    const entry = xtermInstances.get(terminalId)
    if (!entry) return // Rust retains bounded replay until a viewer subscribes.
    const acknowledge = () => ipc.ptyAck(terminalId, sequence)
      .catch(err => console.error('Failed to acknowledge terminal output:', err))
    if (seq <= (lastSeqWritten.get(terminalId) ?? 0)) {
      void acknowledge()
      return
    }
    noteWritten(terminalId, seq)
    // write() enqueues data; only its callback means the parser consumed it.
    entry.term.write(data, () => { void acknowledge() })
  })

  await listen<{ terminalId: string; taskId: string; name: string; isStartCommand?: boolean }>('pty-spawned', (event) => {
    const { terminalId, taskId, name, isStartCommand } = event.payload
    if (terminals.some(t => t.id === terminalId)) return
    if (isStartCommand) {
      for (const old of terminals.filter(t => t.taskId === taskId && t.isStartCommand && t.id !== terminalId)) {
        removeTerminal(old.id, { suppressAutoSpawn: true, closeNative: false })
      }
    }
    const instance: TerminalInstance = {
      id: terminalId,
      taskId,
      name: name || (isStartCommand ? 'Dev Server' : 'shell'),
      isStartCommand: Boolean(isStartCommand),
    }
    if (isStartCommand) {
      setTerminals(produce(t => t.unshift(instance)))
    } else {
      setTerminals(produce(t => t.push(instance)))
    }
    if (!activeTerminalForTask(taskId)) {
      setActiveTerminalForTask(taskId, terminalId)
    }
  })

  await listen<{ terminalId: string; taskId: string }>('pty-closed', (event) => {
    const { terminalId } = event.payload
    if (!terminals.some(t => t.id === terminalId)) return
    removeTerminal(terminalId, { suppressAutoSpawn: true, closeNative: false })
  })

  await listen<PtyExitedEvent>('pty-exited', (event) => {
    const { terminalId, exitCode } = event.payload
    // Its host disposes it (see keepTerminalAfterExit).
    if (keptAfterExit.has(terminalId)) return
    const term = terminals.find(t => t.id === terminalId)
    // Keep hook and start command terminals alive after exit (read-only logs)
    if (term?.hookType || term?.isStartCommand) {
      setTerminalExitCodes(prev => ({ ...prev, [terminalId]: exitCode ?? null }))
      return
    }
    removeTerminal(terminalId)
  })
}
