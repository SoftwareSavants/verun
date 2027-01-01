import { describe, test, expect, beforeEach, vi } from 'vitest'
import { render, cleanup } from '@solidjs/testing-library'

// Issue #243 — Cmd+T (new session) didn't fire in detached task windows
// because TaskWindowShell never registered the handler. Layout.tsx had it
// for the main window but the detached shell did not. The model picker also
// needs to mount in the detached window so the request can actually surface.

const {
  openModelPickerMock,
  createSessionMock,
  setSelectedSessionIdForTaskMock,
  setMainViewMock,
  modelPickerRequestMock,
  addToastMock,
  sessionsForTaskMock,
} = vi.hoisted(() => ({
  openModelPickerMock: vi.fn(),
  createSessionMock: vi.fn(() => Promise.resolve({ id: 'new-session-id' })),
  setSelectedSessionIdForTaskMock: vi.fn(),
  setMainViewMock: vi.fn(),
  modelPickerRequestMock: vi.fn(() => null),
  addToastMock: vi.fn(),
  // The sessions of the task; `beforeEach` gives it one, on the added account a1.
  sessionsForTaskMock: vi.fn((): unknown[] => []),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
  emit: vi.fn(),
}))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    show: vi.fn(),
    close: vi.fn(),
    setTitle: vi.fn(),
  }),
}))

vi.mock('../lib/windowContext', () => ({
  useWindowContext: () => ({ taskId: 't-001', projectId: undefined, windowLabel: 'task-test', windowType: 'task' }),
}))

vi.mock('../lib/appInit', () => ({
  initListeners: vi.fn(() => Promise.resolve()),
  dismissSplash: vi.fn(),
  installContextMenu: vi.fn(),
  initQuitListener: vi.fn(),
  showQuitConfirm: () => false,
  closeQuitDialog: vi.fn(),
}))

vi.mock('../lib/theme', () => ({ initTheme: vi.fn() }))
vi.mock('../store/git', () => ({ refreshTaskGit: vi.fn() }))
vi.mock('../store/tasks', () => ({
  loadTasks: vi.fn(() => Promise.resolve()),
  taskById: () => ({ id: 't-001', agentType: 'claude', projectId: 'p-001' }),
}))
vi.mock('../store/projects', () => ({
  loadProjects: vi.fn(() => Promise.resolve()),
  projectById: () => undefined,
}))
vi.mock('../store/agents', () => ({ loadAgents: vi.fn(() => Promise.resolve()) }))
vi.mock('../store/accounts', () => ({ loadAccounts: vi.fn(() => Promise.resolve()) }))

vi.mock('../store/ui', () => ({
  showTaskBoard: () => false,
  showSettings: () => false,
  showArchived: () => false,
  selectedTaskId: () => 't-001',
  setSelectedTaskId: vi.fn(),
  setSelectedProjectId: vi.fn(),
  showTerminal: () => false,
  setShowTerminal: vi.fn(),
  toggleTerminal: vi.fn(),
  rightPanelTab: () => 'changes',
  setRightPanelTab: vi.fn(),
  setShowQuickOpen: vi.fn(),
  setFocusSearchRequest: vi.fn(),
  setSelectedSessionIdForTask: setSelectedSessionIdForTaskMock,
  addToast: addToastMock,
  openSettings: vi.fn(),
}))

vi.mock('../lib/platform', () => ({
  modPressed: (e: KeyboardEvent) => e.metaKey || e.ctrlKey,
}))

vi.mock('../store/terminals', () => ({
  spawnTerminal: vi.fn(),
  focusActiveTerminal: vi.fn(),
  terminalsForTask: () => [],
  activeTerminalId: () => null,
  setActiveTerminalForTask: vi.fn(),
  isStartCommandRunning: () => false,
  spawnStartCommand: vi.fn(),
  stopStartCommand: vi.fn(),
  hydrateTerminalsForTask: vi.fn(),
}))

vi.mock('../store/editorView', () => ({
  requestCloseTab: vi.fn(),
  reopenClosedTab: vi.fn(),
  nextTab: vi.fn(),
  prevTab: vi.fn(),
  activeTabPath: () => null,
  mainView: () => 'session',
  setMainView: setMainViewMock,
}))

vi.mock('../store/modelPicker', () => ({
  modelPickerRequest: modelPickerRequestMock,
  openModelPicker: openModelPickerMock,
  closeModelPicker: vi.fn(),
}))

vi.mock('../store/sessions', () => ({
  createSession: createSessionMock,
  sessionsForTask: sessionsForTaskMock,
}))

vi.mock('../store/taskContext', () => ({
  selectedSessionForTask: () => 's-1',
}))

vi.mock('../lib/ipc', () => ({
  getTask: vi.fn(() => Promise.resolve(null)),
  quitApp: vi.fn(),
  forceCloseTaskWindow: vi.fn(),
}))

vi.mock('../store/fileSync', () => ({
  activeConflict: () => ({ taskId: 't-001', relativePath: 'src/a.ts', diskContent: 'a', verunContent: 'b' }),
  dismissConflict: vi.fn(),
  resolveConflictDiscard: vi.fn(),
  resolveConflictOverwrite: vi.fn(),
}))

vi.mock('./TaskPanel', () => ({ TaskPanel: () => null }))
vi.mock('./NewTaskView', () => ({ NewTaskView: () => null }))
vi.mock('./ConfirmDialog', () => ({ ConfirmDialog: () => null }))
vi.mock('./ToastContainer', () => ({ ToastContainer: () => null }))
vi.mock('./SelectionMenu', () => ({ SelectionMenu: () => null }))
vi.mock('./ModelPicker', () => ({ ModelPicker: (props: { open: boolean }) => (
  <div data-testid="model-picker" data-open={String(props.open)} />
) }))
vi.mock('./FileConflictDialog', () => ({ FileConflictDialog: () => (
  <div data-testid="file-conflict-dialog" />
) }))

import { TaskWindowShell } from './TaskWindowShell'

describe('TaskWindowShell keyboard shortcuts (issue #243)', () => {
  beforeEach(() => {
    openModelPickerMock.mockClear()
    createSessionMock.mockClear()
    setSelectedSessionIdForTaskMock.mockClear()
    setMainViewMock.mockClear()
    addToastMock.mockClear()
    modelPickerRequestMock.mockReturnValue(null)
    sessionsForTaskMock.mockReturnValue([{ id: 's-1', agentType: 'claude', model: 'opus-4-5', accountId: 'a1' }])
    cleanup()
  })

  test('Cmd+T opens model picker for new session on the active task', async () => {
    render(() => <TaskWindowShell />)
    await Promise.resolve()

    const ev = new KeyboardEvent('keydown', { key: 't', metaKey: true, bubbles: true, cancelable: true })
    window.dispatchEvent(ev)

    expect(openModelPickerMock).toHaveBeenCalledTimes(1)
    const arg = openModelPickerMock.mock.calls[0][0]
    expect(arg.title).toBe('New session')
    expect(arg.defaultAgent).toBe('claude')
    // The picker lists the accounts of the task's project, its own first.
    expect(arg.projectId).toBe('p-001')
  })

  // Presses Cmd+T in the window of the task and returns what the picker was asked for.
  async function pressCmdT() {
    render(() => <TaskWindowShell />)
    await Promise.resolve()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 't', metaKey: true, bubbles: true, cancelable: true }))
    return openModelPickerMock.mock.calls[0][0]
  }

  // The picker marks "Current" on the group of the session it was opened from:
  // its account too, once the harness has accounts.
  test('Cmd+T tells the picker which account the current session runs on', async () => {
    const request = await pressCmdT()

    expect(request.defaultAgent).toBe('claude')
    expect(request.defaultModel).toBe('opus-4-5')
    expect(request.defaultAccountId).toBe('a1')
  })

  test('a current session on Default is the null account, not an unknown one', async () => {
    sessionsForTaskMock.mockReturnValue([{ id: 's-1', agentType: 'claude', model: null, accountId: null }])

    const request = await pressCmdT()

    expect(request.defaultAccountId).toBeNull()
  })

  test('a task without sessions names no account, and its own harness is the default', async () => {
    sessionsForTaskMock.mockReturnValue([])

    const request = await pressCmdT()

    expect(request.defaultAgent).toBe('claude')
    expect(request.defaultAccountId).toBeUndefined()
  })

  // Opens the picker with Cmd+T and returns what it was asked to do on a pick.
  async function openPicker() {
    return (await pressCmdT()).onPick as (agentType: string, model?: string, account?: unknown) => Promise<void>
  }

  test('a pick starts the session on the account picked, and shows it', async () => {
    const onPick = await openPicker()

    await onPick('codex', 'gpt-5', { kind: 'account', id: 'a1' })

    expect(createSessionMock).toHaveBeenCalledWith('t-001', 'codex', 'gpt-5', { kind: 'account', id: 'a1' })
    expect(setSelectedSessionIdForTaskMock).toHaveBeenCalledWith('t-001', 'new-session-id')
    expect(setMainViewMock).toHaveBeenCalledWith('t-001', 'session')
  })

  test('a pick without an account leaves it to the project', async () => {
    const onPick = await openPicker()

    await onPick('claude', 'opus-4-5')

    expect(createSessionMock).toHaveBeenCalledWith('t-001', 'claude', 'opus-4-5', undefined)
  })

  test('an account problem starting the session is shown as its toast', async () => {
    createSessionMock.mockRejectedValueOnce('ACCOUNT_ERROR:{"kind":"removed","accountId":"a1","label":"Acme","projects":[],"message":null}')
    const onPick = await openPicker()

    await onPick('claude', 'opus-4-5', { kind: 'account', id: 'a1' })

    expect(addToastMock).toHaveBeenCalledWith(
      'Acme was removed. Start a new session on another account.',
      'error',
      expect.objectContaining({ title: 'Account removed' }),
    )
    expect(setSelectedSessionIdForTaskMock).not.toHaveBeenCalled()
  })

  test('Cmd+Shift+T does NOT open model picker (it reopens closed tab)', async () => {
    render(() => <TaskWindowShell />)
    await Promise.resolve()

    const ev = new KeyboardEvent('keydown', { key: 't', metaKey: true, shiftKey: true, bubbles: true, cancelable: true })
    window.dispatchEvent(ev)

    expect(openModelPickerMock).not.toHaveBeenCalled()
  })

  test('renders ModelPicker component so the picker can surface in detached windows', async () => {
    const { findByTestId } = render(() => <TaskWindowShell />)
    await Promise.resolve()

    const picker = await findByTestId('model-picker')
    expect(picker).toBeTruthy()
  })

  // Save-time disk-divergence checks live in the detached window's editor
  // too, so the conflict dialog must mount here or saves fail silently.
  test('renders FileConflictDialog so save-time disk conflicts can be resolved', async () => {
    const { findByTestId } = render(() => <TaskWindowShell />)
    await Promise.resolve()

    const dialog = await findByTestId('file-conflict-dialog')
    expect(dialog).toBeTruthy()
  })
})
