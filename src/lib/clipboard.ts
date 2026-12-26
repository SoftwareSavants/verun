import * as ipc from './ipc'

/**
 * Copy text to the system clipboard reliably, including from async callbacks
 * without a WebView DOM user gesture (such as native macOS NSMenu actions).
 * Uses Rust's native pasteboard IPC in Tauri and falls back to the browser
 * Clipboard API outside Tauri or in tests.
 */
export async function copyToClipboard(text: string): Promise<void> {
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    try {
      await ipc.writeClipboard(text)
      return
    } catch {
      // Fall back to WebView Clipboard API if IPC is unavailable/mocked
    }
  }
  await navigator.clipboard.writeText(text)
}
