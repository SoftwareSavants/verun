import { describe, test, expect, vi } from 'vitest'
import { createSignal } from 'solid-js'
import { render, fireEvent, cleanup, screen } from '@solidjs/testing-library'
import { CommitComposer } from './CommitComposer'

describe('<CommitComposer />', () => {
  test('Commit button disabled when worktree is fully clean', () => {
    cleanup()
    const { getByText } = render(() => (
      <CommitComposer
        taskId="t1"
        canCommit={false}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={() => Promise.resolve()}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    expect((getByText('Commit') as HTMLButtonElement).disabled).toBe(true)
  })

  test('Commit button enabled when canCommit is true and message is non-empty', async () => {
    cleanup()
    const onCommit = vi.fn().mockResolvedValue(undefined)
    const { getByText, getByPlaceholderText } = render(() => (
      <CommitComposer
        taskId="t1"
        canCommit={true}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={onCommit}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    const ta = getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    fireEvent.input(ta, { target: { value: 'feat: thing' } })
    fireEvent.click(getByText('Commit'))
    expect(onCommit).toHaveBeenCalledWith('feat: thing')
  })

  test('draft message persists per task in localStorage', () => {
    cleanup()
    localStorage.removeItem('verun:changes:msg:t-A')
    const view1 = render(() => (
      <CommitComposer
        taskId="t-A"
        canCommit={true}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={() => Promise.resolve()}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    const ta = view1.getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    fireEvent.input(ta, { target: { value: 'wip' } })
    expect(localStorage.getItem('verun:changes:msg:t-A')).toBe('wip')

    cleanup()
    const view2 = render(() => (
      <CommitComposer
        taskId="t-A"
        canCommit={true}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={() => Promise.resolve()}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    const ta2 = view2.getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    expect(ta2.value).toBe('wip')
  })

  test('Cmd+Enter submits when canCommit and message is non-empty', () => {
    cleanup()
    const onCommit = vi.fn().mockResolvedValue(undefined)
    const { getByPlaceholderText } = render(() => (
      <CommitComposer
        taskId="t-cmd"
        canCommit={true}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={onCommit}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    const ta = getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    fireEvent.input(ta, { target: { value: 'msg' } })
    fireEvent.keyDown(ta, { key: 'Enter', metaKey: true })
    expect(onCommit).toHaveBeenCalledWith('msg')
  })

  test('switching task while async commit is in flight does not wipe the newly selected task draft', async () => {
    cleanup()
    localStorage.setItem('verun:changes:msg:t-1', 'first draft')
    localStorage.setItem('verun:changes:msg:t-2', 'second draft')
    let resolveCommit!: () => void
    const onCommit = vi.fn(() => new Promise<void>(r => { resolveCommit = r }))
    const [tid, setTid] = createSignal('t-1')
    const { getByText, getByPlaceholderText } = render(() => (
      <CommitComposer
        taskId={tid()}
        canCommit={true}
        canAmend={false}
        amendDefaultMessage=""
        onCommit={onCommit}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    fireEvent.click(getByText('Commit'))
    setTid('t-2')
    resolveCommit()
    await Promise.resolve()
    await Promise.resolve()

    const ta = getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    expect(ta.value).toBe('second draft')
    expect(localStorage.getItem('verun:changes:msg:t-2')).toBe('second draft')
    expect(localStorage.getItem('verun:changes:msg:t-1')).toBeNull()
  })

  test('entering amend mode does not overwrite saved draft in localStorage and Escape cancels cleanly', () => {
    cleanup()
    localStorage.setItem('verun:changes:msg:t-amend', 'wip draft')
    const { container, getByPlaceholderText } = render(() => (
      <CommitComposer
        taskId="t-amend"
        canCommit={true}
        canAmend={true}
        amendDefaultMessage="prev commit subject"
        onCommit={() => Promise.resolve()}
        onCommitAndPush={() => Promise.resolve()}
        onAmend={() => Promise.resolve()}
      />
    ))
    // Open chevron menu and click Amend last commit (ContextMenu renders in a Portal)
    const buttons = container.querySelectorAll('button')
    fireEvent.click(buttons[buttons.length - 1])
    fireEvent.click(screen.getByText('Amend last commit'))

    const ta = getByPlaceholderText(/commit message/i) as HTMLTextAreaElement
    expect(ta.value).toBe('prev commit subject')
    // Saved draft in localStorage must NOT be overwritten by amend message
    expect(localStorage.getItem('verun:changes:msg:t-amend')).toBe('wip draft')

    const esc = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
    const stopSpy = vi.spyOn(esc, 'stopPropagation')
    ta.dispatchEvent(esc)
    expect(stopSpy).toHaveBeenCalled()
    expect(ta.value).toBe('wip draft')
  })
})
