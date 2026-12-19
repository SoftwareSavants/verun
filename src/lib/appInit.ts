import { initActivityListeners } from '../store/activity'
import { initLastActive } from '../store/lastActive'
import { initKeepAwake } from '../store/keepAwake'
import { initSessionNotifications } from '../store/sessionNotifications'
import { initWakeupListeners } from '../store/wakeups'
import { createSignal } from 'solid-js'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { loadProjects, initProjectListeners } from '../store/projects'
import { agents, loadAgents, initAgentListeners } from '../store/agents'
import { loadAccounts, initAccountListeners } from '../store/accounts'
import { initSessionListeners, initSessionWindowFocusRefresh, syncSessionStatuses } from '../store/sessions'
import { initTerminalListeners } from '../store/terminals'
import { initGitListeners, initWindowFocusRefresh } from '../store/git'
import { initGitHubDebugListeners } from '../store/githubDebug'
import { initActionsListeners } from '../store/actions'
import { initOpenFilesRefresh } from '../store/fileSync'
import { initSetupListeners } from '../store/setup'
import { initResourceMonitor } from '../store/resource-monitor'
import { initProblemsListener } from '../store/problems'
import { initVoice } from '../store/voice'
import {
  defaultGlobalContextMenuDeps,
  resolveGlobalContextMenu,
  type GlobalContextMenuState,
} from './globalContextMenu'
import { loadTasks, taskById } from '../store/tasks'
import { loadSessions } from '../store/sessions'
import { refreshTaskGit } from '../store/git'
import { addToast, setSelectedTaskId, setSelectedProjectId, setPendingSessionNav, openSettings, OPEN_SETTINGS_EVENT } from '../store/ui'
import { onNotificationClicked } from '@choochmeque/tauri-plugin-notifications-api'
import { clearDeliveredNotifications } from './notifications'
import { handleNotificationClick } from './notificationClick'
import { windowContext, isMainWindow } from './windowContext'
import * as ipc from './ipc'

/**
 * Re-capture the user's shell PATH on window focus, debounced to once per 30s
 * so normal alt-tab activity doesn't spawn a shell over and over. The Rust
 * side already does this on integrated-terminal idle; this covers the case
 * where the user installed something in an external terminal.
 */
function initEnvPathFocusRefresh() {
  let lastReloadAt = 0
  const DEBOUNCE_MS = 30_000
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible') return
    const now = Date.now()
    if (now - lastReloadAt < DEBOUNCE_MS) return
    lastReloadAt = now
    ipc.reloadEnvPath().catch(() => { /* best effort */ })
  })
}

/**
 * Brings this window to the front. Unminimize and show come first: setFocus
 * alone is unreliable on macOS when the window is minimized or behind another
 * app (`open_task_window` in ipc.rs does the same). Each call is tried on its
 * own and a refusal is logged, so one that fails does not keep the others from
 * running, and none of them can crash the caller.
 */
async function bringWindowForward() {
  const win = getCurrentWindow()
  for (const call of ['unminimize', 'show', 'setFocus'] as const) {
    try {
      await win[call]()
    } catch (e) {
      console.error(`Failed to ${call} the window:`, e)
    }
  }
}

/** Register all event listeners (parallel — these just register callbacks) */
export async function initListeners() {
  await Promise.all([
    initSessionListeners(),
    initActivityListeners(),
    initTerminalListeners(),
    initGitListeners(),
    initGitHubDebugListeners(),
    initActionsListeners(),
    initProjectListeners(),
    initSetupListeners(),
    initAgentListeners(),
    initAccountListeners(),
    initResourceMonitor(),
    initKeepAwake(),
    initLastActive(),
    initWakeupListeners(),
  ])
  initSessionNotifications()
  initWindowFocusRefresh()
  initSessionWindowFocusRefresh()
  initEnvPathFocusRefresh()
  initOpenFilesRefresh()
  // LSP diagnostics: each window has its own `problems` signal, so the
  // listener needs to register in detached task windows too — otherwise the
  // Problems panel stays empty there even with the LSP running. Function is
  // idempotent (initialized guard) so calling from both shells is safe.
  initProblemsListener()
  // Dictation: every window listens for its own takes. Idempotent; a failure
  // leaves dictation hidden and must not hold up the window.
  initVoice().catch(e => console.error('voice init:', e))
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') clearDeliveredNotifications()
  })

  // Navigate to task+session when a notification is clicked
  onNotificationClicked((data) => handleNotificationClick(data.id))

  // Debug-only: test navigation from devtools via Rust event
  listen<{ task_id: string; session_id: string }>('navigate-to-task', (event) => {
    const { task_id: taskId, session_id: sessionId } = event.payload
    const task = taskById(taskId)
    if (task) {
      setPendingSessionNav(sessionId, taskId)
      setSelectedProjectId(task.projectId)
      setSelectedTaskId(taskId)
    }
  })

  // Cross-window sync: reload when tasks change in another window.
  // Skip events from our own window — we already have the task from the IPC
  // response, and reloading would race with the async DB write queue (the
  // InsertTask may not be applied yet when listTasks runs, causing the new
  // task to vanish from the store until another refresh).
  listen<{ taskId: string; projectId: string; sourceWindow?: string }>('task-created', (event) => {
    if (event.payload.sourceWindow === windowContext.windowLabel) return
    loadTasks(event.payload.projectId)
    loadSessions(event.payload.taskId)
    refreshTaskGit(event.payload.taskId)
  })
  listen('task-removed', () => {
    ipc.listProjects().then(projects => {
      for (const p of projects) loadTasks(p.id)
    })
  })

  // Only the main window has a Settings page. A task window that needs it (an
  // account toast's "Log in") asks with this event; see `openSettings`.
  if (isMainWindow) {
    listen<{ section: string | null }>(OPEN_SETTINGS_EVENT, async (event) => {
      openSettings(event.payload.section ?? undefined)
      await bringWindowForward()
    })
  }
}

/** Load initial data from the database */
export async function loadInitialData() {
  await Promise.all([loadProjects(), syncSessionStatuses(), loadAgents(), loadAccounts()])
}

/** Dismiss the splash screen and reveal the app */
export function dismissSplash() {
  const splash = document.getElementById('splash')
  const root = document.getElementById('root')
  if (root) root.style.opacity = '1'
  if (splash) {
    splash.style.opacity = '0'
    splash.addEventListener('transitionend', () => splash.remove())
  }
}

/** Check that at least one agent CLI is installed (reuses agents loaded by loadInitialData). */
export async function checkCli() {
  try {
    const list = agents.length > 0 ? agents : await ipc.listAvailableAgents()
    if (list.length > 0 && !list.some(a => a.installed)) {
      addToast('No coding agent CLIs found. Install at least one (e.g. npm i -g @anthropic-ai/claude-code)', 'error')
    }
  } catch {
    // best effort
  }
}

/** Install custom context menu (links, file links, code blocks, inputs, selections) */
export function installContextMenu(
  setPos: (v: GlobalContextMenuState | null) => void,
): () => void {
  const deps = defaultGlobalContextMenuDeps()
  const onContextMenu = (e: MouseEvent) => {
    const target = e.target as HTMLElement | null
    if (!target || e.defaultPrevented) return
    if (
      target.closest('[data-context-menu]') ||
      target.closest('.cm-editor') ||
      target.closest('.code-editor-wrapper')
    ) {
      return
    }
    const menu = resolveGlobalContextMenu(e, deps)
    e.preventDefault()
    setPos(menu)
  }
  const onClick = () => setPos(null)
  document.addEventListener('contextmenu', onContextMenu)
  document.addEventListener('click', onClick)
  return () => {
    document.removeEventListener('contextmenu', onContextMenu)
    document.removeEventListener('click', onClick)
  }
}

// ---------------------------------------------------------------------------
// Quit confirmation — shared across all window types
// ---------------------------------------------------------------------------

const QUIT_DISMISS_MS = 8000

const [_showQuit, _setShowQuit] = createSignal(false)
let _quitTimer: ReturnType<typeof setTimeout> | undefined

export const showQuitConfirm = _showQuit

export function openQuitDialog() {
  _setShowQuit(true)
  clearTimeout(_quitTimer)
  _quitTimer = setTimeout(() => _setShowQuit(false), QUIT_DISMISS_MS)
}

export function closeQuitDialog() {
  _setShowQuit(false)
  clearTimeout(_quitTimer)
}

/** Listen for quit events — only shows the dialog if this window is focused */
export function initQuitListener() {
  listen('confirm-quit', () => {
    if (document.hasFocus()) openQuitDialog()
  })
}
