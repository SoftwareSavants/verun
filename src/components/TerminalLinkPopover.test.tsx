import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library'

const mocks = vi.hoisted(() => ({
  openUrl: vi.fn(() => Promise.resolve()),
  openTerminalFile: vi.fn(() => Promise.resolve()),
  resolveTerminalFile: vi.fn(),
  revealInFinder: vi.fn(() => Promise.resolve()),
  writeText: vi.fn(() => Promise.resolve()),
}))

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: mocks.openUrl }))
vi.mock('../lib/openTerminalFile', () => ({ openTerminalFile: mocks.openTerminalFile }))
vi.mock('../lib/ipc', () => ({
  resolveTerminalFile: mocks.resolveTerminalFile,
  revealInFinder: mocks.revealInFinder,
}))

import {
  TerminalLinkPopover,
  showTerminalLinkPopover,
  closeTerminalLinkPopover,
} from './TerminalLinkPopover'
import { setTasks } from '../store/tasks'
import type { Task } from '../types'

beforeEach(() => {
  vi.clearAllMocks()
  closeTerminalLinkPopover()
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText: mocks.writeText },
    configurable: true,
  })
  setTasks([{
    id: 't1',
    projectId: 'p1',
    name: 'Task',
    worktreePath: '/repo/wt',
    branch: 'b1',
    createdAt: 0,
    mergeBaseSha: null,
    portOffset: 0,
    archived: false,
    archivedAt: null,
    lastCommitMessage: null,
    parentTaskId: null,
    agentType: 'claude',
  } as Task])
})

afterEach(() => {
  closeTerminalLinkPopover()
  cleanup()
})

describe('TerminalLinkPopover', () => {
  test('opens web link popover at cursor with Open and Copy link actions', async () => {
    render(() => <TerminalLinkPopover terminalId="term-1" />)
    showTerminalLinkPopover({
      terminalId: 'term-1',
      kind: 'web',
      uri: 'https://example.com/docs',
      x: 150,
      y: 220,
    })

    expect(screen.getByText('https://example.com/docs')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /Open/ }))
    expect(mocks.openUrl).toHaveBeenCalledWith('https://example.com/docs')
    expect(screen.queryByText('https://example.com/docs')).toBeNull()

    // Re-open and copy
    showTerminalLinkPopover({
      terminalId: 'term-1',
      kind: 'web',
      uri: 'https://example.com/docs',
      x: 150,
      y: 220,
    })
    fireEvent.click(screen.getByRole('button', { name: /Copy link/ }))
    await waitFor(() => expect(mocks.writeText).toHaveBeenCalledWith('https://example.com/docs'))
    expect(screen.queryByText('https://example.com/docs')).toBeNull()
  })

  test('opens file link popover with Open file, Reveal in Finder, and Copy path actions', async () => {
    mocks.resolveTerminalFile.mockResolvedValue({ taskId: 't1', relativePath: 'src/app.ts' })
    const link = { path: 'src/app.ts', line: 42, column: 3, start: 0, end: 15 }

    render(() => <TerminalLinkPopover terminalId="term-1" />)
    showTerminalLinkPopover({
      terminalId: 'term-1',
      kind: 'file',
      link,
      x: 100,
      y: 120,
    })

    expect(screen.getByText('src/app.ts:42')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /Open file/ }))
    expect(mocks.openTerminalFile).toHaveBeenCalledWith('term-1', link)
    expect(screen.queryByText('src/app.ts:42')).toBeNull()

    // Re-open and reveal in Finder
    showTerminalLinkPopover({
      terminalId: 'term-1',
      kind: 'file',
      link,
      x: 100,
      y: 120,
    })
    fireEvent.click(screen.getByRole('button', { name: /Reveal in Finder/ }))
    await waitFor(() => expect(mocks.revealInFinder).toHaveBeenCalledWith('/repo/wt/src/app.ts'))

    // Re-open and copy path
    showTerminalLinkPopover({
      terminalId: 'term-1',
      kind: 'file',
      link,
      x: 100,
      y: 120,
    })
    fireEvent.click(screen.getByRole('button', { name: /Copy path/ }))
    await waitFor(() => expect(mocks.writeText).toHaveBeenCalledWith('src/app.ts:42'))
  })
})
