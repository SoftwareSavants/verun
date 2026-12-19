import { describe, test, expect, beforeEach, vi } from 'vitest'
import { render, waitFor } from '@solidjs/testing-library'

const startMock = vi.fn()
const pollMock = vi.fn()
const cancelMock = vi.fn()

vi.mock('../../lib/ipc', () => ({
  companionStartPairing: () => startMock(),
  companionPollPairing: (id: string) => pollMock(id),
  companionCancelPairing: (id: string) => cancelMock(id),
}))

vi.mock('../../store/ui', () => ({ addToast: vi.fn() }))

import { PairDialog } from './PairDialog'

const fakeQr = () => ({
  url: 'verun://pair?...',
  svg: '<svg></svg>',
  pairSessionId: 'session-1',
  expiresAt: Date.now() + 60_000,
})

const fakeDevice = () => ({
  id: 'phone-1',
  name: 'iPhone',
  platform: 'ios',
  pairedAt: Date.now(),
  lastSeenAt: null,
  pushToken: null,
  revokedAt: null,
})

describe('PairDialog poll-for-completion', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    startMock.mockReset().mockResolvedValue(fakeQr())
    pollMock.mockReset().mockResolvedValue(null)
    cancelMock.mockReset().mockResolvedValue(undefined)
  })

  test('once QR is shown, polls companion_poll_pairing on an interval', async () => {
    render(() => <PairDialog open={true} onClose={() => {}} />)
    await vi.waitFor(() => expect(startMock).toHaveBeenCalled())
    // Drain microtasks so the QR signal is set and the poll effect installs.
    await Promise.resolve()
    await Promise.resolve()
    pollMock.mockClear()
    vi.advanceTimersByTime(2000)
    await waitFor(() => expect(pollMock).toHaveBeenCalledWith('session-1'))
  })

  test('when poll returns a paired device, fires onPaired and onClose without restarting pairing', async () => {
    pollMock.mockResolvedValueOnce(fakeDevice())
    const onPaired = vi.fn()
    const { createSignal } = await import('solid-js')
    const [open, setOpen] = createSignal(true)
    const onClose = vi.fn(() => setOpen(false))
    render(() => (
      <PairDialog open={open()} onClose={onClose} onPaired={onPaired} />
    ))
    await vi.waitFor(() => expect(startMock).toHaveBeenCalledTimes(1))
    await Promise.resolve()
    await Promise.resolve()
    vi.advanceTimersByTime(2000)
    await waitFor(() => expect(onPaired).toHaveBeenCalled())
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    await Promise.resolve()
    await Promise.resolve()
    expect(startMock).toHaveBeenCalledTimes(1)
  })
})
