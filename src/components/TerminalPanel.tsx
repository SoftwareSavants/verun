import { Component, For, Show, createSignal, createEffect, untrack } from 'solid-js'
import { Plus, X, Square, Loader2, Check, AlertCircle, RotateCcw, Sparkles } from 'lucide-solid'
import { clsx } from 'clsx'
import { terminalsForTask, activeTerminalId, setActiveTerminalForTask, spawnTerminal, closeTerminal, focusActiveTerminal, terminalExitCodes, isTerminalStopped, spawnStartCommand, isTaskHydrated, terminalHasError, terminalRecentOutput, clearTerminalError } from '../store/terminals'
import { isSetupRunning } from '../store/setup'
import { setChatPrefillRequest } from '../store/ui'
import { setMainView } from '../store/editorView'
import { ShellTerminal } from './ShellTerminal'
import * as ipc from '../lib/ipc'
import { notifyAccountError } from '../lib/accountErrors'

interface Props {
  taskId: string
  startCommand?: string
  autoStart?: boolean
}

export const TerminalPanel: Component<Props> = (props) => {
  const [spawning, setSpawning] = createSignal(false)

  const taskTerminals = () => terminalsForTask(props.taskId)
  const activeId = () => activeTerminalId(props.taskId)

  // Sort: setup hooks first, then start command, then other hooks, then regular shells
  const sortedTerminals = () => {
    const all = taskTerminals()
    const setup = all.filter(t => t.hookType === 'setup')
    const start = all.filter(t => t.isStartCommand)
    const otherHooks = all.filter(t => t.hookType && t.hookType !== 'setup')
    const regular = all.filter(t => !t.hookType && !t.isStartCommand)
    return [...setup, ...start, ...otherHooks, ...regular]
  }

  const handleNew = async () => {
    if (spawning()) return
    setSpawning(true)
    try {
      await spawnTerminal(props.taskId, 24, 80)
    } finally {
      setSpawning(false)
    }
  }

  const handleClose = async (terminalId: string, e: MouseEvent) => {
    e.stopPropagation()
    await closeTerminal(terminalId)
  }

  const handleStopHook = async (e: MouseEvent) => {
    e.stopPropagation()
    try {
      await ipc.stopHook(props.taskId)
    } catch (err) {
      console.error('Failed to stop hook:', err)
    }
  }

  const handleRerunHook = async (hookType: 'setup' | 'destroy', e: MouseEvent) => {
    e.stopPropagation()
    try {
      await ipc.runHook(props.taskId, hookType)
    } catch (err) {
      // A hook runs on the project's accounts: one that can't be read fails the
      // run with an account error, which gets its toast.
      if (!notifyAccountError(err)) console.error('Failed to re-run hook:', err)
    }
  }

  // Auto-spawn first terminal if none exist. Wait for hydration first so we
  // don't spawn a fresh shell on top of PTYs the Rust side already has running
  // (e.g. opened from another window or surviving a window reload).
  //
  // `spawning` is read untracked: it only keeps two spawns from overlapping.
  // Tracked, a spawn that ends without a terminal (the project's accounts
  // stopped it, with the toast already up) would flip it back to false, re-run
  // this and ask again, for ever. The effect follows the task's terminals,
  // hydration and setup; a failed try waits for the new-terminal button.
  createEffect(() => {
    if (!isTaskHydrated(props.taskId)) return
    if (taskTerminals().length > 0) return
    if (isSetupRunning(props.taskId)) return
    if (untrack(spawning)) return
    if (props.autoStart && props.startCommand) {
      setSpawning(true)
      spawnStartCommand(props.taskId, props.startCommand).finally(() => setSpawning(false))
    } else {
      handleNew()
    }
  })

  const handleFixTerminalError = (terminalId: string, name: string, e: MouseEvent) => {
    e.stopPropagation()
    const recent = terminalRecentOutput(terminalId).trim()
    const snippet = recent.length > 3500 ? recent.slice(-3500) : recent
    const prompt = snippet
      ? `The ${name} terminal reported an error. Please diagnose and fix it (you can also inspect live logs with \`verun_app_logs\`):\n\n\`\`\`\n${snippet}\n\`\`\``
      : `The ${name} terminal exited with an error. Please inspect \`verun_app_logs\` and fix it.`
    clearTerminalError(terminalId)
    setMainView(props.taskId, 'session')
    setChatPrefillRequest({ text: prompt, mode: 'append' })
  }

  return (
    <div class="flex flex-col h-full bg-surface-0">
      {/* Tab bar */}
      <div class="flex items-center px-2 py-1.5 gap-1 bg-surface-1 border-b border-border-subtle overflow-x-auto shrink-0">
        <For each={sortedTerminals()}>
          {(t) => {
            const isSpecial = () => !!t.hookType || !!t.isStartCommand
            const stopped = () => isTerminalStopped(t.id)
            const exitCode = () => terminalExitCodes()[t.id]
            const running = () => isSpecial() && !stopped()
            const success = () => isSpecial() && stopped() && exitCode() === 0
            const failed = () => isSpecial() && stopped() && exitCode() !== 0
            const liveError = () => isSpecial() && running() && terminalHasError(t.id)

            return (
              <div
                class={clsx(
                  'group flex items-center gap-1.5 px-2.5 py-0.5 rounded text-[11px] transition-none whitespace-nowrap cursor-pointer',
                  activeId() === t.id
                    ? 'bg-surface-3 text-text-secondary'
                    : 'text-text-dim hover:text-text-muted hover:bg-surface-2'
                )}
                onClick={() => {
                  setActiveTerminalForTask(props.taskId, t.id)
                  requestAnimationFrame(() => focusActiveTerminal(props.taskId))
                }}
              >
                {/* Status indicator for special terminals */}
                <Show when={isSpecial()}>
                  <Show when={running() && !liveError()}>
                    <Loader2 size={10} class="animate-spin text-accent shrink-0" />
                  </Show>
                  <Show when={liveError()}>
                    <AlertCircle size={10} class="text-status-warning shrink-0" />
                  </Show>
                  <Show when={success()}>
                    <Check size={10} class="text-emerald-400 shrink-0" />
                  </Show>
                  <Show when={failed()}>
                    <AlertCircle size={10} class="text-status-error shrink-0" />
                  </Show>
                </Show>

                <span>{t.name}</span>

                {/* Send error output to chat */}
                <Show when={t.isStartCommand && (failed() || liveError())}>
                  <button
                    class="ml-0.5 flex items-center gap-0.5 px-1 py-0.2 rounded text-[10px] text-status-warning hover:text-text-primary hover:bg-white/10 transition-colors"
                    onClick={(e) => handleFixTerminalError(t.id, t.name, e)}
                    title="Ask agent to diagnose and fix this error"
                  >
                    <Sparkles size={9} />
                    <span>Fix</span>
                  </button>
                </Show>

                {/* Actions for special terminals (hooks / start command) */}
                <Show when={isSpecial()}>
                  <Show when={running()}>
                    <button
                      class="ml-0.5 text-text-dim hover:text-status-error transition-colors"
                      onClick={t.hookType ? handleStopHook : (e: MouseEvent) => { e.stopPropagation(); ipc.ptyClose(t.id) }}
                      title={t.hookType ? 'Stop hook' : 'Stop'}
                    >
                      <Square size={9} />
                    </button>
                  </Show>
                  <Show when={stopped()}>
                    <Show when={t.hookType}>
                      <button
                        class="ml-0.5 opacity-0 group-hover:opacity-100 text-text-dim hover:text-text-muted transition-all"
                        onClick={(e) => handleRerunHook(t.hookType!, e)}
                        title="Re-run hook"
                      >
                        <RotateCcw size={9} />
                      </button>
                    </Show>
                    <button
                      class="ml-0.5 opacity-0 group-hover:opacity-100 text-text-dim hover:text-text-muted transition-all"
                      onClick={(e) => handleClose(t.id, e)}
                      title="Close"
                    >
                      <X size={10} />
                    </button>
                  </Show>
                </Show>

                {/* Regular terminal close button */}
                <Show when={!isSpecial()}>
                  <button
                    class="ml-0.5 opacity-0 group-hover:opacity-100 text-text-dim hover:text-text-muted transition-all"
                    onClick={(e) => handleClose(t.id, e)}
                    title="Close terminal"
                  >
                    <X size={10} />
                  </button>
                </Show>
              </div>
            )
          }}
        </For>
        <button
          class="flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] text-text-dim hover:text-text-muted hover:bg-surface-2 transition-colors disabled:opacity-40"
          onClick={handleNew}
          disabled={spawning()}
          title="New Terminal"
        >
          <Plus size={12} />
        </button>
      </div>

      {/* Terminal containers — all mounted, only active visible */}
      <div class="flex-1 overflow-hidden relative">
        <For each={taskTerminals()}>
          {(t) => {
            const isSpecial = !!t.hookType || !!t.isStartCommand
            const stopped = isSpecial ? () => isTerminalStopped(t.id) : undefined
            return (
              <div
                class="absolute inset-0"
                style={{ display: activeId() === t.id ? 'block' : 'none' }}
              >
                <ShellTerminal terminalId={t.id} isStopped={stopped} />
              </div>
            )
          }}
        </For>
        <Show when={taskTerminals().length === 0}>
          <div class="flex items-center justify-center h-full text-text-dim text-xs">
            No terminals open
          </div>
        </Show>
      </div>
    </div>
  )
}
