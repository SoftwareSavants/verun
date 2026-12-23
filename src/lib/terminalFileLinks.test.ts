import { describe, expect, test, vi } from 'vitest'
import { findFileLinks, createFileLinkProvider } from './terminalFileLinks'
import type { Terminal, ILink } from '@xterm/xterm'

describe('terminal file links', () => {
  test('recognizes paths, compiler locations, and quoted spaces without including punctuation', () => {
    const text = 'at (src/app.ts:12:4), /tmp/main.rs:9 ./README.md "src/my file.ts":3:2 foo.ts(8,6)'
    expect(findFileLinks(text).map(({ path, line, column }) => ({ path, line, column }))).toEqual([
      { path: 'src/app.ts', line: 12, column: 4 },
      { path: '/tmp/main.rs', line: 9, column: 1 },
      { path: './README.md', line: 1, column: 1 },
      { path: 'src/my file.ts', line: 3, column: 2 },
      { path: 'foo.ts', line: 8, column: 6 },
    ])
  })
  test('recognizes diagnostics with trailing punctuation and extensionless project files', () => {
    expect(findFileLinks('src/main.ts:8:2: error foo.ts(4,2), Makefile .env').map(x => [x.path, x.line, x.column])).toEqual([
      ['src/main.ts', 8, 2], ['foo.ts', 4, 2], ['Makefile', 1, 1], ['.env', 1, 1],
    ])
  })
  test('ignores URLs, ordinary words, and version numbers', () => {
    expect(findFileLinks('https://example.com/src/a.ts localhost:1420 v1.2.3 1.2.3 hello')).toEqual([])
  })
  test('maps wrapped lines and wide characters to terminal cells', () => {
    const rows = [
      { isWrapped: false, cells: ['界', '', ' ', 's', 'r', 'c', '/', 'a'] },
      { isWrapped: true, cells: ['.', 't', 's', ':', '2', ':', '3', ' '] },
    ]
    const term = { cols: 8, buffer: { active: { length: 2, getLine: (i: number) => {
      const row = rows[i]
      return row && { isWrapped: row.isWrapped, length: 8, getCell: (x: number) => ({ getChars: () => row.cells[x], getWidth: () => row.cells[x] === '' ? 0 : row.cells[x] === '界' ? 2 : 1 }) }
    } } } } as unknown as Terminal
    const open = vi.fn()
    let links: ILink[] | undefined
    createFileLinkProvider(term, open).provideLinks(2, value => { links = value })
    expect(links).toHaveLength(1)
    expect(links![0].range).toEqual({ start: { x: 4, y: 1 }, end: { x: 7, y: 2 } })
    links![0].activate(new MouseEvent('click', { metaKey: true, ctrlKey: true }), links![0].text)
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: 'src/a.ts', line: 2, column: 3 }))
  })
})

test('joins indented harness line breaks and makes both fragments clickable', () => {
  const lines = ['cat /private/tmp/worktree-distributed-', '  codesplitting-290/session/scratchpad/file.txt']
  const term = { cols: 60, buffer: { active: { length: lines.length, getLine: (row: number) => lines[row] === undefined ? undefined : {
    isWrapped: false, getCell: (x: number) => ({ getChars: () => lines[row][x] ?? '', getWidth: () => 1 }),
  } } } } as unknown as Terminal
  for (const y of [1, 2]) {
    const open = vi.fn()
    let links: ILink[] | undefined
    createFileLinkProvider(term, open).provideLinks(y, value => { links = value })
    expect(links).toHaveLength(1)
    links![0].activate(new MouseEvent('click', { metaKey: true, ctrlKey: true }), links![0].text)
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: '/private/tmp/worktree-distributed-codesplitting-290/session/scratchpad/file.txt' }))
  }
})

test('keeps unrelated indented file paths separate', () => {
  const lines = ['/tmp/first.txt', '  src/second.ts']
  const term = { cols: 40, buffer: { active: { length: 2, getLine: (row: number) => lines[row] === undefined ? undefined : {
    isWrapped: false, getCell: (x: number) => ({ getChars: () => lines[row][x] ?? '', getWidth: () => 1 }),
  } } } } as unknown as Terminal
  const open = vi.fn()
  let links: ILink[] | undefined
  createFileLinkProvider(term, open).provideLinks(2, value => { links = value })
  expect(links).toHaveLength(1)
  links![0].activate(new MouseEvent('click', { metaKey: true, ctrlKey: true }), links![0].text)
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ path: 'src/second.ts' }))
})

test('does not mistake bare website addresses for local files', () => {
  expect(findFileLinks('(clutter-clear-flow-git-dev-morgans-projects-0b2e72ef.vercel.app), example.com www.example.dev/docs example.io/path/file.ts user@example.com')).toEqual([])
  expect(findFileLinks('./example.com /tmp/example.app src/example.io example.com.ts').map(link => link.path)).toEqual(['./example.com', '/tmp/example.app', 'src/example.io', 'example.com.ts'])
})

test('only exposes filesystem-validated candidates, including unusual real filenames', async () => {
  const text = 'accounting.invoices accounting.contacts actual.custom /settings'
  const term = { cols: 80, buffer: { active: { length: 1, getLine: (row: number) => row === 0 ? {
    isWrapped: false, getCell: (x: number) => ({ getChars: () => text[x] ?? '', getWidth: () => 1 }),
  } : undefined } } } as unknown as Terminal
  const validate = vi.fn(async (link: { path: string }) => {
    if (link.path === '/settings') throw new Error('Not a file')
    return link.path === 'actual.custom'
  })
  const links = await new Promise<ILink[] | undefined>(resolve => {
    createFileLinkProvider(term, vi.fn(), validate).provideLinks(1, resolve)
  })
  expect(links?.map(link => link.text)).toEqual(['actual.custom'])
  expect(validate).toHaveBeenCalledWith(expect.objectContaining({ path: 'accounting.invoices' }))
})

test('plain click on a terminal path does nothing; Cmd/Ctrl-click invokes the handler and hover/leave track hovered link', () => {
  const lines = ['see src/a.ts:4']
  const term = {
    cols: 40,
    hasSelection: () => false,
    buffer: { active: { length: 1, getLine: (row: number) => lines[row] === undefined ? undefined : {
      isWrapped: false, getCell: (x: number) => ({ getChars: () => lines[row][x] ?? '', getWidth: () => 1 }),
    } } },
  } as unknown as Terminal
  const open = vi.fn()
  const onModClick = vi.fn()
  const onHover = vi.fn()
  const onLeave = vi.fn()
  let links: ILink[] | undefined
  createFileLinkProvider(term, open, undefined, { onModClick, onHover, onLeave }).provideLinks(1, value => { links = value })

  // Plain click does nothing (never interferes with text selection)
  const plain = new MouseEvent('click', { clientX: 80, clientY: 90 })
  links![0].activate(plain, links![0].text)
  expect(open).not.toHaveBeenCalled()
  expect(onModClick).not.toHaveBeenCalled()

  // Cmd/Ctrl-click invokes the popover callback with event + link
  const modClick = new MouseEvent('click', { metaKey: true, ctrlKey: true, clientX: 80, clientY: 90 })
  links![0].activate(modClick, links![0].text)
  expect(onModClick).toHaveBeenCalledWith(modClick, expect.objectContaining({ path: 'src/a.ts', line: 4 }))
  expect(open).not.toHaveBeenCalled()

  // Hover/leave callbacks allow right-click context menu to offer link actions
  links![0].hover?.(new MouseEvent('mousemove'), links![0].text)
  expect(onHover).toHaveBeenCalledWith(expect.objectContaining({ path: 'src/a.ts', line: 4 }))
  links![0].leave?.(new MouseEvent('mouseleave'), links![0].text)
  expect(onLeave).toHaveBeenCalled()

  // Middle/right-click or active selection never activates a file link
  onModClick.mockClear()
  links![0].activate(new MouseEvent('click', { button: 2, metaKey: true, ctrlKey: true }), links![0].text)
  expect(onModClick).not.toHaveBeenCalled()

  let selected = true
  const selTerm = { ...term, hasSelection: () => selected } as unknown as Terminal
  let selLinks: ILink[] | undefined
  createFileLinkProvider(selTerm, open, undefined, { onModClick }).provideLinks(1, value => { selLinks = value })
  selLinks![0].activate(new MouseEvent('click', { button: 0, metaKey: true, ctrlKey: true }), selLinks![0].text)
  expect(onModClick).not.toHaveBeenCalled()
})
