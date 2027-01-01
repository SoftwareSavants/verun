import { test, expect, vi } from 'vitest'
import { createRoot, createSignal } from 'solid-js'

const [nonce, setNonce] = createSignal(0)
vi.mock('../store/fileSync', () => ({ reloadNonce: () => nonce() }))
const cache = new Map<string, string>()
vi.mock('../store/files', () => ({
  getCachedContent: (t: string, p: string) => cache.get(`${t}:${p}`),
  setCachedContent: (t: string, p: string, v: string) => cache.set(`${t}:${p}`, v),
  setCachedOriginal: vi.fn(),
}))
vi.mock('../lib/ipc', () => ({ readWorktreeFile: vi.fn(async () => 'from disk') }))
import * as ipc from '../lib/ipc'
import { createPreviewContent } from './previewContent'

const flush = () => new Promise(r => setTimeout(r, 0))

test('a preview loads its file and follows reloads after an outside edit', async () => {
  await createRoot(async dispose => {
    const c = createPreviewContent(() => 't1', () => 'README.md')
    await flush()
    expect(c.content()).toBe('from disk')
    expect(c.loading()).toBe(false)
    cache.set('t1:README.md', 'edited by an agent')
    setNonce(1)
    await flush()
    expect(c.content()).toBe('edited by an agent')
    dispose()
  })
})

test('a slow read of the previous file does not land in the next one', async () => {
  const pending: Record<string, (text: string) => void> = {}
  vi.mocked(ipc.readWorktreeFile).mockImplementation((_, path) => new Promise(r => { pending[path] = r }))
  await createRoot(async dispose => {
    const [path, setPath] = createSignal('a.md')
    const c = createPreviewContent(() => 't2', path)
    await flush()
    setPath('b.md')
    await flush()
    pending['b.md']('b')
    await flush()
    pending['a.md']('a')
    await flush()
    expect(c.content()).toBe('b')
    dispose()
  })
})
