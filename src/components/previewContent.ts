import { createSignal, createEffect, on, type Accessor } from 'solid-js'
import * as ipc from '../lib/ipc'
import { getCachedContent, setCachedContent, setCachedOriginal } from '../store/files'
import { reloadNonce } from '../store/fileSync'

/**
 * A preview's file content (markdown, SVG): loaded when the path changes and
 * again whenever fileSync refreshes the file after an edit made outside Verun.
 */
export function createPreviewContent(taskId: Accessor<string>, relativePath: Accessor<string>) {
  const [content, setContent] = createSignal('')
  const [loading, setLoading] = createSignal(true)
  const [error, setError] = createSignal<string | null>(null)

  let latest = 0

  const load = async (rp: string) => {
    // What is shown can be edited and saved, so a slow read of the file before
    // this one must not land here.
    const id = taskId()
    const seq = ++latest
    setError(null)
    const cached = getCachedContent(id, rp)
    if (cached !== undefined) {
      // Cached: no loading state, so a live refresh does not flicker.
      setContent(cached)
      setLoading(false)
      return
    }
    setLoading(true)
    try {
      const text = await ipc.readWorktreeFile(id, rp)
      setCachedContent(id, rp, text)
      setCachedOriginal(id, rp, text)
      if (seq === latest) setContent(text)
    } catch (e) {
      if (seq === latest) setError(String(e))
    } finally {
      if (seq === latest) setLoading(false)
    }
  }

  createEffect(on([relativePath, () => reloadNonce(taskId(), relativePath())], ([rp]) => { void load(rp) }))

  return { content, setContent, loading, error }
}
