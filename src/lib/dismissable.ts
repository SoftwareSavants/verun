import { createEffect, onCleanup } from 'solid-js'

const stack: Array<() => void> = []
let installed = false

function onKey(e: KeyboardEvent) {
  if (e.key !== 'Escape' || e.isComposing || e.keyCode === 229 || stack.length === 0) return
  e.stopPropagation()
  e.preventDefault()
  // Peek rather than pop: components unregister themselves via onCleanup when
  // they actually close. If a close handler declines to close (e.g. while a
  // submit is in flight), it stays registered for the next Escape press.
  const close = stack[stack.length - 1]
  close()
}

export function registerDismissable(close: () => void): () => void {
  if (!installed) {
    window.addEventListener('keydown', onKey, true)
    installed = true
  }
  stack.push(close)
  return () => {
    const i = stack.lastIndexOf(close)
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
