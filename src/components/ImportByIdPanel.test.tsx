import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library'

vi.mock('../lib/ipc', () => ({
  lookupSessionById: vi.fn(),
  importSessionById: vi.fn(),
  reopenSession: vi.fn(),
  openTaskWindow: vi.fn(),
}))
vi.mock('./SvgIcon', () => ({ default: () => <span data-testid="agent-icon" /> }))
vi.mock('../store/agents', () => ({
  agents: [
    { id: 'claude', name: 'Claude Code', installed: true, models: [] },
    { id: 'codex', name: 'Codex', installed: true, models: [] },
    { id: 'antigravity', name: 'Antigravity', installed: true, models: [] },
  ],
}))

import { ImportByIdPanel } from './ImportByIdPanel'
import * as ipc from '../lib/ipc'
import { setProjects } from '../store/projects'
import { setTasks } from '../store/tasks'
import { setSessions } from '../store/sessions'
import { selectedTaskId, setSelectedTaskId, selectedSessionId } from '../store/ui'
import { makeSession } from '../test/sessionFixtures'
import type { Project, Task } from '../types'

const project: Project = {
  id: 'p1', name: 'Verun', repoPath: '/repos/verun', baseBranch: 'main',
  setupHook: '', destroyHook: '', startCommand: '', autoStart: false,
  createdAt: 1, defaultAgentType: 'claude',
}
const task: Task = {
  id: 't1', projectId: 'p1', name: 'Auth flow', worktreePath: '/wt/t1',
  branch: 'auth-flow', createdAt: 1, mergeBaseSha: null, portOffset: 0,
  archived: false, archivedAt: null, lastCommitMessage: null,
  parentTaskId: null, agentType: 'claude',
}

beforeEach(() => {
  vi.clearAllMocks()
  setProjects([project])
  setTasks([])
  setSessions([])
  setSelectedTaskId(null)
})

afterEach(cleanup)

describe('<ImportByIdPanel />', () => {
  test('opens an existing Verun session directly (reopening it if closed)', async () => {
    const closed = makeSession({ id: 's-closed', taskId: 't1', name: 'Old chat', closedAt: 100 })
    vi.mocked(ipc.lookupSessionById).mockResolvedValue({ kind: 'verunSession', task, session: closed })
    vi.mocked(ipc.reopenSession).mockResolvedValue({ ...closed, status: 'idle', closedAt: null })
    const done = vi.fn()

    render(() => <ImportByIdPanel projectId="p1" onDone={done} />)
    const input = screen.getByRole('textbox', { name: 'Session or task ID' })
    fireEvent.input(input, { target: { value: 's-closed' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    const openBtn = await screen.findByRole('button', { name: /Open session/i })
    expect(screen.getByText('Already in Verun')).toBeTruthy()
    fireEvent.click(openBtn)

    await waitFor(() => expect(done).toHaveBeenCalledOnce())
    expect(ipc.reopenSession).toHaveBeenCalledWith('s-closed')
    expect(selectedTaskId()).toBe('t1')
    expect(selectedSessionId()).toBe('s-closed')
  })

  test('opens an existing Verun task directly', async () => {
    vi.mocked(ipc.lookupSessionById).mockResolvedValue({ kind: 'verunTask', task, sessionId: null })
    const done = vi.fn()

    render(() => <ImportByIdPanel projectId="p1" onDone={done} />)
    const input = screen.getByRole('textbox', { name: 'Session or task ID' })
    fireEvent.input(input, { target: { value: 't1' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    const openBtn = await screen.findByRole('button', { name: /Open task/i })
    fireEvent.click(openBtn)

    await waitFor(() => expect(done).toHaveBeenCalledOnce())
    expect(selectedTaskId()).toBe('t1')
  })

  test('detects an outside Claude session, suggests its matched project, and imports it', async () => {
    const importedTask: Task = { ...task, id: 't-new', name: 'Fix sidebar' }
    const importedSession = makeSession({ id: 's-new', taskId: 't-new', resumeSessionId: 'ext-123', name: 'Fix sidebar' })
    vi.mocked(ipc.lookupSessionById).mockResolvedValue({
      kind: 'outsideSession',
      session: { agentType: 'claude', resumeId: 'ext-123', title: 'Fix sidebar', updatedAt: 1000, sourceCwd: '/repos/verun', accountId: null },
      matchedProjectId: 'p1',
    })
    vi.mocked(ipc.importSessionById).mockResolvedValue({ task: importedTask, session: importedSession })
    const suggest = vi.fn()
    const done = vi.fn()

    render(() => <ImportByIdPanel projectId="p2" onSuggestProject={suggest} onDone={done} />)
    const input = screen.getByRole('textbox', { name: 'Session or task ID' })
    fireEvent.input(input, { target: { value: 'ext-123' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    const importBtn = await screen.findByRole('button', { name: /Import as task/i })
    expect(suggest).toHaveBeenCalledWith('p1')
    fireEvent.click(importBtn)

    await waitFor(() => expect(ipc.importSessionById).toHaveBeenCalledWith(expect.objectContaining({
      resumeId: 'ext-123',
      agentType: 'claude',
      title: 'Fix sidebar',
      projectId: 'p2',
      targetTaskId: null,
    })))
    expect(done).toHaveBeenCalledOnce()
  })

  test('allows direct resume import with any agent when ID is not found locally', async () => {
    const importedSession = makeSession({ id: 's-ag', taskId: 't1', agentType: 'antigravity', resumeSessionId: 'ag-999' })
    vi.mocked(ipc.lookupSessionById).mockResolvedValue({ kind: 'notFound' })
    vi.mocked(ipc.importSessionById).mockResolvedValue({ task, session: importedSession })
    const done = vi.fn()

    render(() => <ImportByIdPanel projectId="p1" targetTaskId="t1" onDone={done} />)
    const input = screen.getByRole('textbox', { name: 'Session or task ID' })
    fireEvent.input(input, { target: { value: 'ag-999' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    const agBtn = await screen.findByRole('button', { name: 'Antigravity' })
    fireEvent.click(agBtn)
    fireEvent.click(screen.getByRole('button', { name: /Import session/i }))

    await waitFor(() => expect(ipc.importSessionById).toHaveBeenCalledWith(expect.objectContaining({
      resumeId: 'ag-999',
      agentType: 'antigravity',
      targetTaskId: 't1',
      projectId: null,
    })))
    expect(done).toHaveBeenCalledOnce()
  })
})
