import { createStore, reconcile } from 'solid-js/store'
import * as ipc from '../lib/ipc'

/** Cached `repoPath -> data URI | null` (`undefined` = not yet queried). */
const [favicons, setFavicons] = createStore<Record<string, string | null>>({})
const inFlight = new Set<string>()

export function projectFavicon(repoPath: string): string | null {
  return favicons[repoPath] ?? null
}

/** Batch-fetch favicons for any repo paths not yet cached or in flight. */
export async function loadProjectFavicons(repoPaths: string[]): Promise<void> {
  const missing = Array.from(new Set(repoPaths)).filter(
    (p) => p && !(p in favicons) && !inFlight.has(p),
  )
  if (missing.length === 0) return
  for (const p of missing) inFlight.add(p)
  try {
    const found = await ipc.getProjectFavicons(missing)
    for (const p of missing) {
      setFavicons(p, found[p] ?? null)
    }
  } catch {
    for (const p of missing) {
      setFavicons(p, null)
    }
  } finally {
    for (const p of missing) inFlight.delete(p)
  }
}

/** Drop a broken icon so the UI cleanly falls back to the folder icon. */
export function markProjectFaviconBroken(repoPath: string): void {
  setFavicons(repoPath, null)
}

export function __resetProjectFaviconsForTests(): void {
  inFlight.clear()
  setFavicons(reconcile({}))
}
