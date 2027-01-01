import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library'
import { createSignal } from 'solid-js'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(() => Promise.resolve()), convertFileSrc: (p: string) => p }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
const mocks = vi.hoisted(() => ({ setMainView: vi.fn(), linkClick: vi.fn() }))
vi.mock('../store/editorView', () => ({ setMainView: mocks.setMainView }))
vi.mock('../lib/markdown', () => ({
  renderMarkdown: (s: string) => `<p>raw:${s.length}</p>`,
  handleMarkdownLinkClick: mocks.linkClick,
  getWorktreePath: () => '/wt',
}))

import { MarkdownEditor } from './MarkdownEditor'
import { addMarkdownComment, clearMarkdownComments, markdownCommentsForDoc } from '../store/markdownComments'
import { chatPrefillRequest } from '../store/ui'

const SOURCE = '---\na: 1\n---\n\n# Title\n\n* one\n* two\n'

function open(initial = SOURCE) {
  const [content, setContent] = createSignal(initial)
  const [docKey, setDocKey] = createSignal('a.md')
  const onChange = vi.fn((markdown: string) => { setContent(markdown) })
  const onSave = vi.fn()
  const { container } = render(() => (
    <MarkdownEditor taskId="t1" docKey={docKey()} displayPath={docKey()} content={content()} onChange={onChange} onSave={onSave} />
  ))
  const surface = () => container.querySelector('.tiptap-verun') as HTMLElement & { editor: import('@tiptap/core').Editor }
  return { container, surface, content, setContent, setDocKey, onChange, onSave }
}

beforeEach(() => { clearMarkdownComments('t1'); mocks.setMainView.mockClear() })
afterEach(() => cleanup())

describe('MarkdownEditor', () => {
  test('opening a file is not a change, and saving gives back what was opened', () => {
    const e = open()
    expect(e.surface().querySelector('h1')!.textContent).toBe('Title')
    expect(e.onChange).not.toHaveBeenCalled()
    fireEvent.keyDown(e.surface(), { key: 'S', metaKey: true })
    expect(e.onSave).toHaveBeenCalledWith(SOURCE)
  })

  test('typing changes that block only, and undo brings the source back', () => {
    const e = open()
    e.surface().editor.commands.insertContentAt(7, '!')
    expect(e.content()).toBe(SOURCE.replace('Title', 'Title!'))
    e.surface().editor.commands.undo()
    expect(e.content()).toBe(SOURCE)
    // Nothing older to undo: not the loading of the file either.
    e.surface().editor.commands.undo()
    expect(e.content()).toBe(SOURCE)
  })

  test('an edit by the agent shows up, and is not taken for one by the user', () => {
    const e = open()
    e.setContent('# Other\n')
    expect(e.surface().querySelector('h1')!.textContent).toBe('Other')
    expect(e.onChange).not.toHaveBeenCalled()
  })

  test('a comment being written does not move to another file', () => {
    const e = open()
    const heading = e.surface().querySelector('h1')!
    fireEvent.mouseMove(heading)
    fireEvent.mouseDown(screen.getByTitle(/comment on/i))
    const field = screen.getByPlaceholderText(/Write your feedback/)
    fireEvent.input(field, { target: { value: 'why?' } })
    e.setDocKey('b.md')
    expect(screen.queryByPlaceholderText(/Write your feedback/)).toBeNull()
  })

  test('comments are added with Enter, but not while an input method is composing', () => {
    const e = open()
    fireEvent.mouseMove(e.surface().querySelector('h1')!)
    fireEvent.mouseDown(screen.getByTitle(/comment on/i))
    const field = screen.getByPlaceholderText(/Write your feedback/)
    fireEvent.input(field, { target: { value: 'why?' } })
    fireEvent.keyDown(field, { key: 'Enter', isComposing: true })
    expect(markdownCommentsForDoc('t1', 'a.md')).toHaveLength(0)
    fireEvent.keyDown(field, { key: 'Enter' })
    expect(markdownCommentsForDoc('t1', 'a.md')).toMatchObject([{ section: 'Title', body: 'why?' }])
  })

  test('sending comments puts them in the composer and clears them', () => {
    open()
    addMarkdownComment({ taskId: 't1', docKey: 'a.md', displayPath: 'a.md', quote: 'one', body: 'why one?' })
    fireEvent.click(screen.getAllByText(/send/i)[0])
    expect(chatPrefillRequest()).toMatchObject({ mode: 'append', text: expect.stringContaining('why one?') })
    expect(mocks.setMainView).toHaveBeenCalledWith('t1', 'session')
    expect(markdownCommentsForDoc('t1', 'a.md')).toHaveLength(0)
  })
})
