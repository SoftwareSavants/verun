import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library'

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))
vi.mock('../lib/ipc', () => ({
  listTasks: vi.fn(() => Promise.resolve([])),
  listSessions: vi.fn(() => Promise.resolve([])),
  getGitStatus: vi.fn(() => Promise.resolve({ files: [], stats: [], totalInsertions: 0, totalDeletions: 0 })),
  getBranchStatus: vi.fn(() => Promise.resolve([0, 0, 0])),
  getGitHubOverview: vi.fn(() => Promise.resolve(null)),
  openInFinder: vi.fn(),
  openTaskWindow: vi.fn(),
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
import { setTasks } from '../store/tasks'
import { setSessions, setPendingApprovals } from '../store/sessions'
import { resetGroupState, setProjectQuery } from '../store/projectGroups'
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
  setProjectQuery('')
  setSelectedTaskId(null)
  setShowArchived(false)
})

describe('<Sidebar /> UX improvements', () => {
  test('clicking a project header collapses and expands its tasks', () => {
    render(() => <Sidebar />)
    expect(screen.getByText('Fix oauth redirect')).toBeTruthy()

    fireEvent.click(screen.getByRole('button', { name: /Collapse Alpha/i }))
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

  test('Needs you items show their project name so tasks across projects are distinguishable', () => {
    setSessions([makeSession({ id: 's1', taskId: 't1', status: 'running' })])
    setPendingApprovals({
      s1: [{ requestId: 'r1', sessionId: 's1', toolName: 'Bash', toolInput: { command: 'rm -rf' } }],
    })
    render(() => <Sidebar />)

    const region = screen.getByRole('region', { name: 'Needs you' })
    expect(within(region).getByText('Fix oauth redirect')).toBeTruthy()
    expect(within(region).getByText('Alpha')).toBeTruthy()
  })
})
