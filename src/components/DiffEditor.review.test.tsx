import { describe, test, expect, vi, beforeEach } from 'vitest'
import { render, fireEvent } from '@solidjs/testing-library'
import { clearReviewComments, reviewCommentsForTask } from '../store/diffReview'
import { chatPrefillRequest, setChatPrefillRequest } from '../store/ui'

// Safe jsdom polyfill for CodeMirror text measurement
if (typeof Range !== 'undefined' && !Range.prototype.getClientRects) {
  Range.prototype.getClientRects = (() => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} })) as unknown as Range['getClientRects']
  Range.prototype.getBoundingClientRect = () => ({ x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, bottom: 0, right: 0, toJSON: () => ({}) }) as DOMRect
}

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
  emit: vi.fn(),
}))

vi.mock('../lib/ipc', () => ({
  getFileDiffContents: vi.fn().mockResolvedValue({
    path: 'src/app.ts',
    status: 'M',
    oldText: 'const a = 1\nconst b = 2\n',
    newText: 'const a = 1\nconst b = 3\n',
    binary: false,
  }),
  getStagedDiffContents: vi.fn(),
  getUnstagedDiffContents: vi.fn(),
  getCommitFileContents: vi.fn(),
}))

const setMainViewMock = vi.fn()
vi.mock('../store/editorView', () => ({
  openFilePinned: vi.fn(),
  setMainView: (...args: unknown[]) => setMainViewMock(...args),
}))

vi.mock('./BreadcrumbBar', () => ({
  BreadcrumbBar: () => <div data-testid="breadcrumb" />,
}))

import { DiffEditor } from './DiffEditor'

const flush = () => new Promise(r => setTimeout(r, 20))

beforeEach(() => {
  clearReviewComments('t-1')
  setChatPrefillRequest(null)
  setMainViewMock.mockClear()
})

describe('DiffEditor inline code review', () => {
  test('adds an inline comment and sends formatted comments to the chat composer', async () => {
    const { container, getByText } = render(() => (
      <DiffEditor taskId="t-1" source={{ type: 'working' }} relativePath="src/app.ts" />
    ))
    await flush()

    // Click the header "Comment" button to open inline draft widget
    const commentBtn = getByText('Comment')
    await fireEvent.click(commentBtn)
    await flush()

    const ta = container.querySelector('[data-review-draft="true"] textarea') as HTMLTextAreaElement
    expect(ta).toBeTruthy()
    ta.value = 'Check edge case when b is 0'

    const addBtn = getByText('Add comment')
    await fireEvent.click(addBtn)
    await flush()

    expect(reviewCommentsForTask('t-1')).toHaveLength(1)
    expect(container.querySelector('[data-review-comment-id]')?.textContent).toContain('Check edge case when b is 0')

    // Send to chat
    const sendBtn = getByText('Send 1 comment to chat')
    await fireEvent.click(sendBtn)
    await flush()

    expect(setMainViewMock).toHaveBeenCalledWith('t-1', 'session')
    const req = chatPrefillRequest()
    expect(req?.mode).toBe('append')
    expect(req?.text).toContain('@src/app.ts')
    expect(req?.text).toContain('Check edge case when b is 0')
    expect(reviewCommentsForTask('t-1')).toHaveLength(0)
  })
})
