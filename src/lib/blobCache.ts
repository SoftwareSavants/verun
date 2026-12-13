import * as ipc from './ipc'

// Process-local caches: live for the window lifetime so the same image
// rendered across composer badges, hover previews, lightbox, and chat history
// hits IPC at most once and never flickers.
const blobBytesCache = new Map<string, Uint8Array>()
const blobUrlCache = new Map<string, string>()
const blobInflight = new Map<string, Promise<Uint8Array>>()

export async function loadBlob(hash: string): Promise<Uint8Array> {
  const cached = blobBytesCache.get(hash)
  if (cached) return cached
  let pending = blobInflight.get(hash)
  if (!pending) {
    pending = ipc.getBlob(hash).then((bytes) => {
      blobBytesCache.set(hash, bytes)
      blobInflight.delete(hash)
      return bytes
    }).catch((err) => {
      blobInflight.delete(hash)
      throw err
    })
    blobInflight.set(hash, pending)
  }
  return pending
}

export function peekBlobObjectUrl(hash: string): string | undefined {
  return blobUrlCache.get(hash)
}

export async function getBlobObjectUrl(hash: string, mimeType: string): Promise<string> {
  const existing = blobUrlCache.get(hash)
  if (existing) return existing
  const bytes = await loadBlob(hash)
  const again = blobUrlCache.get(hash)
  if (again) return again
  const blob = new Blob([bytes], { type: mimeType })
  const url = URL.createObjectURL(blob)
  blobUrlCache.set(hash, url)
  return url
}
