import { afterEach, expect, test } from 'vitest'
import { cleanup, render, screen } from '@solidjs/testing-library'
import { Popover } from './Popover'

afterEach(cleanup)

// A pane that clips (overflow, clip-path) clips fixed children too: an anchored
// popover renders at the top of the document so nothing around it cuts it off.
test('an anchored popover renders outside the element that opened it', () => {
  const { container } = render(() => (
    <div style="clip-path: inset(0)"><Popover open pos={{ x: 10, y: 20 }} onClose={() => {}}><span>menu</span></Popover></div>
  ))
  const menu = screen.getByText('menu').parentElement!
  expect(container.contains(menu)).toBe(false)
  expect(menu.classList.contains('fixed')).toBe(true)
})

test('an unanchored popover stays where it is placed', () => {
  const { container } = render(() => <div><Popover open onClose={() => {}}><span>menu</span></Popover></div>)
  expect(container.contains(screen.getByText('menu'))).toBe(true)
})

test('mousedown on inputs inside a popover is not prevented so they can be focused', () => {
  render(() => (
    <Popover open onClose={() => {}}>
      <input aria-label="Hex color" />
      <button type="button">Action</button>
    </Popover>
  ))
  const input = screen.getByLabelText('Hex color')
  const inputDown = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
  input.dispatchEvent(inputDown)
  expect(inputDown.defaultPrevented).toBe(false)

  const button = screen.getByText('Action')
  const buttonDown = new MouseEvent('mousedown', { bubbles: true, cancelable: true })
  button.dispatchEvent(buttonDown)
  expect(buttonDown.defaultPrevented).toBe(true)
})

test('popover panel marks itself as a context menu and blocks nested right-click menus', () => {
  render(() => (
    <Popover open onClose={() => {}}>
      <span>menu item</span>
    </Popover>
  ))
  const panel = screen.getByText('menu item').parentElement!
  expect(panel.hasAttribute('data-context-menu')).toBe(true)
  const ctx = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
  panel.dispatchEvent(ctx)
  expect(ctx.defaultPrevented).toBe(true)
})
