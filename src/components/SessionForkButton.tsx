import { For, Show, createSignal, type Component } from 'solid-js'
import { Check, GitBranch, Loader2 } from 'lucide-solid'
import { clsx } from 'clsx'
import { accountChoicesFor, otherAccountChoices } from '../lib/accounts'
import { failureText } from '../lib/accountErrors'
import type { ForkTarget } from '../lib/ipc'
import { forkInTask, forkToNewTask } from '../store/fork'
import { sessionViewMode } from '../store/sessionViewMode'
import { taskById } from '../store/tasks'
import { addToast } from '../store/ui'
import type { Session } from '../types'
import { Popover } from './Popover'

/**
 * Compact fork control rendered on the active Claude terminal session tab
 * (where chat message hover toolbars aren't present). Opens a popover with
 * optional account picker, "Fork in this task", and "Fork in new task".
 */
export const SessionForkButton: Component<{
  session: Session
  active: boolean
}> = (props) => {
  const [open, setOpen] = createSignal(false)
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal<string | null>(null)
  const [picked, setPicked] = createSignal<string | null>(null)
  const [anchor, setAnchor] = createSignal<{ x: number; y: number } | null>(null)

  const visible = () =>
    props.session.agentType === 'claude'
    && sessionViewMode(props.session.id) === 'terminal'
    && !!props.session.resumeSessionId

  const canForkWorktree = () => {
    const task = taskById(props.session.taskId)
    return task?.isGit !== false && !task?.existingDirectory
  }

  const accountChoices = () => {
    const s = props.session
    if (s.agentType !== 'claude') return []
    const projectId = taskById(s.taskId)?.projectId
    const others = otherAccountChoices('claude', s.accountId, projectId)
    if (others.length === 0) return []
    const own = accountChoicesFor('claude', projectId).find(
      c => (c.selection.kind === 'account' ? c.selection.id : null) === s.accountId,
    )
    return [...(own ? [{ ...own, target: undefined as ForkTarget | undefined }] : []), ...others]
  }

  const ownKey = () => accountChoices()[0]?.key
  const target = () => accountChoices().find(c => c.key === picked())?.target

  const close = () => {
    setOpen(false)
    setError(null)
    setPicked(null)
  }

  const toggle = (e: MouseEvent) => {
    e.stopPropagation()
    if (open()) return close()
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect()
    setAnchor({ x: rect.left, y: rect.bottom + 4 })
    setOpen(true)
  }

  const handleForkInTask = async () => {
    setBusy(true)
    setError(null)
    try {
      await forkInTask(props.session.id, null, target())
      addToast('Forked in this task', 'success')
      close()
    } catch (e) {
      setError(failureText(e))
    } finally {
      setBusy(false)
    }
  }

  const handleForkToNewTask = async () => {
    setBusy(true)
    setError(null)
    try {
      await forkToNewTask(props.session.id, null, 'current', target())
      addToast('Forked to new task', 'success')
      close()
    } catch (e) {
      setError(failureText(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Show when={visible()}>
      <div
        class={clsx(
          'shrink-0 overflow-hidden transition-all duration-200 ease-out motion-reduce:transition-none',
          props.active
            ? 'max-w-6 opacity-100 ml-0 pointer-events-auto'
            : 'max-w-0 opacity-0 -ml-1.5 pointer-events-none',
        )}
        onClick={(e) => e.stopPropagation()}
      >
        <button
          class={clsx(
            'flex items-center justify-center w-4 h-4 rounded transition-colors disabled:opacity-50',
            open()
              ? 'bg-accent/20 text-accent'
              : 'text-text-dim hover:text-text-secondary hover:bg-surface-2',
          )}
          aria-label="Fork session"
          title="Fork session"
          disabled={busy()}
          onClick={toggle}
        >
          <Show when={busy()} fallback={<GitBranch size={10} />}>
            <Loader2 size={10} class="animate-spin" />
          </Show>
        </button>
        <Popover
          open={open()}
          onClose={close}
          pos={anchor() ?? undefined}
          class="py-1 min-w-44"
        >
          <Show when={accountChoices().length > 0}>
            <div
              role="radiogroup"
              aria-label="Account"
              class="px-1.5 pt-0.5 pb-1.5 mb-1 border-b-1 border-b-solid border-b-outline/8 flex flex-col gap-0.5"
            >
              <span class="px-1 pb-0.5 text-[10px] text-text-dim">Run the fork on</span>
              <For each={accountChoices()}>
                {(choice) => {
                  const checked = () => (picked() ?? ownKey()) === choice.key
                  return (
                    <button
                      role="radio"
                      aria-checked={checked()}
                      aria-label={choice.label}
                      class={clsx(
                        'w-full flex items-center gap-2 text-left px-1 py-0.5 rounded text-[11px]',
                        checked()
                          ? 'bg-surface-3 text-text-primary'
                          : 'text-text-secondary hover:bg-surface-3',
                      )}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setPicked(choice.target ? choice.key : null)}
                    >
                      <span
                        class="w-2 h-2 rounded-full shrink-0 ring-1 ring-outline/20"
                        style={{ background: choice.color ?? 'transparent' }}
                      />
                      <span class="flex-1 truncate">{choice.label}</span>
                      <Show when={checked()}>
                        <Check size={11} class="text-accent shrink-0" />
                      </Show>
                    </button>
                  )
                }}
              </For>
            </div>
          </Show>
          <button
            class="w-full flex items-center gap-2 text-left px-2.5 py-1 text-[11px] text-text-secondary hover:bg-surface-3 hover:text-text-primary disabled:opacity-35 disabled:pointer-events-none"
            disabled={busy()}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => void handleForkInTask()}
          >
            <span class="flex-1 truncate">Fork in this task</span>
          </button>
          <Show when={canForkWorktree()}>
            <button
              class="w-full flex items-center gap-2 text-left px-2.5 py-1 text-[11px] text-text-secondary hover:bg-surface-3 hover:text-text-primary disabled:opacity-35 disabled:pointer-events-none"
              disabled={busy()}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => void handleForkToNewTask()}
            >
              <span class="flex-1 truncate">Fork in new task</span>
            </button>
          </Show>
          <Show when={error()}>
            <div class="mt-1 px-2.5 py-1 text-[10px] text-status-error border-t-1 border-t-solid border-t-outline/8">
              {error()}
            </div>
          </Show>
        </Popover>
      </div>
    </Show>
  )
}
