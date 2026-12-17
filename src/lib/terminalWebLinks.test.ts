import { test, expect, vi } from 'vitest'

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }))
import { openUrl } from '@tauri-apps/plugin-opener'
import { openWebLink } from './terminalWebLinks'

test('a URL in a terminal opens on Cmd/Ctrl-click and triggers the popover callback on plain click', () => {
  const onPlainClick = vi.fn()
  const plain = new MouseEvent('click', { clientX: 120, clientY: 240 })
  openWebLink(plain, 'https://example.com', onPlainClick)
  expect(openUrl).not.toHaveBeenCalled()
  expect(onPlainClick).toHaveBeenCalledWith(plain, 'https://example.com')

  onPlainClick.mockClear()
  openWebLink(new MouseEvent('click', { metaKey: true, ctrlKey: true }), 'https://example.com', onPlainClick)
  expect(openUrl).toHaveBeenCalledWith('https://example.com')
  expect(onPlainClick).not.toHaveBeenCalled()
})
