import { describe, test, expect, beforeAll, beforeEach, vi } from 'vitest'
import { createEffect, createRoot } from 'solid-js'
import { produce, reconcile } from 'solid-js/store'

// Capture every `listen(eventName, cb)` registration so tests can fire events
// directly. Mock factory must be self-contained — vi.mock is hoisted above
// imports, so referencing module-scope symbols is invalid.
const listenCallbacks = new Map<string, (e: { payload: unknown }) => void>()
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((event: string, cb: (e: { payload: unknown }) => void) => {
    listenCallbacks.set(event, cb)
    return Promise.resolve(() => listenCallbacks.delete(event))
  }),
  emit: vi.fn(),
}))

vi.mock('../lib/ipc', () => ({
  listSessions: vi.fn().mockResolvedValue([]),
  listSteps: vi.fn().mockResolvedValue([]),
  syncSessionStatuses: vi.fn().mockResolvedValue(undefined),
  createSession: vi.fn(),
  createSessionHandoff: vi.fn(),
  getOutputLines: vi.fn().mockResolvedValue([]),
  clearSession: vi.fn().mockResolvedValue(undefined),
  closeSession: vi.fn().mockResolvedValue(undefined),
  reopenSession: vi.fn(),
  sendMessage: vi.fn(),
  respondToApproval: vi.fn().mockResolvedValue(undefined),
  getPendingApprovals: vi.fn().mockResolvedValue([]),
  getActiveSessions: vi.fn().mockResolvedValue([]),
}))

vi.mock('../lib/notifications', () => ({
  notify: vi.fn(),
}))

import { sessions, setSessions, outputItems, setOutputItems, pendingApprovals, setPendingApprovals, approveToolUse, answerQuestion, sessionsForTask, sessionById, initSessionListeners, initSessionWindowFocusRefresh, loadSessions, loadOutputLines, loadOlderOutputLines, hasMoreOutputLines, clearOutputItems, closeSession, createSession, handOffSession, isHandoffSession, reopenSession, sendMessage, clearSessionContextsForTask, sessionCosts, setSessionCosts, sessionTokens, setSessionTokens, rateLimitFor, setRateLimitByAccount, INITIAL_OUTPUT_LINES_LIMIT, OLDER_OUTPUT_PAGE_SIZE } from './sessions'
import * as ipc from '../lib/ipc'
import { toasts, setToasts } from './ui'
import { setPlanFilePathForSession, planFilePathForSession, sessionContexts, setSessionContexts } from './sessionContext'
import type { Session, OutputItem, RateLimitInfo } from '../types'


const makeSession = (overrides: Partial<Session> = {}): Session => ({
  id: 's-001',
  taskId: 't-001',
  name: null,
  resumeSessionId: null,
  status: 'idle',
  startedAt: 1000,
  endedAt: null,
  totalCost: 0,
  inputTokens: 0,
  outputTokens: 0,
  cacheReadTokens: 0,
  cacheWriteTokens: 0,
  parentSessionId: null,
  forkedAtMessageUuid: null,
  agentType: 'claude' as const,
  model: null,
  closedAt: null,
  accountId: null,
  ...overrides,
})

describe('sessions store', () => {
  beforeEach(() => {
    setSessions([])
    setOutputItems({})
  })

  test('starts empty', () => {
    expect(sessions.length).toBe(0)
  })

  test('setSessions populates the store', () => {
    setSessions([makeSession()])
    expect(sessions.length).toBe(1)
    expect(sessions[0].id).toBe('s-001')
  })

  test('sessionsForTask filters by task id', () => {
    setSessions([
      makeSession({ id: 's-1', taskId: 't-001' }),
      makeSession({ id: 's-2', taskId: 't-002' }),
      makeSession({ id: 's-3', taskId: 't-001' }),
    ])
    const filtered = sessionsForTask('t-001')
    expect(filtered.length).toBe(2)
    expect(filtered.map(s => s.id)).toEqual(['s-1', 's-3'])
  })

  test('sessionById finds the correct session', () => {
    setSessions([
      makeSession({ id: 's-1' }),
      makeSession({ id: 's-2' }),
    ])
    expect(sessionById('s-2')?.id).toBe('s-2')
  })

  test('sessionById returns undefined for missing id', () => {
    setSessions([makeSession()])
    expect(sessionById('nope')).toBeUndefined()
  })

  test('output items stored by session id', () => {
    const items: OutputItem[] = [
      { kind: 'text', text: 'hello' },
      { kind: 'thinking', text: 'hmm' },
    ]
    setOutputItems('s-001', items)
    expect(outputItems['s-001']).toEqual(items)
  })

  test('setOutputItems can clear to empty', () => {
    setOutputItems('s-001', [{ kind: 'text', text: 'hello' }])
    setOutputItems('s-001', [])
    expect(outputItems['s-001']).toEqual([])
  })

  test('status update works', () => {
    setSessions([makeSession({ id: 's-1', status: 'running' })])
    setSessions(s => s.id === 's-1', 'status', 'idle')
    expect(sessions[0].status).toBe('idle')
  })

  test('clearSessionContextsForTask wipes only the target task sessions', () => {
    localStorage.clear()
    setSessionContexts(produce(store => {
      for (const k of Object.keys(store)) delete store[k]
    }))
    setSessions([
      makeSession({ id: 's-1', taskId: 't-001' }),
      makeSession({ id: 's-2', taskId: 't-002' }),
      makeSession({ id: 's-3', taskId: 't-001' }),
    ])
    setPlanFilePathForSession('s-1', '/tmp/1.md')
    setPlanFilePathForSession('s-2', '/tmp/2.md')
    setPlanFilePathForSession('s-3', '/tmp/3.md')

    clearSessionContextsForTask('t-001')

    expect(sessionContexts['s-1']).toBeUndefined()
    expect(sessionContexts['s-3']).toBeUndefined()
    expect(planFilePathForSession('s-2')).toBe('/tmp/2.md')
    expect(localStorage.getItem('verun:sessionContext:s-1')).toBeNull()
    expect(localStorage.getItem('verun:sessionContext:s-3')).toBeNull()
    expect(localStorage.getItem('verun:sessionContext:s-2')).not.toBeNull()
  })
})

// Cross-window session sync (issue #143). The Rust side broadcasts
// `session-created` and `session-removed` whenever a session is created or
// closed in any window; every other window must apply the change locally so
// the sidebar's task phase chip stays current without forcing a reload.
describe('cross-window session listeners', () => {
  beforeAll(async () => {
    // initSessionListeners is idempotent (module-scoped guard) — register once
    // and the captured callbacks survive across every test in this suite.
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
  })

  test('session-created adds the session to the store', () => {
    const fire = listenCallbacks.get('session-created')
    expect(fire).toBeDefined()
    const s = makeSession({ id: 's-new', taskId: 't-001' })
    fire!({ payload: s })
    expect(sessions.length).toBe(1)
    expect(sessions[0].id).toBe('s-new')
  })

  test('session-created is idempotent — duplicate events do not double-insert', () => {
    const fire = listenCallbacks.get('session-created')!
    const s = makeSession({ id: 's-dup' })
    fire({ payload: s })
    fire({ payload: s })
    expect(sessions.length).toBe(1)
  })

  test('session-removed deletes the session and its output items', () => {
    setSessions([makeSession({ id: 's-1' }), makeSession({ id: 's-2' })])
    setOutputItems('s-1', [{ kind: 'text', text: 'hi' }])
    const fire = listenCallbacks.get('session-removed')!
    fire({ payload: { sessionId: 's-1', taskId: 't-001' } })
    expect(sessions.length).toBe(1)
    expect(sessions[0].id).toBe('s-2')
    expect(outputItems['s-1']).toBeUndefined()
  })

  test('session-removed for an unknown id is a no-op', () => {
    setSessions([makeSession({ id: 's-1' })])
    const fire = listenCallbacks.get('session-removed')!
    fire({ payload: { sessionId: 's-unknown', taskId: 't-001' } })
    expect(sessions.length).toBe(1)
  })
})

// Backstop for #143 — when the window becomes visible, refresh sessions for
// every task currently in the store so any missed cross-window event heals.
describe('initSessionWindowFocusRefresh', () => {
  beforeEach(() => {
    setSessions([])
    vi.mocked(ipc.listSessions).mockClear()
    vi.mocked(ipc.listSessions).mockResolvedValue([])
    initSessionWindowFocusRefresh()
  })

  test('refreshes sessions for every distinct task on visibility change', async () => {
    setSessions([
      makeSession({ id: 's-1', taskId: 't-001' }),
      makeSession({ id: 's-2', taskId: 't-002' }),
      makeSession({ id: 's-3', taskId: 't-001' }),
    ])
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true })
    document.dispatchEvent(new Event('visibilitychange'))
    await Promise.resolve()
    const calls = vi.mocked(ipc.listSessions).mock.calls.map(c => c[0]).sort()
    expect(calls).toEqual(['t-001', 't-002'])
  })

  test('does not refresh while the window is hidden', () => {
    setSessions([makeSession()])
    Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true })
    document.dispatchEvent(new Event('visibilitychange'))
    expect(vi.mocked(ipc.listSessions)).not.toHaveBeenCalled()
  })
})

// Sanity check that the loadSessions helper still merges correctly when
// the cross-window listeners are also applying writes.
describe('loadSessions', () => {
  beforeEach(() => {
    setSessions([])
    vi.mocked(ipc.listSessions).mockClear()
  })

  test('replaces only the target task, leaving other tasks untouched', async () => {
    setSessions([
      makeSession({ id: 's-other', taskId: 't-other' }),
      makeSession({ id: 's-stale', taskId: 't-001' }),
    ])
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([
      makeSession({ id: 's-fresh', taskId: 't-001' }),
    ])
    await loadSessions('t-001')
    const ids = sessions.map(s => s.id).sort()
    expect(ids).toEqual(['s-fresh', 's-other'])
  })

  test('seeds cost and token aggregates from persisted session rows', async () => {
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([
      makeSession({
        id: 's-agg',
        taskId: 't-001',
        totalCost: 12.5,
        inputTokens: 1000,
        outputTokens: 500,
        cacheReadTokens: 100,
        cacheWriteTokens: 50,
      }),
    ])
    await loadSessions('t-001')
    expect(sessionCosts['s-agg']).toBe(12.5)
    expect(sessionTokens['s-agg']).toEqual({
      input: 1000,
      output: 500,
      cacheRead: 100,
      cacheWrite: 50,
    })
  })
})

// Task-switch perf: replaying all output_lines through JSON.parse on every
// session selection is the dominant cost when switching between tasks. Once
// we've loaded a session from DB, the live session-output listener keeps the
// store fresh — re-fetching is pure waste.
describe('loadOutputLines caching', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.getOutputLines).mockReset()
    vi.mocked(ipc.getOutputLines).mockResolvedValue([])
  })

  test('does not re-query the DB for an already-loaded session', async () => {
    await loadOutputLines('s-cache-hit')
    await loadOutputLines('s-cache-hit')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(1)
  })

  test('still re-queries after clearOutputItems invalidates the cache', async () => {
    await loadOutputLines('s-clear')
    await clearOutputItems('s-clear')
    await loadOutputLines('s-clear')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(2)
  })

  test('session-removed invalidates the cache so a re-created session reloads', async () => {
    setSessions([makeSession({ id: 's-gone' })])
    await loadOutputLines('s-gone')
    const fire = listenCallbacks.get('session-removed')!
    fire({ payload: { sessionId: 's-gone', taskId: 't-001' } })
    await loadOutputLines('s-gone')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(2)
  })

  test('closeSession invalidates the cache', async () => {
    setSessions([makeSession({ id: 's-close' })])
    await loadOutputLines('s-close')
    await closeSession('s-close')
    await loadOutputLines('s-close')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(2)
  })

  test('caps initial fetch with a limit so long-running sessions hydrate fast', async () => {
    await loadOutputLines('s-capped')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledWith('s-capped', INITIAL_OUTPUT_LINES_LIMIT)
  })
})

describe('loadOlderOutputLines pagination', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.getOutputLines).mockReset()
  })

  const makeUserItemsLine = (id: number, text: string) => ({
    id,
    sessionId: 's-page',
    line: JSON.stringify({ type: 'verun_user_message', text }),
    emittedAt: id * 100,
  })

  test('fetches the next page using the oldest known line.id as the cursor', async () => {
    const firstPage = Array.from({ length: INITIAL_OUTPUT_LINES_LIMIT }, (_, i) =>
      makeUserItemsLine(1000 + i, `init-${i}`),
    )
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-page')
    expect(hasMoreOutputLines('s-page')).toBe(true)

    const olderPage = [makeUserItemsLine(900, 'older-A'), makeUserItemsLine(901, 'older-B')]
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(olderPage)
    const added = await loadOlderOutputLines('s-page')
    expect(added).toBe(2)
    // Cursor matches the oldest id from the first page (1000), not the live tail
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenLastCalledWith('s-page', OLDER_OUTPUT_PAGE_SIZE, 1000)
    // Older items prepended in DB order
    const items = outputItems['s-page']
    expect(items[0]).toMatchObject({ kind: 'userMessage', text: 'older-A' })
    expect(items[1]).toMatchObject({ kind: 'userMessage', text: 'older-B' })
    // hasMore flips off when the page comes back short
    expect(hasMoreOutputLines('s-page')).toBe(false)
  })

  test('is a no-op when the initial fetch returned fewer than the limit (no older pages)', async () => {
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce([makeUserItemsLine(1, 'only')])
    await loadOutputLines('s-short')
    expect(hasMoreOutputLines('s-short')).toBe(false)

    const added = await loadOlderOutputLines('s-short')
    expect(added).toBe(0)
    // Only the initial call — pagination didn't fire
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(1)
  })

  test('keeps fetching while each page returns a full window, walking the cursor backward', async () => {
    const fullPage = (startId: number) =>
      Array.from({ length: OLDER_OUTPUT_PAGE_SIZE }, (_, i) =>
        makeUserItemsLine(startId + i, `m-${startId + i}`),
      )

    // Initial page (ids 1000..1000+limit-1)
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(fullPage(1000))
    await loadOutputLines('s-walk')
    expect(hasMoreOutputLines('s-walk')).toBe(true)

    // First older page (ids 750..999) — full → still more
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(fullPage(1000 - OLDER_OUTPUT_PAGE_SIZE))
    await loadOlderOutputLines('s-walk')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenLastCalledWith(
      's-walk',
      OLDER_OUTPUT_PAGE_SIZE,
      1000,
    )
    expect(hasMoreOutputLines('s-walk')).toBe(true)

    // Second older page — cursor is now the new oldest id (1000 - limit)
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(fullPage(1000 - 2 * OLDER_OUTPUT_PAGE_SIZE))
    await loadOlderOutputLines('s-walk')
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenLastCalledWith(
      's-walk',
      OLDER_OUTPUT_PAGE_SIZE,
      1000 - OLDER_OUTPUT_PAGE_SIZE,
    )
  })

  test('an empty older page flips hasMore off without mutating items', async () => {
    const firstPage = Array.from({ length: INITIAL_OUTPUT_LINES_LIMIT }, (_, i) =>
      makeUserItemsLine(1000 + i, `m-${i}`),
    )
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-empty')
    const before = outputItems['s-empty'].length

    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce([])
    const added = await loadOlderOutputLines('s-empty')
    expect(added).toBe(0)
    expect(hasMoreOutputLines('s-empty')).toBe(false)
    expect(outputItems['s-empty'].length).toBe(before)
  })

  test('concurrent loadOlderOutputLines calls dedupe via the in-flight guard', async () => {
    const firstPage = Array.from({ length: INITIAL_OUTPUT_LINES_LIMIT }, (_, i) =>
      makeUserItemsLine(1000 + i, `m-${i}`),
    )
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-dedup')

    let resolveOlder: (lines: typeof firstPage) => void = () => {}
    const olderPromise = new Promise<typeof firstPage>(r => { resolveOlder = r })
    vi.mocked(ipc.getOutputLines).mockReturnValueOnce(olderPromise as Promise<typeof firstPage>)

    // Fire two concurrent calls — only the first should issue an IPC fetch
    const a = loadOlderOutputLines('s-dedup')
    const b = loadOlderOutputLines('s-dedup')

    // The second call short-circuits via the loading flag and returns 0
    expect(await b).toBe(0)
    // Only one ipc call queued so far (initial + this one)
    expect(vi.mocked(ipc.getOutputLines)).toHaveBeenCalledTimes(2)

    resolveOlder([makeUserItemsLine(900, 'older')])
    await a
  })

  test('clearOutputItems resets pagination so the next load refetches from the tail', async () => {
    const firstPage = Array.from({ length: INITIAL_OUTPUT_LINES_LIMIT }, (_, i) =>
      makeUserItemsLine(1000 + i, `m-${i}`),
    )
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-clear-pg')
    expect(hasMoreOutputLines('s-clear-pg')).toBe(true)

    await clearOutputItems('s-clear-pg')
    expect(hasMoreOutputLines('s-clear-pg')).toBe(false)

    // Re-load resets the cursor — older fetch shouldn't keep using the stale id
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-clear-pg')
    expect(hasMoreOutputLines('s-clear-pg')).toBe(true)
  })

  test('session-removed event drops pagination state', async () => {
    setSessions([makeSession({ id: 's-rm' })])
    const firstPage = Array.from({ length: INITIAL_OUTPUT_LINES_LIMIT }, (_, i) =>
      makeUserItemsLine(1000 + i, `m-${i}`),
    )
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce(firstPage)
    await loadOutputLines('s-rm')
    expect(hasMoreOutputLines('s-rm')).toBe(true)

    const fire = listenCallbacks.get('session-removed')!
    fire({ payload: { sessionId: 's-rm', taskId: 't-001' } })
    expect(hasMoreOutputLines('s-rm')).toBe(false)
  })
})

// Regression — initial chat replay is capped at 250 lines, so session
// aggregates must come from the persisted session row, not from transcript
// replay or an output_lines rescan.
describe('loadOutputLines preserves session aggregates after 250-line cap', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    setSessionCosts({})
    setSessionTokens({})
    vi.mocked(ipc.getOutputLines).mockReset()
    vi.mocked(ipc.getOutputLines).mockResolvedValue([])
  })

  test('does not overwrite the DB-seeded session cost with a partial replay sum', async () => {
    setSessionCosts('s-cost', 12.5) // simulating loadSessions seed from totalCost
    // Replay returns ONE turnEnd worth $0.10 — pre-fix this would overwrite the seed.
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce([
      {
        id: 1,
        sessionId: 's-cost',
        line: JSON.stringify({
          type: 'verun_items',
          items: [{ kind: 'turnEnd', status: 'completed', cost: 0.1, inputTokens: 1, outputTokens: 1 }],
        }),
        emittedAt: 1,
      },
    ])
    await loadOutputLines('s-cost')
    expect(sessionCosts['s-cost']).toBe(12.5)
  })

  test('does not overwrite DB-seeded sessionTokens with replay-local totals', async () => {
    setSessionTokens('s-tokens', {
      input: 1000,
      output: 500,
      cacheRead: 100,
      cacheWrite: 50,
    })
    vi.mocked(ipc.getOutputLines).mockResolvedValueOnce([
      {
        id: 1,
        sessionId: 's-tokens',
        line: JSON.stringify({
          type: 'verun_items',
          items: [{ kind: 'turnEnd', status: 'completed', inputTokens: 1, outputTokens: 1 }],
        }),
        emittedAt: 1,
      },
    ])
    await loadOutputLines('s-tokens')
    expect(sessionTokens['s-tokens']).toEqual({ input: 1000, output: 500, cacheRead: 100, cacheWrite: 50 })
  })
})

// Regression — when the source window calls createSession, Rust both returns
// the session AND broadcasts session-created. If the broadcast lands before the
// IPC await resolves, the listener pushes first; without dedup the local push
// duplicates it, doubling the entry in the sessions store (and the tab bar).
describe('createSession dedup vs cross-window broadcast', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.createSession).mockReset()
  })

  test('does not double-insert when session-created event fires before IPC resolves', async () => {
    const s = makeSession({ id: 's-race', taskId: 't-001' })
    vi.mocked(ipc.createSession).mockImplementation(async () => {
      // Simulate the broadcast arriving while the IPC is still in-flight
      const fire = listenCallbacks.get('session-created')!
      fire({ payload: s })
      return s
    })
    await createSession('t-001', 'claude')
    expect(sessions.filter(x => x.id === 's-race').length).toBe(1)
  })

  test('does not double-insert when broadcast arrives after IPC resolves', async () => {
    const s = makeSession({ id: 's-after', taskId: 't-001' })
    vi.mocked(ipc.createSession).mockResolvedValue(s)
    await createSession('t-001', 'claude')
    // Now the broadcast lands at the source window
    listenCallbacks.get('session-created')!({ payload: s })
    expect(sessions.filter(x => x.id === 's-after').length).toBe(1)
  })
})

// The picker's account choice reaches the backend, which binds the session to it.
describe('createSession account', () => {
  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.createSession).mockReset()
    vi.mocked(ipc.createSession).mockResolvedValue(makeSession({ id: 's-acct', taskId: 't-001' }))
  })

  test('passes the account selection to the backend', async () => {
    await createSession('t-001', 'claude', 'opus', { kind: 'account', id: 'a1' })
    expect(ipc.createSession).toHaveBeenCalledWith('t-001', 'claude', 'opus', { kind: 'account', id: 'a1' })
  })

  test('says nothing about the account when none is chosen', async () => {
    await createSession('t-001', 'claude', 'opus')
    expect(ipc.createSession).toHaveBeenCalledWith('t-001', 'claude', 'opus', undefined)
  })
})

describe('reopenSession', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.reopenSession).mockReset()
  })

  test('adds the restored session back into the store', async () => {
    const s = makeSession({ id: 's-reopen', taskId: 't-001', status: 'idle' })
    vi.mocked(ipc.reopenSession).mockResolvedValue(s)
    await reopenSession('s-reopen')
    expect(sessions.filter(x => x.id === 's-reopen').length).toBe(1)
  })

  test('does not double-insert when session-created broadcast races the IPC', async () => {
    const s = makeSession({ id: 's-race-reopen', taskId: 't-001', status: 'idle' })
    vi.mocked(ipc.reopenSession).mockImplementation(async () => {
      listenCallbacks.get('session-created')!({ payload: s })
      return s
    })
    await reopenSession('s-race-reopen')
    expect(sessions.filter(x => x.id === 's-race-reopen').length).toBe(1)
  })
})

// Issue #247 (session name over task name in notifications): store/sessionNotifications.test.ts

// A session on a signed-out or removed account cannot send. The backend says so
// with an account error, and the user gets a toast with a way to fix it instead
// of the raw error from every place that sends. The result says whether the
// message went out, for callers that report success or clear something after it.
describe('sendMessage with an account problem', () => {
  const signedOut = 'ACCOUNT_ERROR:{"kind":"signedOut","accountId":"a1","label":"Acme","projects":[],"message":null}'

  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([makeSession({ id: 's-acc', status: 'idle', accountId: 'a1' })])
    setOutputItems(produce(store => { delete store['s-acc'] }))
    setToasts([])
    vi.mocked(ipc.sendMessage).mockReset()
  })

  test('sendMessage swallows account errors after the toast', async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValue(signedOut)

    // false: the message was not sent, and the user has been told why.
    await expect(sendMessage('s-acc', 'hi')).resolves.toBe(false)

    // The session is not left running, and the toast tells the user what to do.
    expect(sessionById('s-acc')?.status).toBe('idle')
    expect(toasts().map(t => ({ title: t.title, message: t.message, actions: t.actions?.map(a => a.label) }))).toEqual([
      { title: 'Account signed out', message: 'Acme is signed out.', actions: ['Log in'] },
    ])
  })

  // Sending again while the account is still signed out raises the same problem
  // again. The user sees one toast for it, not one per attempt.
  test('the same problem again replaces its toast instead of stacking another', async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValue(signedOut)

    await sendMessage('s-acc', 'one')
    const first = toasts()[0]
    await sendMessage('s-acc', 'two')
    await sendMessage('s-acc', 'three')

    expect(toasts()).toHaveLength(1)
    expect(toasts()[0].id).toBe(first.id)
    expect(toasts()[0].id).toBe('account-error:signedOut:a1')
  })

  test('another account gets a toast of its own', async () => {
    setSessions(produce(list => { list.push(makeSession({ id: 's-other', status: 'idle', accountId: 'a2' })) }))
    vi.mocked(ipc.sendMessage)
      .mockRejectedValueOnce(signedOut)
      .mockRejectedValueOnce('ACCOUNT_ERROR:{"kind":"signedOut","accountId":"a2","label":"Beta","projects":[],"message":null}')

    await sendMessage('s-acc', 'hi')
    await sendMessage('s-other', 'hi')

    expect(toasts().map(t => t.message)).toEqual(['Acme is signed out.', 'Beta is signed out.'])
  })

  test('sendMessage still throws every other error, with the session idle again', async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValue('Session is busy')

    await expect(sendMessage('s-acc', 'hi')).rejects.toBe('Session is busy')

    expect(sessionById('s-acc')?.status).toBe('idle')
    expect(toasts()).toEqual([])
  })

  test('a send that works resolves true, leaves the session running and shows nothing', async () => {
    vi.mocked(ipc.sendMessage).mockResolvedValue(undefined)

    await expect(sendMessage('s-acc', 'hi')).resolves.toBe(true)

    expect(sessionById('s-acc')?.status).toBe('running')
    expect(toasts()).toEqual([])
  })

  // The chat shows a message the moment it is sent. One the account stopped was
  // never sent, and the backend saved nothing of it, so the chat must not keep it.
  test('a send the account stopped takes its message back out of the chat', async () => {
    setOutputItems('s-acc', [{ kind: 'text', text: 'earlier' }])
    vi.mocked(ipc.sendMessage).mockRejectedValue(signedOut)

    await sendMessage('s-acc', 'hi')

    expect(outputItems['s-acc']).toEqual([{ kind: 'text', text: 'earlier' }])
  })

  test('a message that was sent stays in the chat', async () => {
    vi.mocked(ipc.sendMessage).mockResolvedValue(undefined)

    await sendMessage('s-acc', 'hi')

    expect(outputItems['s-acc']).toMatchObject([{ kind: 'userMessage', text: 'hi' }])
  })

  test('it takes out its own message only: an identical one sent earlier and output that arrived meanwhile stay', async () => {
    const earlier = { kind: 'userMessage' as const, text: 'hi', timestamp: 1 }
    setOutputItems('s-acc', [earlier])
    let rejectSend!: (error: unknown) => void
    vi.mocked(ipc.sendMessage).mockReturnValue(new Promise((_, reject) => { rejectSend = reject }))

    const sending = sendMessage('s-acc', 'hi')
    // In flight, the message is in the chat after the earlier one.
    expect(outputItems['s-acc']).toHaveLength(2)
    listenCallbacks.get('session-output')!({ payload: { sessionId: 's-acc', items: [{ kind: 'text', text: 'late' }] } })
    rejectSend(signedOut)
    await expect(sending).resolves.toBe(false)

    expect(outputItems['s-acc']).toEqual([earlier, { kind: 'text', text: 'late' }])
  })

  test('another error leaves the message where it was: the backend may have saved it', async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValue('Session is busy')

    await expect(sendMessage('s-acc', 'hi')).rejects.toBe('Session is busy')

    expect(outputItems['s-acc']).toMatchObject([{ kind: 'userMessage', text: 'hi' }])
  })
})

// Rate limits belong to an account. With several accounts, one account's event
// must not replace another's, which a single global signal did.
describe('rate limits per account', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setRateLimitByAccount(reconcile({}))
  })

  const makeRateLimit = (overrides: Partial<RateLimitInfo> = {}): RateLimitInfo => ({
    sessionId: 's-001',
    accountKey: 'default:claude',
    resetsAt: 0,
    overageResetsAt: 0,
    rateLimitType: 'five_hour',
    overageStatus: 'allowed',
    isUsingOverage: false,
    ...overrides,
  })

  test('stores rate limit events per account', () => {
    const fire = listenCallbacks.get('rate-limit-info')!
    fire({ payload: makeRateLimit({ accountKey: 'a1', resetsAt: 1 }) })
    fire({ payload: makeRateLimit({ accountKey: 'default:claude', resetsAt: 2 }) })
    expect(rateLimitFor('a1')?.resetsAt).toBe(1)
    expect(rateLimitFor('default:claude')?.resetsAt).toBe(2)
  })

  test('a newer event replaces its own account entry and leaves the others', () => {
    const fire = listenCallbacks.get('rate-limit-info')!
    fire({ payload: makeRateLimit({ accountKey: 'a1', resetsAt: 1, overageStatus: 'rejected', overageResetsAt: 9 }) })
    fire({ payload: makeRateLimit({ accountKey: 'default:claude', resetsAt: 2 }) })
    // The newer report no longer has the overage fields, so they must be gone
    // from the entry, not carried over from the older one (a merge keeps them).
    const newer = { sessionId: 's-001', accountKey: 'a1', resetsAt: 3, rateLimitType: 'five_hour', isUsingOverage: true }
    fire({ payload: newer })
    expect(rateLimitFor('a1')).toEqual(newer)
    expect(rateLimitFor('default:claude')).toMatchObject({ resetsAt: 2, isUsingOverage: false })
  })

  test('an account with no event yet has no rate limit', () => {
    expect(rateLimitFor('a1')).toBeNull()
  })

  // The usage chip reads the limits of an account that may not have reported
  // yet, and has to show them as soon as its first event arrives.
  test('a reader of an account with no entry yet sees its first event', () => {
    const seen: Array<number | null> = []
    const dispose = createRoot(dispose => {
      createEffect(() => { seen.push(rateLimitFor('a1')?.resetsAt ?? null) })
      return dispose
    })
    listenCallbacks.get('rate-limit-info')!({ payload: makeRateLimit({ accountKey: 'a1', resetsAt: 7 }) })
    dispose()
    expect(seen).toEqual([null, 7])
  })
})

// A session on the Auto tier whose model or account can't use Claude's auto
// mode runs in the default mode instead, and Verun asks for what Claude
// would have decided. Every turn reports it again; the user hears it once.
describe("Claude's auto mode unavailable", () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setToasts([])
  })

  const fire = (sessionId: string) =>
    listenCallbacks.get('claude-auto-mode-unavailable')!({ payload: { sessionId, reason: null } })

  test('says so once per session', () => {
    fire('s-auto-1')
    fire('s-auto-1')
    expect(toasts().map(t => t.message)).toEqual([
      "Claude's auto mode isn't available for this model or account, so Verun will ask instead.",
    ])

    fire('s-auto-2')
    expect(toasts()).toHaveLength(2)
  })
})

describe('handOffSession', () => {
  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    localStorage.clear()
    vi.mocked(ipc.createSessionHandoff).mockReset()
  })

  const packet = { hash: 'h-packet', mimeType: 'text/markdown', name: 'Handoff from Claude Code.md', size: 42 }

  test('adds the target session and attaches the packet to its empty composer', async () => {
    const target = makeSession({ id: 's-target', taskId: 't-001', agentType: 'codex', parentSessionId: 's-src', forkedAtMessageUuid: null })
    vi.mocked(ipc.createSessionHandoff).mockResolvedValue({ session: target, attachment: packet, includedTurns: 1, omittedTurns: 0, transcriptPath: null })
    const result = await handOffSession('s-src', 'codex')
    expect(ipc.createSessionHandoff).toHaveBeenCalledWith('s-src', 'codex', undefined, undefined)
    expect(result.id).toBe('s-target')
    expect(sessions.filter(s => s.id === 's-target').length).toBe(1)
    expect(JSON.parse(localStorage.getItem('verun:draft-att:s-target')!)).toEqual([packet])
    expect(localStorage.getItem('verun:draft-msg:s-target')).toBeNull()
  })
})

describe('isHandoffSession', () => {
  test('a child with a parent but no fork point is a handoff', () => {
    expect(isHandoffSession(makeSession({ parentSessionId: 'p', forkedAtMessageUuid: null }))).toBe(true)
  })
  test('a fork is not a handoff', () => {
    expect(isHandoffSession(makeSession({ parentSessionId: 'p', forkedAtMessageUuid: 'm1' }))).toBe(false)
  })
  test('a fresh session is not a handoff', () => {
    expect(isHandoffSession(makeSession({ parentSessionId: null, forkedAtMessageUuid: null }))).toBe(false)
  })
})

describe('non-image attachments in user messages', () => {
  const file = { hash: 'h-md', mimeType: 'text/markdown', name: 'Handoff from Claude Code.md', size: 10 }
  const image = { hash: 'h-png', mimeType: 'image/png', name: 'a.png', size: 3 }

  beforeEach(() => {
    setSessions([])
    setOutputItems({})
    vi.mocked(ipc.getOutputLines).mockReset()
    vi.mocked(ipc.sendMessage).mockReset()
    vi.mocked(ipc.sendMessage).mockResolvedValue(undefined)
  })

  test('a reloaded user message keeps files apart from images', async () => {
    vi.mocked(ipc.getOutputLines).mockResolvedValue([
      { id: 1, sessionId: 's-files', line: JSON.stringify({ type: 'verun_user_message', text: 'go', attachments: [file, image] }), emittedAt: 100 },
    ])
    await loadOutputLines('s-files')
    const item = outputItems['s-files'][0] as Extract<OutputItem, { kind: 'userMessage' }>
    expect(item.images).toEqual([image])
    expect(item.files).toEqual([file])
  })

  test('a sent message shows its files right away', async () => {
    setSessions([makeSession({ id: 's-send', taskId: 't-001' })])
    await sendMessage('s-send', 'go', [file])
    const item = outputItems['s-send'].find(i => i.kind === 'userMessage') as Extract<OutputItem, { kind: 'userMessage' }>
    expect(item.files).toEqual([file])
    expect(item.images).toBeUndefined()
  })
})

describe('pending approval sync and deduplication', () => {
  beforeAll(async () => {
    await initSessionListeners()
  })

  beforeEach(() => {
    setSessions([])
    setPendingApprovals(produce(store => {
      for (const k of Object.keys(store)) delete store[k]
    }))
    vi.mocked(ipc.respondToApproval).mockReset()
    vi.mocked(ipc.respondToApproval).mockResolvedValue(undefined)
    vi.mocked(ipc.getPendingApprovals).mockReset()
    vi.mocked(ipc.getPendingApprovals).mockResolvedValue([])
    vi.mocked(ipc.getActiveSessions).mockReset()
    vi.mocked(ipc.getActiveSessions).mockResolvedValue([])
  })

  test('deduplicates repeated tool-approval-request events with the same requestId', () => {
    const fire = listenCallbacks.get('tool-approval-request')!
    const req = { requestId: 'req-dup', sessionId: 's-dup', toolName: 'AskUserQuestion', toolInput: {} }
    fire({ payload: req })
    fire({ payload: req })
    expect(pendingApprovals['s-dup']).toHaveLength(1)
  })

  test('clears pendingApprovals when tool-approval-resolved fires from another window or companion', () => {
    const fireReq = listenCallbacks.get('tool-approval-request')!
    fireReq({ payload: { requestId: 'req-remote', sessionId: 's-remote', toolName: 'AskUserQuestion', toolInput: {} } })
    expect(pendingApprovals['s-remote']).toHaveLength(1)

    const fireResolved = listenCallbacks.get('tool-approval-resolved')
    expect(fireResolved).toBeTypeOf('function')
    fireResolved!({ payload: { requestId: 'req-remote', sessionId: 's-remote' } })
    expect(pendingApprovals['s-remote']).toBeUndefined()
  })

  test('clears stale local approval if respondToApproval reports it is already resolved', async () => {
    setPendingApprovals('s-stale-app', [
      { requestId: 'req-gone', sessionId: 's-stale-app', toolName: 'AskUserQuestion', toolInput: {} },
    ])
    vi.mocked(ipc.respondToApproval).mockRejectedValueOnce(new Error('No pending approval with id req-gone'))
    await answerQuestion('req-gone', 's-stale-app', { q: 'yes' }, { questions: [] })
    expect(pendingApprovals['s-stale-app']).toBeUndefined()

    setPendingApprovals('s-stale-tool', [
      { requestId: 'req-gone-2', sessionId: 's-stale-tool', toolName: 'Bash', toolInput: {} },
    ])
    vi.mocked(ipc.respondToApproval).mockRejectedValueOnce(new Error('No pending approval with id req-gone-2'))
    await approveToolUse('req-gone-2', 's-stale-tool')
    expect(pendingApprovals['s-stale-tool']).toBeUndefined()
  })

  test('window focus refresh drops stale pendingApprovals absent from backend', async () => {
    initSessionWindowFocusRefresh()
    setSessions([makeSession({ id: 's-focus', taskId: 't-focus' })])
    setPendingApprovals('s-focus', [
      { requestId: 'req-stale', sessionId: 's-focus', toolName: 'AskUserQuestion', toolInput: {} },
    ])
    vi.mocked(ipc.listSessions).mockResolvedValue([makeSession({ id: 's-focus', taskId: 't-focus', status: 'running' })])
    vi.mocked(ipc.getPendingApprovals).mockResolvedValue([])

    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true })
    document.dispatchEvent(new Event('visibilitychange'))
    await new Promise(r => setTimeout(r, 0))
    expect(pendingApprovals['s-focus']).toBeUndefined()
  })
})
