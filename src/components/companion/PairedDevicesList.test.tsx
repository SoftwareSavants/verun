import { describe, test, expect, beforeEach, vi } from 'vitest'
import { render, fireEvent } from '@solidjs/testing-library'

const listMock = vi.fn()
const revokeMock = vi.fn()

vi.mock('../../lib/ipc', () => ({
  companionListDevices: () => listMock(),
  companionRevokeDevice: (id: string) => revokeMock(id),
}))

vi.mock('../../store/ui', () => ({
  addToast: vi.fn(),
}))

import { PairedDevicesList } from './PairedDevicesList'

const fixture = () => ({
  id: 'dev-1',
  name: 'iPhone 15',
  platform: 'ios',
  pairedAt: Date.now() - 60_000,
  lastSeenAt: null,
  pushToken: null,
  revokedAt: null,
})

describe('PairedDevicesList revoke flow', () => {
  beforeEach(() => {
    listMock.mockReset().mockResolvedValue([fixture()])
    revokeMock.mockReset().mockResolvedValue(undefined)
  })

  test('clicking the trash icon does NOT immediately call revoke; it asks for confirmation', async () => {
    const { findByTitle, getByText } = render(() => (
      <PairedDevicesList refreshToken={0} />
    ))
    const btn = await findByTitle('Revoke pairing')
    fireEvent.click(btn)
    // Confirmation prompt must show before any IPC call.
    expect(revokeMock).not.toHaveBeenCalled()
    // Confirm button must now be present.
    expect(getByText('Confirm revoke')).toBeTruthy()
  })

  test('clicking Confirm revoke calls the IPC', async () => {
    const { findByTitle, getByText } = render(() => (
      <PairedDevicesList refreshToken={0} />
    ))
    const btn = await findByTitle('Revoke pairing')
    fireEvent.click(btn)
    fireEvent.click(getByText('Confirm revoke'))
    // Wait a microtask for the resource refetch.
    await Promise.resolve()
    expect(revokeMock).toHaveBeenCalledWith('dev-1')
  })

  test('Cancel dismisses the confirmation without calling IPC', async () => {
    const { findByTitle, getByText, queryByText } = render(() => (
      <PairedDevicesList refreshToken={0} />
    ))
    const btn = await findByTitle('Revoke pairing')
    fireEvent.click(btn)
    fireEvent.click(getByText('Cancel'))
    expect(revokeMock).not.toHaveBeenCalled()
    expect(queryByText('Confirm revoke')).toBeNull()
  })
})
