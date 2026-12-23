import { describe, test, expect, vi, beforeEach } from 'vitest'

const ipcMocks = vi.hoisted(() => ({
  ptyWrite: vi.fn(() => Promise.resolve()),
  readClipboard: vi.fn(() => Promise.resolve('')),
  readClipboardPaste: vi.fn(() => Promise.resolve({ kind: 'text', text: '' } as unknown)),
}))
vi.mock('../lib/platform', () => ({ isMac: true, modPressed: (e: KeyboardEvent) => e.metaKey }))
vi.mock('../lib/ipc', () => ipcMocks)
// xterm.css import inside ShellTerminal.tsx has no meaning in jsdom.
vi.mock('@xterm/xterm/css/xterm.css', () => ({}))

import { setupCaptureKeyHandler, setupXtermPassthrough } from './ShellTerminal'
import type { Terminal as XTerm } from '@xterm/xterm'

function keydown(init: KeyboardEventInit): KeyboardEvent {
  return new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })
}

beforeEach(() => {
  ipcMocks.ptyWrite.mockReset()
  ipcMocks.ptyWrite.mockResolvedValue(undefined as unknown as void)
})

describe('Shift+Enter in terminals', () => {
  test('capture handler writes ESC+CR to the pty so TUIs insert a newline instead of submitting', () => {
    const container = document.createElement('div')
    const term = { getSelection: () => '' } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const e = keydown({ key: 'Enter', shiftKey: true })
    container.dispatchEvent(e)

    expect(e.defaultPrevented).toBe(true)
    expect(ipcMocks.ptyWrite).toHaveBeenCalledTimes(1)
    expect(ipcMocks.ptyWrite).toHaveBeenCalledWith('term-1', '\x1b\r')
  })

  test('plain Enter is left alone by the capture handler (xterm sends its normal CR)', () => {
    const container = document.createElement('div')
    const term = { getSelection: () => '' } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const e = keydown({ key: 'Enter' })
    container.dispatchEvent(e)

    expect(e.defaultPrevented).toBe(false)
    expect(ipcMocks.ptyWrite).not.toHaveBeenCalled()
  })

  test('passthrough tells xterm to stand down on Shift+Enter so it does not also emit CR', () => {
    let handler: ((e: KeyboardEvent) => boolean) | undefined
    const term = {
      attachCustomKeyEventHandler: (fn: (e: KeyboardEvent) => boolean) => { handler = fn },
    } as unknown as XTerm
    setupXtermPassthrough(term)

    expect(handler).toBeDefined()
    expect(handler!(keydown({ key: 'Enter', shiftKey: true }))).toBe(false)
    expect(handler!(keydown({ key: 'Enter' }))).toBe(true)
  })
})

describe('Cmd+V in terminals', () => {
  const flush = () => new Promise(r => setTimeout(r, 0))

  test.each([
    [{ kind: 'image', path: '/tmp/verun-paste/a.png' }, "'/tmp/verun-paste/a.png' "],
    [{ kind: 'files', paths: ['/Users/me/My Doc.pdf'] }, "'/Users/me/My Doc.pdf' "],
    [{ kind: 'text', text: 'echo hi' }, 'echo hi'],
    // Empty paste still goes through so TUIs can run their own clipboard fallback
    [{ kind: 'text', text: '' }, ''],
  ])('pastes %o as %j', async (clip, expected) => {
    ipcMocks.readClipboardPaste.mockResolvedValueOnce(clip)
    const container = document.createElement('div')
    const paste = vi.fn()
    const term = { getSelection: () => '', paste } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const e = keydown({ key: 'v', metaKey: true })
    container.dispatchEvent(e)
    await flush()

    expect(e.defaultPrevented).toBe(true)
    expect(paste).toHaveBeenCalledWith(expected)
  })

  test('Cmd+V works with CapsLock (uppercase V)', async () => {
    ipcMocks.readClipboardPaste.mockResolvedValueOnce({ kind: 'text', text: 'CAPS' })
    const container = document.createElement('div')
    const paste = vi.fn()
    const term = { getSelection: () => '', paste } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const e = keydown({ key: 'V', metaKey: true })
    container.dispatchEvent(e)
    await flush()

    expect(e.defaultPrevented).toBe(true)
    expect(paste).toHaveBeenCalledWith('CAPS')
  })

  test('DOM paste event fast-paths plain text synchronously without Rust clipboard IPC', () => {
    ipcMocks.readClipboardPaste.mockClear()
    const container = document.createElement('div')
    const paste = vi.fn()
    const term = { getSelection: () => '', paste } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const ev = new Event('paste', { bubbles: true, cancelable: true }) as ClipboardEvent
    Object.defineProperty(ev, 'clipboardData', {
      value: {
        items: [{ kind: 'string', type: 'text/plain' }],
        getData: (t: string) => (t === 'text/plain' ? 'fast paste text' : ''),
      },
    })
    container.dispatchEvent(ev)

    expect(ev.defaultPrevented).toBe(true)
    expect(paste).toHaveBeenCalledWith('fast paste text')
    expect(ipcMocks.readClipboardPaste).not.toHaveBeenCalled()
  })

  test('DOM paste event with file items falls back to Rust readClipboardPaste', async () => {
    ipcMocks.readClipboardPaste.mockClear()
    ipcMocks.readClipboardPaste.mockResolvedValueOnce({ kind: 'image', path: '/tmp/verun-paste/shot.png' })
    const container = document.createElement('div')
    const paste = vi.fn()
    const term = { getSelection: () => '', paste } as unknown as XTerm
    setupCaptureKeyHandler(container, term, 'term-1')

    const ev = new Event('paste', { bubbles: true, cancelable: true }) as ClipboardEvent
    Object.defineProperty(ev, 'clipboardData', {
      value: {
        items: [{ kind: 'file', type: 'image/png' }],
        getData: () => '',
      },
    })
    container.dispatchEvent(ev)
    await flush()

    expect(ev.defaultPrevented).toBe(true)
    expect(ipcMocks.readClipboardPaste).toHaveBeenCalledTimes(1)
    expect(paste).toHaveBeenCalledWith("'/tmp/verun-paste/shot.png' ")
  })
})

describe('Terminal shortcuts with CapsLock and Shift modifiers', () => {
  test('Cmd+F/C/A/K work with CapsLock (uppercase key) and Cmd+Shift+F is not hijacked', () => {
    const container = document.createElement('div')
    const selectAll = vi.fn()
    const clear = vi.fn()
    const onSearch = vi.fn()
    const term = { getSelection: () => 'hello', selectAll, clear } as unknown as XTerm
    Object.assign(navigator, { clipboard: { writeText: vi.fn(() => Promise.resolve()) } })
    setupCaptureKeyHandler(container, term, 'term-1', undefined, onSearch)

    // Cmd+Shift+F should pass through to workspace search, not trigger terminal find
    const shiftFind = keydown({ key: 'F', metaKey: true, shiftKey: true })
    container.dispatchEvent(shiftFind)
    expect(onSearch).not.toHaveBeenCalled()
    expect(shiftFind.defaultPrevented).toBe(false)

    // CapsLock Cmd+F (uppercase F without shift) triggers terminal find
    const capsFind = keydown({ key: 'F', metaKey: true, shiftKey: false })
    container.dispatchEvent(capsFind)
    expect(onSearch).toHaveBeenCalledTimes(1)
    expect(capsFind.defaultPrevented).toBe(true)

    // CapsLock Cmd+A and Cmd+K work
    container.dispatchEvent(keydown({ key: 'A', metaKey: true }))
    expect(selectAll).toHaveBeenCalledTimes(1)
    container.dispatchEvent(keydown({ key: 'K', metaKey: true }))
    expect(clear).toHaveBeenCalledTimes(1)
  })
})
