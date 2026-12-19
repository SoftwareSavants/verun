import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'

const ipc = vi.hoisted(() => ({
  forkSessionInTask: vi.fn(),
  forkSessionToNewTask: vi.fn(),
  getOutputLines: vi.fn(() => Promise.resolve([])),
}))
vi.mock('../lib/ipc', () => ipc)

import { forkInTask, forkToNewTask } from './fork'
import { setSessions } from './sessions'
import { setTasks } from './tasks'
import {
  sessionViewMode,
  setSessionViewMode,
  setClaudeDefaultViewMode,
  resetSessionViewModesForTest,
} from './sessionViewMode'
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
  ipc.forkSessionInTask.mockReset()
  ipc.forkSessionToNewTask.mockReset()
  ipc.getOutputLines.mockReset().mockResolvedValue([])
  resetSessionViewModesForTest()
  setClaudeDefaultViewMode('ui')
  setTasks([task])
  setSessions([makeSession({ id: 's1', taskId: 't1', agentType: 'claude', resumeSessionId: 'r1' })])
})

afterEach(() => {
  resetSessionViewModesForTest()
  setSessions([])
  setTasks([])
})

describe('fork store view-mode preservation', () => {
  test('forkInTask keeps a terminal session in terminal view even when default is ui', async () => {
    setSessionViewMode('s1', 'terminal')
    ipc.forkSessionInTask.mockResolvedValue(
      makeSession({ id: 's2', taskId: 't1', parentSessionId: 's1', resumeSessionId: 'r2' }),
    )

    await forkInTask('s1', null)

    expect(sessionViewMode('s2')).toBe('terminal')
  })

  test('forkInTask keeps a ui session in ui view even when default is terminal', async () => {
    setClaudeDefaultViewMode('terminal')
    setSessionViewMode('s1', 'ui')
    ipc.forkSessionInTask.mockResolvedValue(
      makeSession({ id: 's2', taskId: 't1', parentSessionId: 's1', resumeSessionId: 'r2' }),
    )

    await forkInTask('s1', null)

    expect(sessionViewMode('s2')).toBe('ui')
  })

  test('forkToNewTask keeps a terminal session in terminal view', async () => {
    setSessionViewMode('s1', 'terminal')
    const newTask: Task = { ...task, id: 't2', name: 'Task (fork)', branch: 'b2', parentTaskId: 't1' }
    const newSession = makeSession({ id: 's2', taskId: 't2', parentSessionId: 's1', resumeSessionId: 'r2' })
    ipc.forkSessionToNewTask.mockResolvedValue({ task: newTask, session: newSession })

    await forkToNewTask('s1', null, 'current')

    expect(sessionViewMode('s2')).toBe('terminal')
  })
})
