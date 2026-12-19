import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, render, screen } from '@solidjs/testing-library'

const mocks = vi.hoisted(() => ({
  listeners: new Map<string, (ev: { payload: unknown }) => void>(),
  voiceStatus: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((event: string, cb: (ev: { payload: unknown }) => void) => {
    mocks.listeners.set(event, cb)
    return Promise.resolve(() => { mocks.listeners.delete(event) })
  }),
}))

vi.mock('../lib/ipc', () => ({
  voiceStatus: mocks.voiceStatus,
}))

import { VoiceHudWindow } from './VoiceHud'

beforeEach(() => {
  mocks.listeners.clear()
  mocks.voiceStatus.mockReset().mockResolvedValue({ state: 'idle' })
  // Simulate index.html's initial hidden #root and #splash elements
  const splash = document.createElement('div')
  splash.id = 'splash'
  document.body.appendChild(splash)
  const root = document.createElement('div')
  root.id = 'root'
  root.style.opacity = '0'
  root.style.background = '#0a0a0a'
  document.body.appendChild(root)
})

afterEach(() => {
  cleanup()
  document.getElementById('splash')?.remove()
  document.getElementById('root')?.remove()
})

describe('VoiceHudWindow', () => {
  test('reveals #root with transparent background, removes #splash, and reflects live voice-state transitions', async () => {
    const root = document.getElementById('root')!
    render(() => <VoiceHudWindow />, { container: root })

    // Must undo index.html's opacity:0 and opaque #root background so the HUD pill is actually visible
    expect(root.style.opacity).toBe('1')
    expect(root.style.background).toBe('transparent')
    expect(document.getElementById('splash')).toBeNull()
    // Theme CSS variables must be applied so bg-surface-1 / text-text-secondary render properly
    expect(document.documentElement.style.getPropertyValue('--surface-1')).not.toBe('')

    // Live state transitions
    await Promise.resolve()
    mocks.listeners.get('voice-state')?.({ payload: { state: 'recording', window: '__external__' } })
    expect(screen.getByText('Listening…')).toBeTruthy()

    mocks.listeners.get('voice-state')?.({ payload: { state: 'transcribing', window: '__external__' } })
    expect(screen.getByText('Transcribing…')).toBeTruthy()

    mocks.listeners.get('voice-state')?.({ payload: { state: 'idle', window: null } })
    expect(screen.queryByRole('status')).toBeNull()
  })
})
