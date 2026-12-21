import { describe, test, expect, vi, beforeEach, afterEach } from 'vitest'
import { createSignal } from 'solid-js'
import { render, cleanup, fireEvent, screen } from '@solidjs/testing-library'
import { EditorView } from '@codemirror/view'
import { undo } from '@codemirror/commands'
import type { DictationTarget } from '../store/voice'

// The session composer is a dictation target while it is the one on screen,
// and dictated text goes in through the CodeMirror composer cleanly.
const mocks = vi.hoisted(() => ({
  targets: [] as DictationTarget[],
  register: vi.fn(),
  stopDictation: vi.fn(),
  sendMessage: vi.fn((..._args: unknown[]) => Promise.resolve(true)),
  voiceStateValue: 'idle' as 'idle' | 'recording' | 'transcribing',
  setVoiceStateRef: null as null | ((s: 'idle' | 'recording' | 'transcribing') => void),
  setOutsideComposerRef: null as null | ((v: boolean) => void),
  /** The session belongs to a task in a project, so the command palette can show. */
  withTask: false,
}))

vi.mock('../store/voice', async () => {
  const { createSignal: makeSignal } = await import('solid-js')
  const [vs, setVs] = makeSignal<'idle' | 'recording' | 'transcribing'>('idle')
  const [outside, setOutside] = makeSignal(false)
  mocks.setVoiceStateRef = (s) => { mocks.voiceStateValue = s; setVs(s) }
  mocks.setOutsideComposerRef = setOutside
  return {
    registerDictationTarget: (t: DictationTarget) => {
      mocks.register(t)
      mocks.targets.push(t)
      return () => { mocks.targets = mocks.targets.filter(x => x !== t) }
    },
    voiceState: vs,
    voiceAutoSend: () => false,
    showVoiceFloatingPill: () => vs() !== 'idle' && outside(),
    stopDictation: () => mocks.stopDictation(),
  }
})
vi.mock('./DictationControl', () => ({ DictationControl: (p: { available: boolean }) => <span data-testid="dictation" data-available={String(p.available)} /> }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(() => Promise.resolve(undefined)) }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => ({ label: 'main', onDragDropEvent: () => Promise.resolve(() => {}) }) }))
vi.mock('../lib/ipc', () => ({
  getTrustLevel: vi.fn(() => Promise.resolve('normal')),
  setTrustLevel: vi.fn(() => Promise.resolve()),
  listWorktreeFiles: vi.fn(() => Promise.resolve([])),
}))
vi.mock('../lib/markdown', () => ({ renderMarkdown: () => '', handleMarkdownLinkClick: vi.fn(), getWorktreePath: () => '' }))
vi.mock('../store/sessions', () => ({
  sendMessage: mocks.sendMessage, sendStep: vi.fn(), abortMessage: vi.fn(), steerSession: vi.fn(), clearOutputItems: vi.fn(),
  pendingApprovals: {}, approveToolUse: vi.fn(), denyToolUse: vi.fn(), answerQuestion: vi.fn(), respondToElicitation: vi.fn(),
  sessionCosts: {}, sessionTokens: {}, rateLimitFor: () => null, outputItems: {}, tryDrainSteps: vi.fn(),
  sessionById: (id: string) => ({ id, taskId: 't1', agentType: 'claude', accountId: null, model: null }),
  updateSessionModel: vi.fn(),
}))
vi.mock('../store/tasks', () => ({ taskById: (id: string) => (mocks.withTask ? { id, projectId: 'p1', worktreePath: '/wt' } : undefined) }))
vi.mock('../store/projects', () => ({ projectById: () => (mocks.withTask ? { id: 'p1', repoPath: '/repo' } : undefined) }))
vi.mock('../store/agents', () => ({ agents: [] }))
vi.mock('../store/commands', () => ({ primeSkills: vi.fn() }))
vi.mock('../store/editorView', () => ({ openFile: vi.fn(), setMainView: vi.fn() }))
vi.mock('../store/sideQuestion', () => ({ openSideQuestion: vi.fn() }))
vi.mock('./ModelSelector', () => ({ ModelSelector: () => null }))
vi.mock('./CommandPalette', () => ({ CommandPalette: (p: { query: string }) => <div data-testid="command-palette">{p.query}</div> }))
vi.mock('./FileMention', () => ({ FileMention: (p: { query: string }) => <div data-testid="file-mention">{p.query}</div> }))
vi.mock('./ImageViewer', () => ({ ImageViewer: () => null }))
vi.mock('./BlobImage', () => ({ BlobImage: () => null }))

import { MessageInput } from './MessageInput'
import { clearComposerState } from './ComposerEditor'
import { appendToDraft, loadDraftMessage, saveDraftMessage } from '../store/sessionDrafts'
import { setShowTaskBoard } from '../store/ui'
import { outputItems } from '../store/sessions'

const editor = (container: HTMLElement) => container.querySelector('[contenteditable="true"]') as HTMLElement
const cmView = (el: HTMLElement) => EditorView.findFromDOM(el)!
const docText = (el: HTMLElement) => cmView(el).state.doc.toString()
const target = () => mocks.targets[mocks.targets.length - 1]
const badges = (el: HTMLElement) => [...el.querySelectorAll<HTMLElement>('[data-mention]')].map(b => b.dataset.mention)

function setCmSelection(el: HTMLElement, anchor: number, head = anchor) {
  cmView(el).dispatch({ selection: { anchor, head } })
}

/** Replaces the document text as user typing would, caret at `cursorPos` (defaults to end). */
function typeIn(el: HTMLElement, text: string, cursorPos = text.length) {
  const view = cmView(el)
  view.dispatch({
    changes: { from: 0, to: view.state.doc.length, insert: text },
    selection: { anchor: cursorPos },
    userEvent: 'input.type',
  })
}

const saved = () => { vi.advanceTimersByTime(600); return loadDraftMessage('s1') }

beforeEach(() => {
  mocks.withTask = false
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  localStorage.clear()
  clearComposerState('s1')
  clearComposerState('s2')
  mocks.targets = []
  mocks.register.mockClear()
  mocks.stopDictation.mockClear()
  mocks.sendMessage.mockClear()
  mocks.setVoiceStateRef?.('idle')
  mocks.setOutsideComposerRef?.(false)
  setShowTaskBoard(false)
  window.getSelection()?.removeAllRanges()
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

describe('MessageInput as a dictation target', () => {
  test('mounting with a session registers its draft; unmounting unregisters', () => {
    const { unmount } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    expect(mocks.targets.map(t => t.draftId)).toEqual(['s1'])
    unmount()
    expect(mocks.targets).toEqual([])
  })

  test('switching session swaps the registration', () => {
    const [sid, setSid] = createSignal<string | null>('s1')
    render(() => <MessageInput sessionId={sid()} isRunning={false} />)
    setSid('s2')
    expect(mocks.targets.map(t => t.draftId)).toEqual(['s2'])
  })

  test('a composer with no session cannot be typed in, so it is not a target and its mic is unavailable', () => {
    render(() => <MessageInput sessionId={null} isRunning={false} />)
    expect(mocks.targets).toEqual([])
    expect(screen.getByTestId('dictation').dataset.available).toBe('false')
  })

  test('with a session its mic is available', () => {
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    expect(screen.getByTestId('dictation').dataset.available).toBe('true')
  })

  test('hidden behind the task board it is not a target; back in view it is again', () => {
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    setShowTaskBoard(true)
    expect(mocks.targets).toEqual([])
    setShowTaskBoard(false)
    expect(mocks.targets.map(t => t.draftId)).toEqual(['s1'])
  })

  test('insert appends to the draft with a space, does not focus the input, and saves the draft', () => {
    saveDraftMessage('s1', 'hello')
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    expect(docText(el)).toBe('hello')
    target().insert('world')
    expect(docText(el)).toBe('hello world')
    expect(document.activeElement).not.toBe(el)
    expect(saved()).toBe('hello world')
  })

  test('badges survive an append, in place and in order', () => {
    saveDraftMessage('s1', 'see @src/a.ts and @src/b.ts ')
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    expect(badges(el)).toEqual(['src/a.ts', 'src/b.ts'])
    target().insert('please')
    expect(badges(el)).toEqual(['src/a.ts', 'src/b.ts'])
    expect(saved()).toBe('see @src/a.ts and @src/b.ts please')
  })

  test('focused with a caret between two badges: text goes in at the caret, both badges stay, caret after it', () => {
    saveDraftMessage('s1', '@src/a.ts fix @src/b.ts ')
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    // Caret right after "@src/a.ts fix" (offset 13)
    setCmSelection(el, 13)
    target().insert('this now')
    expect(badges(el)).toEqual(['src/a.ts', 'src/b.ts'])
    expect(saved()).toBe('@src/a.ts fix this now @src/b.ts ')
    expect(document.activeElement).toBe(el)
    const sel = cmView(el).state.selection.main
    expect(sel.empty).toBe(true)
    expect(sel.head).toBe('@src/a.ts fix this now'.length)
  })
})

describe('dictated text is plain text, inserted in place', () => {
  test('a typed email stays text: no badge appears and the take is appended', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    typeIn(el, 'ping me@x.com')
    el.blur()
    target().insert('later')
    expect(badges(el)).toEqual([])
    expect(docText(el)).toBe('ping me@x.com later')
    expect(saved()).toBe('ping me@x.com later')
  })

  test('an @ inside the take never becomes a badge', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    target().insert('ask @john about it')
    expect(badges(el)).toEqual([])
    expect(docText(el)).toBe('ask @john about it')
  })

  test('with the mention popover open on a half-typed @sr, the take closes it as typing a space would', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'fix @sr')
    expect(screen.getByTestId('file-mention').textContent).toBe('sr')
    target().insert('please')
    expect(screen.queryByTestId('file-mention')).toBeNull()
    expect(badges(el)).toEqual([])
    expect(saved()).toBe('fix @sr please')
  })

  test('unfocused: appends, and leaves focus and the selection where they were', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    typeIn(el, 'hello')
    const other = document.createElement('textarea')
    document.body.appendChild(other)
    other.focus()
    const outside = document.createElement('p')
    outside.textContent = 'elsewhere'
    document.body.appendChild(outside)
    const range = document.createRange()
    range.setStart(outside.firstChild!, 3)
    range.collapse(true)
    window.getSelection()!.removeAllRanges()
    window.getSelection()!.addRange(range)
    target().insert('world')
    expect(docText(el)).toBe('hello world')
    expect(document.activeElement).toBe(other)
    const sel = window.getSelection()!
    expect([sel.anchorNode, sel.anchorOffset]).toEqual([outside.firstChild, 3])
    other.remove(); outside.remove()
  })

  test('a non-collapsed selection is replaced by the take', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'fix the bug')
    setCmSelection(el, 4, 7)
    target().insert('a')
    expect(docText(el)).toBe('fix a bug')
    expect(saved()).toBe('fix a bug')
  })
})

describe('a take saved to the draft of a chat the composer is not showing', () => {
  test('lands in the in-memory draft too, so switching back shows it and storage agrees', () => {
    const [sid, setSid] = createSignal('s1')
    const { container } = render(() => <MessageInput sessionId={sid()} isRunning={false} />)
    typeIn(editor(container), 'a')
    setSid('s2')
    appendToDraft('s1', 'b')
    setSid('s1')
    expect(docText(editor(container))).toBe('a b')
    expect(saved()).toBe('a b')
  })

  test('same when that draft was empty in memory', () => {
    const [sid, setSid] = createSignal('s1')
    const { container } = render(() => <MessageInput sessionId={sid()} isRunning={false} />)
    typeIn(editor(container), 'a')
    typeIn(editor(container), '')
    setSid('s2')
    appendToDraft('s1', 'b')
    setSid('s1')
    expect(docText(editor(container))).toBe('b')
    expect(saved()).toBe('b')
  })

  test('a chat this composer never opened still gets the stored draft', () => {
    render(() => <MessageInput sessionId="s2" isRunning={false} />)
    saveDraftMessage('s9', 'x')
    appendToDraft('s9', 'y')
    expect(loadDraftMessage('s9')).toBe('x y')
  })
})

describe('the caret offset the composer reads', () => {
  test('one line: a half-typed @mention before the caret opens the popover with its query', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'see @src/ma', 11)
    expect(screen.getByTestId('file-mention').textContent).toBe('src/ma')
    // Caret moved back before the @: no mention query.
    setCmSelection(el, 3)
    expect(screen.queryByTestId('file-mention')).toBeNull()
  })

  test('several lines: the query is read at the caret on the last line', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'first\nfix @sr')
    expect(screen.getByTestId('file-mention').textContent).toBe('sr')
  })

  test('several lines: a caret on an earlier line reads that line', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'a @x\nb\nc', 4)
    expect(screen.getByTestId('file-mention').textContent).toBe('x')
  })

  test('ArrowUp in an empty composer, caret at the start, edits the last unsent message', () => {
    const items = outputItems as Record<string, unknown[]>
    items.s1 = [{ kind: 'userMessage', text: 'previous ask' }]
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    setCmSelection(el, 0)
    fireEvent.keyDown(el, { key: 'ArrowUp' })
    expect(docText(el)).toBe('previous ask')
    delete items.s1
  })

  test('ArrowUp with text in the composer does not', () => {
    const items = outputItems as Record<string, unknown[]>
    items.s1 = [{ kind: 'userMessage', text: 'previous ask' }]
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'draft', 0)
    fireEvent.keyDown(el, { key: 'ArrowUp' })
    expect(docText(el)).toBe('draft')
    delete items.s1
  })
})

describe('unfocused insert lands at the end of what is shown', () => {
  test('after a second line, the take joins that line', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    typeIn(el, 'line1\nline2')
    el.blur()
    target().insert('take')
    expect(docText(el)).toBe('line1\nline2 take')
    expect(saved()).toBe('line1\nline2 take')
  })

  test('an empty last line: the take fills that line with no leading space', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    typeIn(el, 'line1\n')
    el.blur()
    target().insert('take')
    expect(docText(el)).toBe('line1\ntake')
    expect(saved()).toBe('line1\ntake')
  })

  test('a trailing badge: the take follows it with a space', () => {
    saveDraftMessage('s1', 'see @src/a.ts')
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    target().insert('now')
    expect(badges(el)).toEqual(['src/a.ts'])
    expect(saved()).toBe('see @src/a.ts now')
  })
})

describe('a focused take is one undo step, like a paste', () => {
  test('Cmd+Z undoes the dictated take in one step', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'fix')
    target().insert('it')
    expect(docText(el)).toBe('fix it')
    expect(saved()).toBe('fix it')
    expect(undo(cmView(el))).toBe(true)
    expect(docText(el)).toBe('fix')
  })

  test('unfocused insert does not steal focus', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    typeIn(el, 'fix')
    el.blur()
    target().insert('it')
    expect(document.activeElement).not.toBe(el)
    expect(saved()).toBe('fix it')
  })
})

describe('a take never opens the mention or command popover', () => {
  beforeEach(() => {
    mocks.withTask = true
  })

  test('typing / does open the command palette these tests watch', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, '/pl')
    expect(screen.getByTestId('command-palette')).toBeTruthy()
  })

  test('a focused take that starts with / opens no command palette', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    setCmSelection(el, 0)
    target().insert('/review')
    expect(screen.queryByTestId('command-palette')).toBeNull()
    expect(saved()).toBe('/review')
  })

  test('a focused take ending in an @word opens no mention popover', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    setCmSelection(el, 0)
    target().insert('ask @john')
    expect(screen.queryByTestId('file-mention')).toBeNull()
    expect(saved()).toBe('ask @john')
  })

  test('once the user moves the caret after a take, the popovers follow it again', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    setCmSelection(el, 0)
    target().insert('ask @john')
    setCmSelection(el, 8)
    expect(screen.getByTestId('file-mention').textContent).toBe('joh')
  })

  test('once the user types after a take, the popovers follow it again', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    setCmSelection(el, 0)
    target().insert('/review')
    typeIn(el, '/reviewx')
    expect(screen.getByTestId('command-palette').textContent).toBe('/reviewx')
  })

  test('a take closes a mention popover the user had open', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, 'fix @sr')
    expect(screen.getByTestId('file-mention')).toBeTruthy()
    target().insert('@john')
    expect(screen.queryByTestId('file-mention')).toBeNull()
    expect(saved()).toBe('fix @sr @john')
  })

  test('a take that makes the input /plan + space is text, not the plan-mode shortcut', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    el.focus()
    typeIn(el, ' ', 0)
    target().insert('/plan')
    expect(docText(el)).toBe('/plan ')
    expect(saved()).toBe('/plan ')
  })
})

describe('dictation control placement and send-while-dictating', () => {
  test('places DictationControl directly next to the Send button', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const dictationEl = screen.getByTestId('dictation')
    const sendBtn = container.querySelector('button[title="Send (Enter)"]') as HTMLButtonElement
    expect(sendBtn).toBeTruthy()
    expect(dictationEl.nextElementSibling).toBe(sendBtn)
  })

  test('enables Send while dictating and auto-sends once a non-empty transcript arrives', async () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const sendBtn = container.querySelector('button[title="Send (Enter)"]') as HTMLButtonElement
    expect(sendBtn.disabled).toBe(true)

    mocks.setVoiceStateRef!('recording')
    expect(sendBtn.disabled).toBe(false)

    // Clicking Send stops recording and waits for transcription
    fireEvent.click(sendBtn)
    expect(mocks.stopDictation).toHaveBeenCalledTimes(1)
    expect(mocks.sendMessage).not.toHaveBeenCalled()

    // Transcript arrives and state transitions to idle -> automatically sends
    mocks.setVoiceStateRef!('idle')
    target().insert('deploy to production')
    await Promise.resolve()
    expect(mocks.sendMessage).toHaveBeenCalledTimes(1)
    expect(mocks.sendMessage.mock.calls[0][1]).toBe('deploy to production')
  })

  test('does not send if dictation finishes empty after clicking Send', async () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const sendBtn = container.querySelector('button[title="Send (Enter)"]') as HTMLButtonElement

    mocks.setVoiceStateRef!('recording')
    fireEvent.click(sendBtn)
    expect(mocks.stopDictation).toHaveBeenCalledTimes(1)

    // Take dropped / empty -> returns to idle with empty input
    mocks.setVoiceStateRef!('idle')
    await Promise.resolve()
    expect(mocks.sendMessage).not.toHaveBeenCalled()

    // A later normal dictation must NOT auto-send (pending send was disarmed)
    target().insert('just drafting')
    await Promise.resolve()
    expect(mocks.sendMessage).not.toHaveBeenCalled()
  })

  test('autoSend option on insert immediately sends non-empty dictated message', async () => {
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    target().insert('run the tests', { autoSend: true })
    await Promise.resolve()
    expect(mocks.sendMessage).toHaveBeenCalledTimes(1)
    expect(mocks.sendMessage.mock.calls[0][1]).toBe('run the tests')
  })

  test('keeps Send disabled when dictating outside the composer (e.g. terminal or search box)', () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const sendBtn = container.querySelector('button[title="Send (Enter)"]') as HTMLButtonElement
    mocks.setOutsideComposerRef!(true)
    mocks.setVoiceStateRef!('recording')
    expect(sendBtn.disabled).toBe(true)
  })
})
