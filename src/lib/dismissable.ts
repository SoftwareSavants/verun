import { createEffect, onCleanup } from 'solid-js'

interface Dismissable {
  close: () => void
  keepsEscape?: (e: KeyboardEvent) => boolean
}

const stack: Dismissable[] = []
let installed = false

function onKey(e: KeyboardEvent) {
  if (e.key !== 'Escape' || e.isComposing || e.keyCode === 229 || stack.length === 0) return
  const top = stack[stack.length - 1]
  if (top.keepsEscape?.(e)) return
  e.stopPropagation()
  e.preventDefault()
  // Peek rather than pop: components unregister themselves via onCleanup when
  // they actually close. If a close handler declines to close (e.g. while a
  // submit is in flight), it stays registered for the next Escape press.
  top.close()
}

/**
 * Closes an overlay on Escape until the returned function is called. An Escape
 * `keepsEscape` returns true for belongs to something inside the overlay, such
 * as a command running in a terminal, and reaches it as if nothing listened.
 */
export function registerDismissable(
  close: () => void,
  keepsEscape?: (e: KeyboardEvent) => boolean,
): () => void {
  if (!installed) {
    window.addEventListener('keydown', onKey, true)
    installed = true
  }
  const entry = { close, keepsEscape }
  stack.push(entry)
  return () => {
    const i = stack.lastIndexOf(entry)
    if (i >= 0) stack.splice(i, 1)
  }
}

/**
 * Makes Escape close an overlay while it is open, ahead of whatever else listens
 * for Escape behind it (Settings and the other pages close on it). Overlays
 * stack: the one opened last closes first.
 */
export function useDismissable(isOpen: () => boolean, close: () => void): void {
  createEffect(() => {
    if (isOpen()) onCleanup(registerDismissable(close))
  })
}
