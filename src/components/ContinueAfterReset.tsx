import { Show, createEffect, createSignal, onCleanup, type Component } from 'solid-js'
import { Clock, Loader2, X } from 'lucide-solid'
import { clsx } from 'clsx'
import { accountKey } from '../lib/accounts'
import { formatDurationShort } from '../lib/format'
import { usageLimitResetAtMs } from '../lib/usageLimit'
import { rateLimitFor, sessionById } from '../store/sessions'
import { addToast } from '../store/ui'
import {
  cancelScheduledWakeup,
  pendingWakeupFor,
  scheduleContinueAfterReset,
} from '../store/wakeups'

/** Resolve the target auto-continue timestamp (ms) for a session stuck on a usage limit. */
export function resetTimeForSession(
  sessionId: string,
  limitMessage: string,
  nowMs = Date.now(),
): number | null {
  const s = sessionById(sessionId)
  const rl = s ? rateLimitFor(accountKey(s.agentType, s.accountId)) : null
  return usageLimitResetAtMs(limitMessage, rl?.resetsAt ?? null, nowMs)
}

function formatResetTime(ts: number, nowMs: number): string {
  const sameDay = new Date(ts).toDateString() === new Date(nowMs).toDateString()
  try {
    return new Intl.DateTimeFormat(
      undefined,
      sameDay
        ? { hour: 'numeric', minute: '2-digit' }
        : { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' },
    ).format(new Date(ts))
  } catch {
    return new Date(ts).toLocaleTimeString()
  }
}

/**
 * Schedules Verun's persistent wakeup scheduler to resume the session once the
 * usage-limit window resets (with a 1-minute safety buffer).
 */
export const ContinueAfterReset: Component<{
  sessionId: string
  /** Usage-limit error message (used to parse the reset timestamp). */
  limitMessage: string
  /** Prompt to send once the limit resets (e.g. failed turn prompt or "continue"). */
  prompt: string
  variant?: 'inline' | 'floating'
}> = (props) => {
  const [scheduling, setScheduling] = createSignal(false)
  const [cancelling, setCancelling] = createSignal(false)
  const [now, setNow] = createSignal(Date.now())

  const scheduled = () => pendingWakeupFor(props.sessionId)
  const resetAtMs = () => resetTimeForSession(props.sessionId, props.limitMessage, now())

  // Keep the local countdown fresh only while a wakeup is actively scheduled.
  createEffect(() => {
    if (!scheduled()) return
    setNow(Date.now())
    const id = setInterval(() => setNow(Date.now()), 30_000)
    onCleanup(() => clearInterval(id))
  })

  const schedule = async () => {
    const fireAt = resetTimeForSession(props.sessionId, props.limitMessage, Date.now())
    if (fireAt == null) return
    setScheduling(true)
    try {
      await scheduleContinueAfterReset(props.sessionId, fireAt, props.prompt, 'Usage limit reset')
    } catch (e) {
      addToast(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setScheduling(false)
    }
  }

  const cancel = async () => {
    setCancelling(true)
    try {
      await cancelScheduledWakeup(props.sessionId)
    } catch (e) {
      addToast(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setCancelling(false)
    }
  }

  const countdownLabel = (fireAt: number) => {
    const remaining = fireAt - now()
    if (remaining <= 0) return 'now'
    if (remaining < 60_000) return 'in <1m'
    return `in ${formatDurationShort(remaining)}`
  }

  const floating = () => props.variant === 'floating'

  return (
    <Show
      when={scheduled()}
      fallback={
        <Show when={resetAtMs()}>
          {(ts) => (
            <button
              class={clsx(
                'flex items-center gap-1.5 font-medium transition-colors disabled:opacity-50 whitespace-nowrap',
                floating()
                  ? 'h-7 px-2.5 rounded-full bg-surface-2 ring-1 ring-outline/10 shadow-lg text-[11px] text-text-secondary hover:text-text-primary hover:ring-outline/20'
                  : 'px-2.5 py-1 rounded-md text-[11px] bg-surface-2 text-text-secondary hover:bg-surface-3',
              )}
              disabled={scheduling()}
              aria-label="Continue after reset"
              title={`Automatically send "${props.prompt}" at ${formatResetTime(ts(), now())} (survives app restarts)`}
              onClick={() => void schedule()}
            >
              <Show when={scheduling()} fallback={<Clock size={11} class="text-text-dim shrink-0" />}>
                <Loader2 size={11} class="animate-spin shrink-0" />
              </Show>
              <span>Continue after reset</span>
              <span class="text-text-dim font-normal">· {formatResetTime(ts(), now())}</span>
            </button>
          )}
        </Show>
      }
    >
      {(wakeup) => (
        <div
          class={clsx(
            'flex items-center gap-1.5 font-medium whitespace-nowrap',
            floating()
              ? 'h-7 pl-2.5 pr-1.5 rounded-full bg-surface-2 ring-1 ring-accent/35 shadow-lg text-[11px] text-accent'
              : 'pl-2.5 pr-1 py-1 rounded-md text-[11px] bg-accent/12 text-accent ring-1 ring-accent/25',
          )}
          title={`Will automatically send "${wakeup().prompt}" at ${formatResetTime(wakeup().fireAt, now())}`}
        >
          <Clock size={11} class="shrink-0" />
          <span>
            Auto-continue at {formatResetTime(wakeup().fireAt, now())}
          </span>
          <span class="text-accent/70 font-normal">({countdownLabel(wakeup().fireAt)})</span>
          <button
            class="ml-0.5 p-0.5 rounded hover:bg-accent/20 text-accent/80 hover:text-accent transition-colors disabled:opacity-50"
            disabled={cancelling()}
            aria-label="Cancel scheduled continue"
            title="Cancel scheduled continue"
            onClick={() => void cancel()}
          >
            <Show when={cancelling()} fallback={<X size={11} />}>
              <Loader2 size={11} class="animate-spin" />
            </Show>
          </button>
        </div>
      )}
    </Show>
  )
}
