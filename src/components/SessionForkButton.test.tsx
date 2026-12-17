import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library'

const fork = vi.hoisted(() => ({
  forkInTask: vi.fn(),
  forkToNewTask: vi.fn(),
}))
vi.mock('../store/fork', () => fork)

import { SessionForkButton } from './SessionForkButton'
import { applySnapshot } from '../store/accounts'
import { setSessions } from '../store/sessions'
import { setTasks } from '../store/tasks'
import {
  setSessionViewMode,
  setClaudeDefaultViewMode,
  resetSessionViewModesForTest,
} from '../store/sessionViewMode'
import { makeAccount, makeSnapshot } from '../test/accountFixtures'
import { makeSession } from '../test/sessionFixtures'
import type { Task } from '../types'

const task: Task = {
  id: 't1',
  projectId: 'p1',
  name: 'Task',
  worktreePath: '/work/t1',
  branch: 'b1',
  createdAt: 0,
  mergeBaseSha: null,
  portOffset: 0,
  archived: false,
  archivedAt: null,
  lastCommitMessage: null,
  parentTaskId: null,
  agentType: 'claude',
}

beforeEach(() => {
  fork.forkInTask.mockReset().mockResolvedValue(makeSession({ id: 's2' }))
  fork.forkToNewTask.mockReset().mockResolvedValue({ task: { ...task, id: 't2' }, session: makeSession({ id: 's2', taskId: 't2' }) })
  resetSessionViewModesForTest()
  setClaudeDefaultViewMode('ui')
  setTasks([task])
  applySnapshot(makeSnapshot({
    accounts: [makeAccount({ id: 'a1', label: 'Acme' }), makeAccount({ id: 'a2', label: 'Beta' })],
  }))
})

afterEach(() => {
  cleanup()
  resetSessionViewModesForTest()
  setSessions([])
  setTasks([])
})

describe('SessionForkButton', () => {
  test('opens fork popover on an active terminal session and forks into same task or new task with picked account', async () => {
    const s = makeSession({ id: 's1', taskId: 't1', agentType: 'claude', accountId: 'a1', resumeSessionId: 'r1' })
    setSessions([s])
    setSessionViewMode('s1', 'terminal')

    render(() => <SessionForkButton session={s} active={true} />)

    fireEvent.click(screen.getByRole('button', { name: 'Fork session' }))
    fireEvent.click(screen.getByRole('radio', { name: 'Beta' }))
    fireEvent.click(screen.getByText('Fork in this task'))

    await waitFor(() => expect(fork.forkInTask).toHaveBeenCalledWith('s1', null, { accountId: 'a2' }))

    // Re-open and fork to a new task
    fireEvent.click(screen.getByRole('button', { name: 'Fork session' }))
    fireEvent.click(screen.getByText('Fork in new task'))

    await waitFor(() => expect(fork.forkToNewTask).toHaveBeenCalledWith('s1', null, 'current', undefined))
  })

  test('does not render in UI view or before the session has a resumeSessionId', () => {
    const fresh = makeSession({ id: 's1', taskId: 't1', agentType: 'claude', resumeSessionId: null })
    setSessions([fresh])
    setSessionViewMode('s1', 'terminal')
    const { container: c1 } = render(() => <SessionForkButton session={fresh} active={true} />)
    expect(c1.textContent).toBe('')
    cleanup()

    const uiSession = makeSession({ id: 's2', taskId: 't1', agentType: 'claude', resumeSessionId: 'r1' })
    setSessions([uiSession])
    setSessionViewMode('s2', 'ui')
    const { container: c2 } = render(() => <SessionForkButton session={uiSession} active={true} />)
    expect(c2.textContent).toBe('')
  })

  test('hides Fork in new task for non-worktree (existing directory) tasks', () => {
    setTasks([{ ...task, existingDirectory: true }])
    const s = makeSession({ id: 's1', taskId: 't1', agentType: 'claude', resumeSessionId: 'r1' })
    setSessions([s])
    setSessionViewMode('s1', 'terminal')

    render(() => <SessionForkButton session={s} active={true} />)
    fireEvent.click(screen.getByRole('button', { name: 'Fork session' }))
    expect(screen.getByText('Fork in this task')).toBeTruthy()
    expect(screen.queryByText('Fork in new task')).toBeNull()
  })
})
