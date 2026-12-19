import { createStore, reconcile } from 'solid-js/store'
import { listen } from '@tauri-apps/api/event'
import * as ipc from '../lib/ipc'
import type { ScheduledWakeup, WakeupChangedEvent } from '../types'

const [wakeupsBySession, setWakeupsBySession] = createStore<Record<string, ScheduledWakeup | undefined>>({})

let initialized = false

/** Pending scheduled wakeup for a session, if any. */
export function pendingWakeupFor(sessionId: string): ScheduledWakeup | null {
  return wakeupsBySession[sessionId] ?? null
}

/** Load pending wakeups from SQLite and subscribe to live backend changes. */
export async function initWakeupListeners(): Promise<void> {
  if (initialized) return
  initialized = true
  await listen<WakeupChangedEvent>('wakeup-changed', (event) => {
    setWakeupsBySession(event.payload.sessionId, event.payload.wakeup ?? undefined)
  })
  try {
    const list = await ipc.listPendingWakeups()
    const next: Record<string, ScheduledWakeup> = {}
    for (const w of list) {
      if (!next[w.sessionId]) next[w.sessionId] = w
    }
    setWakeupsBySession(reconcile(next))
  } catch {
    // best effort on startup
  }
}

export async function scheduleContinueAfterReset(
  sessionId: string,
  fireAtMs: number,
  prompt: string,
  reason = 'Usage limit reset',
): Promise<ScheduledWakeup> {
  const wakeup = await ipc.scheduleSessionWakeup(sessionId, fireAtMs, prompt, reason)
  setWakeupsBySession(sessionId, wakeup)
  return wakeup
}

export async function cancelScheduledWakeup(sessionId: string): Promise<void> {
  await ipc.cancelSessionWakeups(sessionId)
  setWakeupsBySession(sessionId, undefined)
}

export function __setWakeupForTests(sessionId: string, wakeup: ScheduledWakeup | null): void {
  setWakeupsBySession(sessionId, wakeup ?? undefined)
}

export function __resetWakeupsForTests(): void {
  initialized = false
  setWakeupsBySession(reconcile({}))
}
