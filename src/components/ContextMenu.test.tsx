import { afterEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library'

const mocks = vi.hoisted(() => ({
  showContextMenu: vi.fn(),
  isMac: true,
}))

vi.mock('../lib/ipc', () => ({
  showContextMenu: mocks.showContextMenu,
}))

vi.mock('../lib/platform', () => ({
  get isMac() { return mocks.isMac },
  modPressed: (e: KeyboardEvent | MouseEvent) => e.metaKey,
}))

import { ContextMenu, serializeNativeMenuItems, type ContextMenuItem } from './ContextMenu'

afterEach(() => {
  cleanup()
  mocks.showContextMenu.mockReset()
  mocks.isMac = true
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
})

describe('serializeNativeMenuItems', () => {
  test('strips leading, trailing, and consecutive separators and maps action ids', () => {
    const a1 = vi.fn()
    const a2 = vi.fn()
    const items: ContextMenuItem[] = [
      { separator: true },
      { heading: 'Actions' },
      { label: 'Copy', shortcut: '⌘C', action: a1 },
      { separator: true },
      { separator: true },
      { label: 'Delete', danger: true, disabled: true, checked: true, action: a2 },
      { separator: true },
    ]
    const { nativeItems, actionMap } = serializeNativeMenuItems(items)
    expect(nativeItems).toEqual([
      { kind: 'heading', label: 'Actions' },
      { kind: 'action', id: 0, label: 'Copy', shortcut: '⌘C', disabled: false, danger: false, checked: false },
      { kind: 'separator' },
      { kind: 'action', id: 1, label: 'Delete', shortcut: undefined, disabled: true, danger: true, checked: true },
    ])
    expect(actionMap.get(0)).toBe(a1)
    expect(actionMap.get(1)).toBe(a2)
  })
})

describe('<ContextMenu /> native macOS bridge', () => {
  test('invokes native showContextMenu on macOS Tauri without rendering HTML menu, then runs selected action', async () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    mocks.showContextMenu.mockResolvedValueOnce(1)
    const order: string[] = []
    const onCopy = vi.fn()
    const onDelete = vi.fn(() => order.push('action'))
    const onClose = vi.fn(() => order.push('close'))

    render(() => (
      <ContextMenu
        open={true}
        pos={{ x: 120, y: 240 }}
        items={[
          { label: 'Copy', shortcut: '⌘C', action: onCopy },
          { separator: true },
          { label: 'Delete', danger: true, action: onDelete },
        ]}
        onClose={onClose}
      />
    ))

    expect(screen.queryByRole('menu')).toBeNull()
    expect(mocks.showContextMenu).toHaveBeenCalledTimes(1)
    expect(mocks.showContextMenu).toHaveBeenCalledWith(expect.objectContaining({
      x: 120,
      y: 240,
      items: [
        { kind: 'action', id: 0, label: 'Copy', shortcut: '⌘C', disabled: false, danger: false, checked: false },
        { kind: 'separator' },
        { kind: 'action', id: 1, label: 'Delete', shortcut: undefined, disabled: false, danger: true, checked: false },
      ],
    }))

    await Promise.resolve()
    await Promise.resolve()

    expect(onClose).toHaveBeenCalledTimes(1)
    expect(onDelete).toHaveBeenCalledTimes(1)
    expect(onCopy).not.toHaveBeenCalled()
    expect(order).toEqual(['action', 'close'])
  })
})

describe('<ContextMenu /> HTML fallback', () => {
  test('renders immediately without animate-in and supports ArrowDown/ArrowUp/Enter keyboard navigation skipping disabled items', () => {
    const a1 = vi.fn()
    const a2 = vi.fn()
    const a3 = vi.fn()
    const onClose = vi.fn()

    render(() => (
      <ContextMenu
        open={true}
        pos={{ x: 10, y: 20 }}
        items={[
          { label: 'First', action: a1, checked: true },
          { label: 'Disabled', action: a2, disabled: true },
          { separator: true },
          { label: 'Third', action: a3 },
        ]}
        onClose={onClose}
      />
    ))

    const menu = screen.getByRole('menu')
    expect(menu.className).not.toContain('animate-in')

    // ArrowDown highlights First, next ArrowDown skips Disabled and separator to Third
    fireEvent.keyDown(window, { key: 'ArrowDown' })
    fireEvent.keyDown(window, { key: 'ArrowDown' })
    fireEvent.keyDown(window, { key: 'Enter' })

    expect(a3).toHaveBeenCalledTimes(1)
    expect(a1).not.toHaveBeenCalled()
    expect(a2).not.toHaveBeenCalled()
    expect(onClose).toHaveBeenCalledTimes(1)
  })
})
