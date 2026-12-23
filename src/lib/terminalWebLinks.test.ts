import { test, expect, vi } from 'vitest'

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }))
import { openUrl } from '@tauri-apps/plugin-opener'
import { openWebLink } from './terminalWebLinks'

test('plain click on a terminal URL does nothing; Cmd/Ctrl-click triggers the popover callback', () => {
  const onModClick = vi.fn()
  const plain = new MouseEvent('click', { clientX: 120, clientY: 240 })
  openWebLink(plain, 'https://example.com', onModClick)
  expect(openUrl).not.toHaveBeenCalled()
  expect(onModClick).not.toHaveBeenCalled()

  const modClick = new MouseEvent('click', { metaKey: true, ctrlKey: true, clientX: 120, clientY: 240 })
  openWebLink(modClick, 'https://example.com', onModClick)
  expect(onModClick).toHaveBeenCalledWith(modClick, 'https://example.com')
  expect(openUrl).not.toHaveBeenCalled()

  // Without a popover callback, Cmd/Ctrl-click falls back to opening directly
  openWebLink(modClick, 'https://example.com')
  expect(openUrl).toHaveBeenCalledWith('https://example.com')
})

test('ignores middle/right-click and active text selection on Cmd/Ctrl-click', () => {
  const onModClick = vi.fn()
  vi.mocked(openUrl).mockClear()

  const rightModClick = new MouseEvent('click', { button: 2, metaKey: true, ctrlKey: true })
  openWebLink(rightModClick, 'https://example.com', onModClick)
  const middleModClick = new MouseEvent('click', { button: 1, metaKey: true, ctrlKey: true })
  openWebLink(middleModClick, 'https://example.com', onModClick)
  expect(onModClick).not.toHaveBeenCalled()
  expect(openUrl).not.toHaveBeenCalled()

  const leftModClick = new MouseEvent('click', { button: 0, metaKey: true, ctrlKey: true })
  openWebLink(leftModClick, 'https://example.com', onModClick, () => true)
  expect(onModClick).not.toHaveBeenCalled()
})
