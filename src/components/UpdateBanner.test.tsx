import { afterEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library'

const working = vi.hoisted(() => ({ count: 0 }))
const preserve = vi.hoisted(() => ({ value: true }))
const restartApp = vi.hoisted(() => vi.fn())
const canPreserveSessions = vi.hoisted(() => vi.fn(() => Promise.resolve(preserve.value)))
vi.mock('../lib/updater', () => ({
  updateAvailable: () => ({ version: '9.9.9', body: '' }),
  updateProgress: () => 100, updateReady: () => true, updateError: () => null,
  updateChecking: () => false, updateUpToDate: () => false, dismissed: () => false,
  downloadAndInstall: vi.fn(), restartApp, canPreserveSessions, dismissUpdate: vi.fn(),
}))
vi.mock('../store/taskStatus', () => ({ workingTaskCount: () => working.count }))

import { UpdateToast } from './UpdateBanner'
afterEach(() => {
  cleanup()
  restartApp.mockReset()
  canPreserveSessions.mockClear()
  preserve.value = true
})

describe('UpdateToast restart', () => {
  test('restarts straight away when nothing is working', async () => {
    working.count = 0
    render(() => <UpdateToast />)
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await Promise.resolve()
    expect(restartApp).toHaveBeenCalledOnce()
  })

  test('restarts straight away even while agents are working when sessions are preserved by shims', async () => {
    working.count = 2
    preserve.value = true
    render(() => <UpdateToast />)
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await Promise.resolve()
    expect(canPreserveSessions).toHaveBeenCalledOnce()
    expect(restartApp).toHaveBeenCalledOnce()
    expect(screen.queryByText(/still working/)).toBeNull()
  })

  test('asks first when agents are working and cannot be preserved (unshimmed fallback)', async () => {
    working.count = 2
    preserve.value = false
    render(() => <UpdateToast />)
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await Promise.resolve()
    expect(restartApp).not.toHaveBeenCalled()
    expect(screen.getByText('2 tasks are still working. Restarting stops them.')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: 'Later' }))
    expect(screen.queryByText(/still working/)).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
    await Promise.resolve()
    fireEvent.click(screen.getByRole('button', { name: 'Restart anyway' }))
    expect(restartApp).toHaveBeenCalledOnce()
  })
})
