import { afterEach, describe, expect, test, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  writeClipboard: vi.fn(),
}))

vi.mock('./ipc', () => ({
  writeClipboard: mocks.writeClipboard,
}))

import { copyToClipboard } from './clipboard'

afterEach(() => {
  mocks.writeClipboard.mockReset()
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
})

describe('copyToClipboard', () => {
  test('uses native ipc.writeClipboard inside Tauri even when WebView clipboard API would reject without user gesture', async () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    mocks.writeClipboard.mockResolvedValueOnce(undefined)
    const webWrite = vi.fn(() => Promise.reject(new DOMException('NotAllowedError')))
    Object.assign(navigator, { clipboard: { writeText: webWrite } })

    await copyToClipboard('https://github.com/SoftwareSavants/verun/pull/123')

    expect(mocks.writeClipboard).toHaveBeenCalledWith('https://github.com/SoftwareSavants/verun/pull/123')
    expect(webWrite).not.toHaveBeenCalled()
  })

  test('falls back to navigator.clipboard.writeText outside Tauri', async () => {
    const webWrite = vi.fn(() => Promise.resolve())
    Object.assign(navigator, { clipboard: { writeText: webWrite } })

    await copyToClipboard('plain text')

    expect(mocks.writeClipboard).not.toHaveBeenCalled()
    expect(webWrite).toHaveBeenCalledWith('plain text')
  })
})
