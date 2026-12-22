import { createStore } from 'solid-js/store'
import { listen } from '@tauri-apps/api/event'
import { sessionActivitySnapshot } from '../lib/ipc'
import { acceptActivity, type SessionActivity } from '../lib/sessionActivity'

export const [sessionActivity, setSessionActivity] = createStore<Record<string, SessionActivity>>({})

function accept(activity: SessionActivity) {
  const previous = sessionActivity[activity.sessionId]
  if (!acceptActivity(previous?.revision, activity.revision)) return
  setSessionActivity(activity.sessionId, activity)
}

export async function refreshSessionActivities() {
  try {
    for (const activity of await sessionActivitySnapshot()) accept(activity)
  } catch {
    // Best effort during focus refresh or tests without activity IPC mocked
  }
}

export async function initActivityListeners() {
  await listen<SessionActivity>('session-activity', event => accept(event.payload))
  await refreshSessionActivities()
}
