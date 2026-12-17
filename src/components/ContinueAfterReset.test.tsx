import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library'

const ipc = vi.hoisted(() => ({
  listPendingWakeups: vi.fn(),
  scheduleSessionWakeup: vi.fn(),
  cancelSessionWakeups: vi.fn(),
}))
vi.mock('../lib/ipc', () => ipc)

import { ContinueAfterReset } from './ContinueAfterReset'
import { RESET_BUFFER_MS } from '../lib/usageLimit'
import { setSessions, setRateLimitByAccount } from '../store/sessions'
import { __resetWakeupsForTests, __setWakeupForTests } from '../store/wakeups'
import type { ScheduledWakeup, Session } from '../types'

const session = {
  id: 's1',
  taskId: 't1',
  agentType: 'claude',
  accountId: 'a1',
  model: 'opus',
} as Session

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(Date.UTC(2026, 11, 17, 17, 40, 0))
  ipc.listPendingWakeups.mockReset().mockResolvedValue([])
  ipc.scheduleSessionWakeup.mockReset()
  ipc.cancelSessionWakeups.mockReset().mockResolvedValue(undefined)
  __resetWakeupsForTests()
  setSessions([session])
  setRateLimitByAccount('a1', undefined as never)
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

describe('ContinueAfterReset', () => {
  test('schedules a wakeup at the parsed reset time plus safety buffer and lets the user cancel it', async () => {
    const expectedFireAt = Date.UTC(2026, 11, 17, 21, 20, 0) + RESET_BUFFER_MS
    const created: ScheduledWakeup = {
      id: 'wakeup-1',
      sessionId: 's1',
      prompt: 'continue',
      reason: 'Usage limit reset',
      fireAt: expectedFireAt,
      createdAt: Date.now(),
      firedAt: null,
    }
    ipc.scheduleSessionWakeup.mockResolvedValue(created)

    render(() => (
      <ContinueAfterReset
        sessionId="s1"
        limitMessage="You've hit your 5-hour limit · resets 9:20pm (Africa/Nouakchott)"
        prompt="continue"
      />
    ))

    const btn = screen.getByRole('button', { name: 'Continue after reset' })
    fireEvent.click(btn)

    await waitFor(() =>
      expect(ipc.scheduleSessionWakeup).toHaveBeenCalledWith(
        's1',
        expectedFireAt,
        'continue',
        'Usage limit reset',
      ),
    )

    // Scheduled state displays countdown and cancel button
    expect(screen.getByText(/Auto-continue/)).toBeTruthy()
    expect(screen.getByText(/3h 41m/)).toBeTruthy()

    const cancelBtn = screen.getByRole('button', { name: 'Cancel scheduled continue' })
    fireEvent.click(cancelBtn)

    await waitFor(() => expect(ipc.cancelSessionWakeups).toHaveBeenCalledWith('s1'))
    expect(screen.getByRole('button', { name: 'Continue after reset' })).toBeTruthy()
  })

  test('renders nothing when no reset time can be determined and no wakeup is pending', () => {
    const { container } = render(() => (
      <ContinueAfterReset
        sessionId="s1"
        limitMessage="You've hit your limit"
        prompt="continue"
      />
    ))
    expect(container.textContent).toBe('')
  })

  test('still shows the scheduled indicator if a wakeup is already pending even without a parseable time', () => {
    __setWakeupForTests('s1', {
      id: 'wakeup-2',
      sessionId: 's1',
      prompt: 'continue',
      reason: 'Usage limit reset',
      fireAt: Date.now() + 90 * 60_000,
      createdAt: Date.now(),
      firedAt: null,
    })

    render(() => (
      <ContinueAfterReset
        sessionId="s1"
        limitMessage="You've hit your limit"
        prompt="continue"
      />
    ))
    expect(screen.getByText(/Auto-continue/)).toBeTruthy()
    expect(screen.getByText(/1h 30m/)).toBeTruthy()
    expect(screen.getByRole('button', { name: 'Cancel scheduled continue' })).toBeTruthy()
  })
})
