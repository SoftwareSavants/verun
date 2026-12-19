import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library'

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))
vi.mock('../lib/ipc', () => ({
  listTasks: vi.fn(() => Promise.resolve([])),
  listSessions: vi.fn(() => Promise.resolve([])),
  getProjectFavicons: vi.fn(() => Promise.resolve({})),
  getGitStatus: vi.fn(() => Promise.resolve({ files: [], stats: [], totalInsertions: 0, totalDeletions: 0 })),
  getBranchStatus: vi.fn(() => Promise.resolve([0, 0, 0])),
  getGitHubOverview: vi.fn(() => Promise.resolve(null)),
  openInFinder: vi.fn(),
  openTaskWindow: vi.fn(),
  renameTask: vi.fn(() => Promise.resolve()),
  watchWorktrees: vi.fn(() => Promise.resolve()),
}))
vi.mock('../store/worktreeWatch', () => ({ syncWatchedWorktrees: vi.fn() }))
vi.mock('../store/git', () => ({ refreshTaskGit: vi.fn(), taskGit: () => ({}) }))
vi.mock('../store/terminals', () => ({
  isStartCommandRunning: () => false,
  spawnStartCommand: vi.fn(),
  stopStartCommand: vi.fn(),
}))
vi.mock('../store/setup', () => ({ isSetupRunning: () => false }))
vi.mock('./KeepAwakeButton', () => ({ KeepAwakeButton: () => null }))
vi.mock('./StatusKey', () => ({ StatusKey: () => null }))
vi.mock('./SettingsPage', () => ({ selectSettingsSection: vi.fn() }))

import { Sidebar } from './Sidebar'
import { setProjects } from '../store/projects'
import { setTasks, updateTaskName } from '../store/tasks'
import { produce } from 'solid-js/store'
import * as ipc from '../lib/ipc'
import { setSessions, setPendingApprovals } from '../store/sessions'
import { resetGroupState, setProjectQuery } from '../store/projectGroups'
import { __resetProjectFaviconsForTests } from '../store/projectFavicons'
import { setSidebarView } from '../store/sidebarView'
import { selectedTaskId, setSelectedTaskId, showArchived, setShowArchived } from '../store/ui'
import type { Project, Task } from '../types'
import { makeSession } from '../test/sessionFixtures'

const makeProject = (id: string, name: string): Project => ({
  id,
  name,
  repoPath: `/repos/${id}`,
  baseBranch: 'main',
  setupHook: '',
  destroyHook: '',
  startCommand: '',
  autoStart: false,
  createdAt: 1000,
  defaultAgentType: 'claude',
})

const makeTask = (id: string, projectId: string, name: string, branch = 'main-branch'): Task => ({
  id,
  projectId,
  name,
  worktreePath: `/wt/${id}`,
  branch,
  createdAt: 1000,
  mergeBaseSha: null,
  portOffset: 0,
  archived: false,
  archivedAt: null,
  lastCommitMessage: null,
  parentTaskId: null,
  agentType: 'claude',
})

beforeEach(() => {
  vi.mocked(ipc.listTasks).mockResolvedValue([])
  localStorage.clear()
  resetGroupState()
  setSidebarView('projects')
  setShowArchived(false)
  setSelectedTaskId(null)
  setProjects([makeProject('p1', 'Alpha'), makeProject('p2', 'Beta')])
  setTasks([
    makeTask('t1', 'p1', 'Fix oauth redirect', 'oauth-fix'),
    makeTask('t2', 'p2', 'Dark mode polish', 'ui-polish'),
  ])
  setSessions([])
  setPendingApprovals({})
})

afterEach(() => {
  cleanup()
  setProjects([])
  setTasks([])
  setSessions([])
  setPendingApprovals({})
  vi.mocked(ipc.getProjectFavicons).mockResolvedValue({})
  __resetProjectFaviconsForTests()
  setProjectQuery('')
  setSelectedTaskId(null)
  setShowArchived(false)
})

describe('<Sidebar /> UX improvements', () => {
  test('clicking a project header collapses and expands its tasks', () => {
    render(() => <Sidebar />)
    expect(screen.getByText('Fix oauth redirect')).toBeTruthy()

    const headerBtn = screen.getByRole('button', { name: /Collapse Alpha/i })
    expect(within(headerBtn).queryByText('A')).toBeNull()
    expect(within(headerBtn).getByText('Alpha')).toBeTruthy()

    fireEvent.click(headerBtn)
    expect(screen.queryByText('Fix oauth redirect')).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: /Expand Alpha/i }))
    expect(screen.getByText('Fix oauth redirect')).toBeTruthy()
  })

  test('sidebar search matches tasks by name or branch as well as projects', () => {
    render(() => <Sidebar />)
    const search = screen.getByRole('textbox', { name: /Find|Search/i })

    fireEvent.input(search, { target: { value: 'oauth' } })
    const taskMatch = screen.getByText('Fix oauth redirect')
    expect(taskMatch).toBeTruthy()
    expect(screen.queryByText('Dark mode polish')).toBeNull()

    fireEvent.click(taskMatch)
    expect(selectedTaskId()).toBe('t1')
  })

  test('opening Archived from the footer keeps selectedTaskId so closing returns to the task', () => {
    setSelectedTaskId('t1')
    render(() => <Sidebar />)

    fireEvent.click(screen.getByTitle('Archived'))
    expect(showArchived()).toBe(true)
    expect(selectedTaskId()).toBe('t1')
  })

  test('attention tasks are ranked above other tasks in their project with distinct styling instead of a separate Needs you section', () => {
    setTasks([
      makeTask('t1', 'p1', 'Normal first task', 'normal-first'),
      makeTask('t3', 'p1', 'Blocked approval task', 'blocked-approval'),
      makeTask('t2', 'p2', 'Dark mode polish', 'ui-polish'),
    ])
    setSessions([makeSession({ id: 's3', taskId: 't3', status: 'running' })])
    setPendingApprovals({
      s3: [{ requestId: 'r1', sessionId: 's3', toolName: 'Bash', toolInput: { command: 'rm -rf' } }],
    })
    render(() => <Sidebar />)

    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull()
    const rows = Array.from(document.querySelectorAll('[data-sidebar-task]')) as HTMLElement[]
    const p1Rows = rows.filter(el => el.dataset.sidebarTask === 't1' || el.dataset.sidebarTask === 't3')
    expect(p1Rows.map(el => el.dataset.sidebarTask)).toEqual(['t3', 't1'])
    expect(p1Rows[0].dataset.needsAttention).toBe('true')
    expect(within(p1Rows[0]).getByText('Needs input')).toBeTruthy()
    expect(p1Rows[1].dataset.needsAttention).toBeUndefined()
  })

  test('in recent view, attention tasks are ranked at the top of the list without a separate Needs you section', () => {
    setSidebarView('recent')
    const now = Date.now()
    setTasks([
      { ...makeTask('t1', 'p1', 'Fix oauth redirect', 'oauth-fix'), createdAt: now },
      { ...makeTask('t2', 'p2', 'Dark mode polish', 'ui-polish'), createdAt: now - 60_000 },
    ])
    setSessions([makeSession({ id: 's2', taskId: 't2', status: 'running' })])
    setPendingApprovals({
      s2: [{ requestId: 'r1', sessionId: 's2', toolName: 'Bash', toolInput: { command: 'ls' } }],
    })
    render(() => <Sidebar />)

    expect(screen.queryByRole('region', { name: 'Needs you' })).toBeNull()
    const list = screen.getByRole('list', { name: 'Recent tasks' })
    const rows = Array.from(list.querySelectorAll('[data-sidebar-task]')) as HTMLElement[]
    expect(rows.map(el => el.dataset.sidebarTask)).toEqual(['t2', 't1'])
    expect(rows[0].dataset.needsAttention).toBe('true')
    expect(within(rows[0]).getByText('Needs input')).toBeTruthy()
  })

  test('in recent view, renaming a task updates the sidebar label after unshift/loadTasks shifts store indices', async () => {
    setSidebarView('recent')
    const now = Date.now()
    const t1 = { ...makeTask('t1', 'p1', 'Single-shipment cancellation funnel count', 'oauth-fix'), createdAt: now }
    vi.mocked(ipc.listTasks).mockImplementation(async (pid: string) => (pid === 'p1' ? [t1] : []))
    setTasks([t1])
    render(() => <Sidebar />)
    expect(screen.getByText('Single-shipment cancellation funnel count')).toBeTruthy()

    // Simulate creating a new task (unshift shifts t1 from index 0 to index 1 in the store)
    setTasks(produce(list => list.unshift({ ...makeTask('t0', 'p1', 'Newer task', 'newer'), createdAt: now + 1000 })))
    updateTaskName('t1', 'Subscription Security')

    const row = document.querySelector('[data-sidebar-task="t1"]') as HTMLElement
    expect(row).toBeTruthy()
    expect(within(row).getByText('Subscription Security')).toBeTruthy()
    expect(screen.queryByText('Single-shipment cancellation funnel count')).toBeNull()
  })

  test('top + button opens dropdown with project and group options, without a standalone New group icon in the toolbar', () => {
    render(() => <Sidebar />)
    expect(screen.queryByRole('button', { name: 'New group' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Add project or group' }))
    expect(screen.getByText('Add existing project...')).toBeTruthy()
    fireEvent.click(screen.getByText('New group...'))
    expect(screen.getByRole('textbox', { name: 'Group name' })).toBeTruthy()
  })

  test('renders a project favicon when available and falls back to a folder icon otherwise', async () => {
    vi.mocked(ipc.getProjectFavicons).mockResolvedValue({
      '/repos/p1': 'data:image/svg+xml;base64,PHN2Zy8+',
    })
    render(() => <Sidebar />)
    const alphaHeader = screen.getByRole('button', { name: /Collapse Alpha/i })
    const betaHeader = screen.getByRole('button', { name: /Collapse Beta/i })
    await waitFor(() => {
      const img = alphaHeader.querySelector('img') as HTMLImageElement | null
      expect(img?.getAttribute('src')).toBe('data:image/svg+xml;base64,PHN2Zy8+')
    })
    expect(betaHeader.querySelector('img')).toBeNull()
  })
})
