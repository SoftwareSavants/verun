import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library'

const mocks = vi.hoisted(() => ({
  goTo: null as null | { relativePath: string },
  setTabDirty: vi.fn(),
  save: vi.fn(() => Promise.resolve(true)),
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(() => Promise.resolve()), convertFileSrc: (p: string) => p }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('../lib/ipc', () => ({ readWorktreeFile: vi.fn(async () => '* one\n') }))
vi.mock('../lib/markdown', () => ({ renderMarkdown: (s: string) => `<p>preview of ${s}</p>`, handleMarkdownLinkClick: vi.fn(), getWorktreePath: () => '/wt' }))
vi.mock('../store/editorView', () => ({ openTabs: () => [], pendingGoToLine: () => mocks.goTo, setTabDirty: mocks.setTabDirty, setMainView: vi.fn() }))
vi.mock('../store/fileSync', () => ({ reloadNonce: () => 0, saveEditorFile: mocks.save }))
vi.mock('./BreadcrumbBar', () => ({ BreadcrumbBar: () => null }))
vi.mock('./DiffEditor', () => ({ DiffEditor: () => null }))
vi.mock('./CodeEditor', async () => {
  const files = await import('../store/files')
  return { CodeEditor: (p: { taskId: string; relativePath: string }) => <pre>source of {files.getCachedContent(p.taskId, p.relativePath)}</pre> }
})

import { FileViewer } from './FileViewer'
import { getCachedContent } from '../store/files'

beforeEach(() => { mocks.goTo = null; mocks.setTabDirty.mockClear(); mocks.save.mockClear() })
afterEach(() => cleanup())

const surface = async (container: HTMLElement) => {
  await waitFor(() => expect(container.querySelector('.tiptap-verun')?.textContent).toContain('one'))
  return container.querySelector('.tiptap-verun') as HTMLElement & { editor: import('@tiptap/core').Editor }
}

test('an edit marks the tab, is in every view, and saves', async () => {
  const { container } = render(() => <FileViewer taskId="t1" relativePath="a.md" />)
  const el = await surface(container)
  el.editor.commands.insertContentAt(3, 'x')
  expect(getCachedContent('t1', 'a.md')).toContain('xone')
  expect(mocks.setTabDirty).toHaveBeenLastCalledWith('t1', 'a.md', true)
  fireEvent.keyDown(el, { key: 's', metaKey: true })
  expect(mocks.save).toHaveBeenCalledWith('t1', 'a.md', getCachedContent('t1', 'a.md'))

  el.editor.commands.undo()
  expect(mocks.setTabDirty).toHaveBeenLastCalledWith('t1', 'a.md', false)
  el.editor.commands.redo()
  fireEvent.click(screen.getByText('Preview'))
  expect(container.textContent).toContain('preview of')
  expect(container.textContent).toContain('xone')
  fireEvent.click(screen.getByText('Source'))
  await waitFor(() => expect(container.textContent).toContain('source of'))
  expect(container.textContent).toContain('xone')
})

test('going to a line opens the source', async () => {
  mocks.goTo = { relativePath: 'b.md' }
  const { container } = render(() => <FileViewer taskId="t1" relativePath="b.md" />)
  await waitFor(() => expect(container.textContent).toContain('source of'))
})
