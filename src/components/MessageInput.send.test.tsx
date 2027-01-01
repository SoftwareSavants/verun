import { describe, test, expect, vi, beforeEach, afterEach } from 'vitest'
import { createSignal } from 'solid-js'
import { render, cleanup, fireEvent, screen } from '@solidjs/testing-library'

// Sending empties what it sends from: the composer, the plan panel, the step
// queue. When the session's account stops the send (the store's sendMessage
// resolves false after showing its toast and taking the message out of the
// chat), the only copy of what the user wrote would be gone, so every one of
// them gives it back.
const mocks = vi.hoisted(() => ({
  sendMessage: vi.fn(),
  sendStep: vi.fn(),
  createSession: vi.fn(),
  setMainView: vi.fn(),
  forkInTask: vi.fn(),
  appendLocalSystemMessage: vi.fn(),
  renameSessionTitle: vi.fn(),
  updateSessionModel: vi.fn(),
  getSessionContextUsage: vi.fn(),
  getMcpStatus: vi.fn(),
  /** What the store has for the composer's session `s1`; `undefined` when it has none. */
  session: undefined as { id: string; taskId: string; agentType: string; accountId: string | null; model: string | null } | undefined,
  planText: '# Plan\n\nDo the thing',
  writePlanFile: vi.fn((..._args: unknown[]) => Promise.resolve()),
  approveToolUse: vi.fn((..._args: unknown[]) => Promise.resolve()),
  denyToolUse: vi.fn((..._args: unknown[]) => Promise.resolve()),
  pendingApprovals: {} as Record<string, unknown[]>,
  setup: { running: false, failed: false, queued: {} as Record<string, unknown> },
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn((command: string) => Promise.resolve(command === 'read_text_file' ? mocks.planText : undefined)),
}))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => ({ label: 'main' }) }))
vi.mock('../lib/ipc', () => ({
  voiceSetTarget: vi.fn(() => Promise.resolve()),
  getTrustLevel: vi.fn(() => Promise.resolve('normal')),
  setTrustLevel: vi.fn(() => Promise.resolve()),
  listWorktreeFiles: vi.fn(() => Promise.resolve([])),
  uploadAttachment: vi.fn(() => Promise.resolve({ hash: 'h-1', mime: 'image/png', size: 3 })),
  addStep: vi.fn(),
  deleteStep: vi.fn(),
  getSessionContextUsage: mocks.getSessionContextUsage,
  getMcpStatus: mocks.getMcpStatus,
  writePlanFile: mocks.writePlanFile,
}))
vi.mock('../lib/markdown', () => ({ renderMarkdown: () => '', handleMarkdownLinkClick: vi.fn(), getWorktreePath: () => '' }))
vi.mock('../store/fork', () => ({
  forkInTask: mocks.forkInTask,
}))
vi.mock('../store/sessions', () => ({
  sendMessage: mocks.sendMessage,
  sendStep: mocks.sendStep,
  abortMessage: vi.fn(),
  steerSession: vi.fn(),
  createSession: mocks.createSession,
  clearOutputItems: vi.fn(),
  appendLocalSystemMessage: mocks.appendLocalSystemMessage,
  renameSessionTitle: mocks.renameSessionTitle,
  pendingApprovals: mocks.pendingApprovals,
  approveToolUse: mocks.approveToolUse,
  denyToolUse: mocks.denyToolUse,
  answerQuestion: vi.fn(),
  sessionCosts: { s1: 3.5 },
  sessionTokens: { s1: { input: 1000, output: 500, cacheRead: 2000, cacheWrite: 0 } },
  rateLimitFor: () => null,
  outputItems: { s1: [{ kind: 'text', text: 'Last answer from Claude' }] },
  tryDrainSteps: vi.fn(),
  sessionById: () => mocks.session,
  updateSessionModel: mocks.updateSessionModel,
}))
vi.mock('../store/tasks', () => ({ taskById: () => undefined }))
vi.mock('../store/projects', () => ({ projectById: () => undefined }))
vi.mock('../store/agents', () => ({
  agents: [
    {
      id: 'claude',
      models: [
        { id: 'claude-opus-5-5', label: 'Claude Opus 5.5', description: '' },
        { id: 'claude-sonnet-5', label: 'Claude Sonnet 5', description: '' },
      ],
    },
  ],
}))
vi.mock('../store/commands', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../store/commands')>()
  return { ...actual, primeSkills: vi.fn() }
})
vi.mock('../store/editorView', () => ({ openFile: vi.fn(), setMainView: mocks.setMainView }))
vi.mock('../store/sideQuestion', () => ({ openSideQuestion: vi.fn() }))
vi.mock('../store/setup', () => ({
  isSetupRunning: () => mocks.setup.running,
  setupFailed: () => mocks.setup.failed,
  queueMessage: vi.fn(),
  queuedMessages: mocks.setup.queued,
  clearQueuedMessage: vi.fn(),
}))
vi.mock('./ModelSelector', () => ({ ModelSelector: () => null }))
vi.mock('./CommandPalette', () => ({ CommandPalette: () => null }))
vi.mock('./FileMention', () => ({ FileMention: () => null }))
vi.mock('./ImageViewer', () => ({ ImageViewer: () => null }))
vi.mock('./BlobImage', () => ({ BlobImage: () => null }))

import { EditorView } from '@codemirror/view'
import { MessageInput } from './MessageInput'
import { setPlanFilePathForSession, planFilePathForSession, setPlanModeForSession, planModeForSession } from '../store/sessionContext'
import { editPlan, planApproved, planDocKey, planReview } from '../store/planReview'
import { addMarkdownComment, clearMarkdownComments, markdownCommentsForDoc } from '../store/markdownComments'
import { addStep, clearSteps, getSteps } from '../store/steps'
import { selectedSessionForTask } from '../store/taskContext'
import { setSelectedTaskId, setToasts, toasts } from '../store/ui'

const PLAN_PATH = '/tmp/plan.md'

/** The composer's editable element. */
const editor = (container: HTMLElement) => container.querySelector('[contenteditable="true"]') as HTMLElement

function type(el: HTMLElement, text: string) {
  el.textContent = text
  fireEvent.input(el)
}

function enter(container: HTMLElement, init: KeyboardEventInit = {}) {
  fireEvent.keyDown(editor(container), { key: 'Enter', ...init })
}

/** Pastes a screenshot into the composer, which uploads it and keeps its ref. */
async function pasteImage(container: HTMLElement) {
  const file = new File([new Uint8Array([1, 2, 3])], 'shot.png', { type: 'image/png' })
  fireEvent.paste(editor(container), {
    clipboardData: { items: [{ kind: 'file', type: 'image/png', getAsFile: () => file }], getData: () => '' },
  })
  await flush()
}

const previews = (container: HTMLElement) =>
  container.querySelectorAll('[data-image-ref], button[title="Open image"]').length

/** The plan viewer's Approve / Send button, which sits next to its "Request changes..." field. */
const viewerButton = () => screen.getByPlaceholderText('Request changes...').parentElement!.querySelector('button') as HTMLButtonElement

/** Types in a plan field and presses Enter in it, focused as it is for a user. */
function submitField(placeholder: string, text: string) {
  const field = screen.getByPlaceholderText(placeholder) as HTMLInputElement
  field.focus()
  fireEvent.input(field, { target: { value: text } })
  fireEvent.keyDown(field, { key: 'Enter' })
}

async function flush() {
  await Promise.resolve()
  await Promise.resolve()
  await new Promise(r => setTimeout(r, 0))
}

beforeEach(() => {
  localStorage.clear()
  mocks.sendMessage.mockReset()
  mocks.sendStep.mockReset()
  mocks.createSession.mockReset()
  mocks.setMainView.mockReset()
  mocks.session = { id: 's1', taskId: 't1', agentType: 'claude', accountId: null, model: null }
  mocks.planText = '# Plan\n\nDo the thing'
  mocks.setup.running = false
  mocks.setup.failed = false
  for (const key of Object.keys(mocks.setup.queued)) delete mocks.setup.queued[key]
  setSelectedTaskId(null)
  setPlanFilePathForSession('s1', null)
  setPlanModeForSession('s1', false)
  clearSteps('s1')
  planApproved('s1')
  clearMarkdownComments('t1')
  delete mocks.pendingApprovals.s1
  mocks.writePlanFile.mockReset().mockResolvedValue(undefined)
  mocks.approveToolUse.mockClear()
  mocks.denyToolUse.mockClear()
})

afterEach(() => cleanup())

describe('MessageInput send', () => {
  test('a sent message empties the composer', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    type(editor(container), 'Fix the bug')
    enter(container)
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith('s1', 'Fix the bug', undefined, undefined, false, true, false)
    expect(editor(container).textContent).toBe('')
  })

  test('a message the account stopped comes back to the composer', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    type(editor(container), 'Fix the bug')
    enter(container)
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledOnce()
    expect(editor(container).textContent).toBe('Fix the bug')
  })

  test('the attachments come back with it', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), 'See this')
    await pasteImage(container)
    expect(previews(container)).toBe(1)

    enter(container)
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith('s1', 'See this [Image #1]', [{ hash: 'h-1', mimeType: 'image/png', name: 'shot.png', size: 3 }], undefined, false, true, false)
    expect(editor(container).textContent).toContain('See this')
    expect(previews(container)).toBe(1)
  })

  test('attachments sent without any text come back as well', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await pasteImage(container)

    enter(container)
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledOnce()
    expect(previews(container)).toBe(1)
  })

  test('attachments of a message that was sent do not come back', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), 'See this')
    await pasteImage(container)

    enter(container)
    await flush()

    expect(previews(container)).toBe(0)
  })

  test('what was typed while the send was out is kept, after the message that came back', async () => {
    let finish!: (sent: boolean) => void
    mocks.sendMessage.mockReturnValue(new Promise<boolean>(resolve => { finish = resolve }))
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), 'Fix the bug')
    enter(container)
    expect(editor(container).textContent).toBe('')

    type(editor(container), 'and add a test')
    finish(false)
    await flush()

    expect(EditorView.findFromDOM(editor(container))!.state.doc.toString()).toBe('Fix the bug\nand add a test')
  })

  test('the message goes back to its own session if the user moved to another one meanwhile', async () => {
    let finish!: (sent: boolean) => void
    mocks.sendMessage.mockReturnValue(new Promise<boolean>(resolve => { finish = resolve }))
    const [sessionId, setSessionId] = createSignal('s1')
    const { container } = render(() => <MessageInput sessionId={sessionId()} isRunning={false} />)
    type(editor(container), 'Fix the bug')
    enter(container)

    setSessionId('s2')
    finish(false)
    await flush()
    // The other session's composer is not given someone else's message.
    expect(editor(container).textContent).toBe('')

    setSessionId('s1')
    await flush()
    expect(editor(container).textContent).toBe('Fix the bug')
  })

  test('the plan panel the send dismissed comes back when the account stopped it', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    type(editor(container), 'Looks fine, but use sqlite')
    enter(container)
    await flush()

    expect(planFilePathForSession('s1')).toBe(PLAN_PATH)
  })

  test('a message that was sent dismisses the plan panel, as before', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    setPlanFilePathForSession('s1', PLAN_PATH)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    type(editor(container), 'Looks fine, but use sqlite')
    enter(container)
    await flush()

    expect(planFilePathForSession('s1')).toBeNull()
  })
})

describe('MessageInput plan viewer', () => {
  test('approving the plan keeps the plan and plan mode when the account stopped the send', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    setPlanModeForSession('s1', true)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.click(viewerButton())
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith('s1', 'The plan is approved. Please implement it now.', undefined, undefined, false)
    expect(planFilePathForSession('s1')).toBe(PLAN_PATH)
    expect(planModeForSession('s1')).toBe(true)
    // Still there to approve again.
    expect(viewerButton().disabled).toBe(false)
  })

  test('approving the plan clears it and leaves plan mode when the send went out', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    setPlanFilePathForSession('s1', PLAN_PATH)
    setPlanModeForSession('s1', true)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.click(viewerButton())
    await flush()

    expect(planFilePathForSession('s1')).toBeNull()
    expect(planModeForSession('s1')).toBe(false)
  })

  test('changes asked for come back with the plan when the account stopped the send', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    setPlanModeForSession('s1', true)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.input(screen.getByPlaceholderText('Request changes...'), { target: { value: 'use sqlite' } })
    fireEvent.click(viewerButton())
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith('s1', 'use sqlite', undefined, undefined, true)
    expect(planFilePathForSession('s1')).toBe(PLAN_PATH)
    expect((screen.getByPlaceholderText('Request changes...') as HTMLInputElement).value).toBe('use sqlite')
  })

  test('changes asked for are cleared with the plan when the send went out', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    setPlanFilePathForSession('s1', PLAN_PATH)
    setPlanModeForSession('s1', true)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.input(screen.getByPlaceholderText('Request changes...'), { target: { value: 'use sqlite' } })
    fireEvent.click(viewerButton())
    await flush()

    expect(planFilePathForSession('s1')).toBeNull()
    expect(screen.queryByPlaceholderText('Request changes...')).toBeNull()
  })

  const comment = () => addMarkdownComment({
    taskId: 't1', docKey: planDocKey('s1'), displayPath: 'the plan', section: 'Plan', quote: 'Do the thing', body: 'Which thing?',
  })
  const comments = () => markdownCommentsForDoc('t1', planDocKey('s1'))
  const liveApproval = () => {
    mocks.pendingApprovals.s1 = [{
      requestId: 'r1', sessionId: 's1', toolName: 'ExitPlanMode',
      toolInput: { plan: mocks.planText, planFilePath: PLAN_PATH },
    }]
  }

  test('comments send the plan back together with the note', async () => {
    liveApproval()
    comment()
    render(() => <MessageInput sessionId="s1" isRunning={true} />)
    await flush()
    expect(viewerButton().textContent).toContain('Send 1 comment')

    submitField('Request changes...', 'use sqlite')
    await flush()

    const [requestId, sessionId, message] = mocks.denyToolUse.mock.calls[0]
    expect([requestId, sessionId]).toEqual(['r1', 's1'])
    for (const part of ['> Do the thing', 'Which thing?', 'use sqlite']) expect(message).toContain(part)
    expect(mocks.approveToolUse).not.toHaveBeenCalled()
    expect(comments()).toEqual([])
  })

  test('comments stay when the account stopped the send', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    comment()
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()
    fireEvent.click(viewerButton())
    await flush()
    expect(comments()).toHaveLength(1)
    expect(viewerButton().textContent).toContain('Send 1 comment')
  })

  test('approving an edited plan saves it and runs the edited one', async () => {
    liveApproval()
    render(() => <MessageInput sessionId="s1" isRunning={true} />)
    await flush()
    editPlan('s1', '# Plan\n\nDo it better')
    fireEvent.click(viewerButton())
    await flush()
    expect(mocks.writePlanFile).toHaveBeenCalledWith('s1', PLAN_PATH, '# Plan\n\nDo it better')
    expect(mocks.approveToolUse).toHaveBeenCalledWith('r1', 's1', { plan: '# Plan\n\nDo it better', planFilePath: PLAN_PATH })
  })

  test('approving a plan as it is changes nothing about it', async () => {
    liveApproval()
    render(() => <MessageInput sessionId="s1" isRunning={true} />)
    await flush()
    fireEvent.click(viewerButton())
    await flush()
    expect(mocks.writePlanFile).not.toHaveBeenCalled()
    expect(mocks.approveToolUse).toHaveBeenCalledWith('r1', 's1', undefined)
  })

  test('the agent gets the edited text itself when the file cannot be written', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    mocks.writePlanFile.mockRejectedValue(new Error('denied'))
    setPlanFilePathForSession('s1', PLAN_PATH)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()
    editPlan('s1', 'Do it better')
    fireEvent.click(viewerButton())
    await flush()
    expect(mocks.sendMessage.mock.calls[0][1]).toContain('Do it better')
  })

  test('another session\'s plan never becomes this one\'s', async () => {
    setPlanFilePathForSession('s1', PLAN_PATH)
    const [sid, setSid] = createSignal('s1')
    render(() => <MessageInput sessionId={sid()} isRunning={false} />)
    setSid('s2')
    await flush()
    expect(planReview('s2')).toBeUndefined()
    expect(screen.queryByPlaceholderText('Request changes...')).toBeNull()
  })
})

describe('MessageInput plan response', () => {
  // An empty plan file leaves the small "Plan ready" panel instead of the viewer.
  beforeEach(() => { mocks.planText = '' })

  test('approving keeps the panel and plan mode when the account stopped the send', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    setPlanModeForSession('s1', true)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.click(screen.getByRole('button', { name: /^Approve/ }))
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledOnce()
    expect(planFilePathForSession('s1')).toBe(PLAN_PATH)
    expect(planModeForSession('s1')).toBe(true)
    expect(screen.getByText('Plan ready')).toBeTruthy()
  })

  test('the changes asked for come back when the account stopped the send', async () => {
    mocks.sendMessage.mockResolvedValue(false)
    setPlanFilePathForSession('s1', PLAN_PATH)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    submitField('Ask for changes...', 'use sqlite')
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith('s1', 'use sqlite', undefined, undefined, true)
    expect((screen.getByPlaceholderText('Ask for changes...') as HTMLInputElement).value).toBe('use sqlite')
  })

  test('the changes asked for are cleared when the send went out', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    setPlanFilePathForSession('s1', PLAN_PATH)
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    submitField('Ask for changes...', 'use sqlite')
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledOnce()
    expect((screen.getByPlaceholderText('Ask for changes...') as HTMLInputElement).value).toBe('')
  })
})

describe('MessageInput step queue', () => {
  test('Cmd+Enter hands the first step to sendStep, which keeps it when the account stops it', async () => {
    mocks.sendStep.mockResolvedValue(false)
    addStep({ sessionId: 's1', message: 'run the tests', armed: false })
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    enter(container, { metaKey: true })
    await flush()

    expect(mocks.sendStep).toHaveBeenCalledOnce()
    expect(mocks.sendStep.mock.calls[0][0]).toMatchObject({ sessionId: 's1', message: 'run the tests' })
    // The mocked sendStep restores nothing; the step left the queue for the send.
    expect(getSteps('s1')).toEqual([])
  })
})

describe('MessageInput queued prompt note', () => {
  const queue = () => {
    mocks.setup.queued.t1 = { sessionId: 's1', message: 'Fix the bug' }
    setSelectedTaskId('t1')
  }

  test('says it will send when setup completes while setup runs', () => {
    queue()
    mocks.setup.running = true
    render(() => <MessageInput sessionId="s1" isRunning={false} />)

    expect(screen.getByText(/will send when setup completes/)).toBeTruthy()
  })

  test('says it was not sent once setup is over, for a prompt the account stopped', () => {
    queue()
    render(() => <MessageInput sessionId="s1" isRunning={false} />)

    expect(screen.queryByText(/will send when setup completes/)).toBeNull()
    expect(screen.getByText('Not sent. Prompt saved; once the account works, edit it to send.')).toBeTruthy()
  })

  test('keeps the setup-failed note when setup failed', () => {
    queue()
    mocks.setup.failed = true
    render(() => <MessageInput sessionId="s1" isRunning={false} />)

    expect(screen.getByText('Setup failed. Prompt saved; retry setup or edit it.')).toBeTruthy()
  })
})

// /new-session starts a session like the one it is typed in: the same harness
// and the same account, explicitly, so a project that moves to another account
// later does not move it. Without a session to copy the project decides.
describe('MessageInput /new-session', () => {
  async function run(container: HTMLElement) {
    // The trailing space closes the command palette, which would take the Enter.
    type(editor(container), '/new-session ')
    enter(container)
    await flush()
  }

  beforeEach(() => {
    setSelectedTaskId('t1')
    setToasts([])
    mocks.createSession.mockResolvedValue({ id: 's-new' })
  })

  test('starts the new session on the account of this one', async () => {
    mocks.session = { id: 's1', taskId: 't1', agentType: 'codex', accountId: 'a1', model: 'gpt-5' }
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    await run(container)

    expect(mocks.createSession).toHaveBeenCalledOnce()
    expect(mocks.createSession).toHaveBeenCalledWith('t1', 'codex', undefined, { kind: 'account', id: 'a1' })
  })

  test('a session on Default starts the new one on Default, whatever the project uses', async () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    await run(container)

    expect(mocks.createSession).toHaveBeenCalledWith('t1', 'claude', undefined, { kind: 'default' })
  })

  test('without a session to copy the project decides', async () => {
    mocks.session = undefined
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    await run(container)

    expect(mocks.createSession).toHaveBeenCalledWith('t1', 'claude', undefined, undefined)
  })

  test('shows the new session', async () => {
    mocks.createSession.mockResolvedValue({ id: 's-shown' })
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    await run(container)

    expect(selectedSessionForTask('t1')).toBe('s-shown')
    expect(mocks.setMainView).toHaveBeenCalledWith('t1', 'session')
    expect(toasts()).toEqual([])
    expect(editor(container).textContent).toBe('')
  })

  test('an account that cannot be used is shown as its toast, and no session is shown', async () => {
    mocks.session = { id: 's1', taskId: 't1', agentType: 'claude', accountId: 'a1', model: null }
    mocks.createSession.mockRejectedValue('ACCOUNT_ERROR:{"kind":"removed","accountId":"a1","label":"Acme","projects":[],"message":null}')
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)

    await run(container)

    expect(toasts().map((t) => ({ title: t.title, message: t.message }))).toEqual([
      { title: 'Account removed', message: 'Acme was removed. Start a new session on another account.' },
    ])
    expect(mocks.setMainView).not.toHaveBeenCalled()
    // A command is one-shot: the composer is emptied whether or not the session started,
    // and the toast says why it did not.
    expect(editor(container).textContent).toBe('')
  })
})

describe('MessageInput tool policy', () => {
  test("the middle tier is Auto, which leaves the calls to Claude's auto mode", async () => {
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    const chip = screen.getByTitle('Tool policy: Auto')
    expect(chip.textContent).toBe('Auto')
    fireEvent.click(chip)
    expect(screen.getByText("Claude's auto mode decides")).toBeTruthy()
    expect(screen.queryByText('Auto-safe')).toBeNull()
    expect(screen.queryByText('Auto-approve safe')).toBeNull()
  })

  test("another agent's Auto tier is not described as Claude's", async () => {
    mocks.session = { id: 's1', taskId: 't1', agentType: 'codex', accountId: null, model: null }
    render(() => <MessageInput sessionId="s1" isRunning={false} />)
    await flush()

    fireEvent.click(screen.getByTitle('Tool policy: Auto'))
    expect(screen.queryByText("Claude's auto mode decides")).toBeNull()
  })
})

describe('MessageInput UI slash commands', () => {
  beforeEach(() => {
    mocks.sendMessage.mockReset()
    mocks.forkInTask.mockReset()
    mocks.appendLocalSystemMessage.mockReset()
    mocks.renameSessionTitle.mockReset()
    mocks.updateSessionModel.mockReset()
    mocks.getSessionContextUsage.mockReset()
    mocks.getMcpStatus.mockReset()
    mocks.session = { id: 's1', taskId: 't1', agentType: 'claude', accountId: null, model: 'claude-opus-5-5' }
    setToasts([])
  })

  test('/fork uses Verun forkInTask instead of sending /fork to Claude', async () => {
    mocks.forkInTask.mockResolvedValue({ id: 's-forked', taskId: 't1' })
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/fork')
    enter(container)
    await flush()

    expect(mocks.forkInTask).toHaveBeenCalledWith('s1', null)
    expect(mocks.sendMessage).not.toHaveBeenCalled()
    expect(editor(container).textContent).toBe('')
  })

  test('/compact passes through to sendMessage (with optional focus instructions)', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/compact focus on auth changes')
    enter(container)
    await flush()

    expect(mocks.sendMessage).toHaveBeenCalledWith(
      's1',
      '/compact focus on auth changes',
      undefined,
      expect.anything(),
      expect.anything(),
      expect.anything(),
      expect.anything(),
    )
  })

  test('/cost appends a local system summary with session cost and tokens', async () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/cost')
    enter(container)
    await flush()

    expect(mocks.sendMessage).not.toHaveBeenCalled()
    expect(mocks.appendLocalSystemMessage).toHaveBeenCalledWith(
      's1',
      expect.stringContaining('$3.50'),
    )
  })

  test('/context queries getSessionContextUsage and appends a local system summary', async () => {
    mocks.getSessionContextUsage.mockResolvedValue({
      model: 'claude-opus-5-5',
      totalTokens: 50_000,
      maxTokens: 200_000,
      percentage: 25,
    })
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/context')
    enter(container)
    await flush()

    expect(mocks.getSessionContextUsage).toHaveBeenCalledWith('s1')
    expect(mocks.appendLocalSystemMessage).toHaveBeenCalledWith(
      's1',
      expect.stringContaining('25%'),
    )
  })

  test('/model sonnet switches the session model', async () => {
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/model sonnet')
    enter(container)
    await flush()

    expect(mocks.updateSessionModel).toHaveBeenCalledWith('s1', 'claude-sonnet-5')
    expect(mocks.sendMessage).not.toHaveBeenCalled()
  })

  test('/rename updates the session title via renameSessionTitle', async () => {
    mocks.renameSessionTitle.mockResolvedValue(undefined)
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    type(editor(container), '/rename Auth refactor')
    enter(container)
    await flush()

    expect(mocks.renameSessionTitle).toHaveBeenCalledWith('s1', 'Auth refactor')
    expect(mocks.sendMessage).not.toHaveBeenCalled()
  })

  test('pressing Enter after typing @unknown when FileMention has no matches still sends the message', async () => {
    mocks.sendMessage.mockResolvedValue(true)
    ;(window as any).__fileMentionKeyDown = () => false
    const { container } = render(() => <MessageInput sessionId="s1" isRunning={false} />)
    const el = editor(container)
    const view = EditorView.findFromDOM(el)!
    view.dispatch({ changes: { from: 0, to: 0, insert: 'ask @claude' }, selection: { anchor: 11 } })
    enter(container)
    await flush()
    delete (window as any).__fileMentionKeyDown

    expect(mocks.sendMessage).toHaveBeenCalledTimes(1)
    expect(mocks.sendMessage.mock.calls[0].slice(0, 2)).toEqual(['s1', 'ask @claude'])
  })
})
