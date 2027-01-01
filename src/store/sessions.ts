import { createMemo, createRoot } from 'solid-js'
import { clearsPendingApprovals } from '../lib/sessionActivity'
import { createStore, produce, reconcile, unwrap } from 'solid-js/store'
import { listen } from '@tauri-apps/api/event'
import type { OutsideSession, Session, SessionOutputEvent, SessionStatusEvent, OutputItem, AttachmentRef, ToolApprovalRequest, PolicyAutoApprovedEvent, AutoModeUnavailableEvent, RateLimitInfo, McpServerStatus, Step, AccountSelection, AgentType, TaskWithSession } from '../types'
import { setSessionMcpServers } from './mcpServers'
import { clearSessionCliCommands, setSessionCliCommands } from './commands'
import { addToast } from './ui'
import { setTasks, taskById } from './tasks'
import { addStep, dequeueArmedStep, disarmAllSteps, clearSteps, restoreStep } from './steps'
import { refreshSessionActivities } from './activity'
import * as ipc from '../lib/ipc'
import { notifyAccountError } from '../lib/accountErrors'
import { deserializeAttachments } from '../lib/binary'
import { clearDraft, saveDraftAttachments } from './sessionDrafts'
import {
  appendCodexLivePlanDelta,
  clearCodexLivePlan,
  clearSessionContext,
  setPlanFilePathForSession,
} from './sessionContext'

export const MAX_ITEMS_IN_MEMORY = 50_000
/** Output may run this far past the cap before it is trimmed back to it.
 *  Trimming on every flush would copy the whole array each time and pin the
 *  length at the cap. */
export const OUTPUT_TRIM_CHUNK = 5_000

export const [sessions, setSessions] = createStore<Session[]>([])
export const [outputItems, setOutputItems] = createStore<Record<string, OutputItem[]>>({})
export const [pendingApprovals, setPendingApprovals] = createStore<Record<string, ToolApprovalRequest[]>>({})
export const [autoApprovedCounts, setAutoApprovedCounts] = createStore<Record<string, number>>({})
export const [sessionCosts, setSessionCosts] = createStore<Record<string, number>>({})
export const [sessionTokens, setSessionTokens] = createStore<Record<string, { input: number; output: number; cacheRead: number; cacheWrite: number }>>({})
/// Tracks sessions whose CLI is in the middle of a graceful shutdown after abort.
/// Set on abort click, cleared when the backend emits `session-aborted`.
export const [abortingSessions, setAbortingSessions] = createStore<Record<string, boolean>>({})
/// Tracks Claude sessions currently compacting their conversation context.
export const [sessionCompacting, setSessionCompacting] = createStore<Record<string, boolean>>({})
/// Latest rate limits per account, keyed by `accountKey`. The backend tags each
/// `rate-limit-info` event with its session's key, so accounts never share an entry.
export const [rateLimitByAccount, setRateLimitByAccount] = createStore<Record<string, RateLimitInfo>>({})

/** The latest rate limits reported for an account, or `null` before its first event. */
export function rateLimitFor(key: string): RateLimitInfo | null {
  return rateLimitByAccount[key] ?? null
}

function seedSessionAggregates(session: Session) {
  if (session.totalCost > 0) setSessionCosts(session.id, session.totalCost)
  else setSessionCosts(produce(store => { delete store[session.id] }))

  if (session.inputTokens > 0 || session.outputTokens > 0 || session.cacheReadTokens > 0 || session.cacheWriteTokens > 0) {
    setSessionTokens(session.id, {
      input: session.inputTokens,
      output: session.outputTokens,
      cacheRead: session.cacheReadTokens,
      cacheWrite: session.cacheWriteTokens,
    })
  } else {
    setSessionTokens(produce(store => { delete store[session.id] }))
  }
}

/**
 * Backstop for cross-window session sync: when the window becomes visible,
 * refresh sessions for every task currently in the store. The session-created
 * / session-removed events cover the common case, but a missed event (e.g. the
 * user was on another desktop) would leave the sidebar stale until reload.
 */
let focusRefreshAttached = false
let focusRefreshInFlight = false

export function initSessionWindowFocusRefresh(): void {
  if (focusRefreshAttached) return
  focusRefreshAttached = true
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible' || focusRefreshInFlight) return
    const taskIds = Array.from(new Set(sessions.map(s => s.taskId)))
      .filter(tid => !taskById(tid)?.archived)
    if (taskIds.length === 0) return
    focusRefreshInFlight = true
    void Promise.all([
      Promise.all(
        taskIds.map(tid => ipc.listSessions(tid).then(list => [tid, list] as const).catch(() => null)),
      ),
      ipc.getPendingApprovals().catch(() => null),
      refreshSessionActivities(),
    ]).then(([results, pending]) => {
      const byTask = new Map<string, Session[]>()
      for (const entry of results) {
        if (entry) byTask.set(entry[0], entry[1])
      }
      if (byTask.size > 0) {
        setSessions(prev => [
          ...prev.filter(s => !byTask.has(s.taskId)),
          ...Array.from(byTask.values()).flat(),
        ])
        for (const list of byTask.values()) {
          for (const s of list) seedSessionAggregates(s)
        }
      }
      if (pending !== null) {
        reconcilePendingApprovals(pending)
      }
    }).finally(() => {
      focusRefreshInFlight = false
    })
  })
}

export async function loadSessions(taskId: string) {
  const list = await ipc.listSessions(taskId)
  // Merge — keep sessions from other tasks, replace sessions for this task
  setSessions(prev => [...prev.filter(s => s.taskId !== taskId), ...list])
  for (const s of list) seedSessionAggregates(s)
}

/** `account` is the one the session runs on; the project's account for the harness when left out. */
export async function createSession(taskId: string, agentType: string, model?: string, account?: AccountSelection): Promise<Session> {
  const session = await ipc.createSession(taskId, agentType, model, account)
  // Dedup vs the session-created broadcast: Rust emits to all windows including
  // the source, and the broadcast can land before this await resolves.
  setSessions(produce(s => { if (!s.find(x => x.id === session.id)) s.push(session) }))
  seedSessionAggregates(session)
  setOutputItems(session.id, [])
  return session
}

/** A session started by handing another one off: it has a parent but, unlike a fork, no fork point. */
export const isHandoffSession = (s: Pick<Session, 'parentSessionId' | 'forkedAtMessageUuid'>) =>
  !!s.parentSessionId && !s.forkedAtMessageUuid

/**
 * Hand `sourceSessionId` off to another harness in the same task. The target
 * session starts idle with the handoff packet attached in its composer, so the
 * user can add their own context before sending.
 */
export async function handOffSession(sourceSessionId: string, targetAgentType: AgentType, model?: string, account?: AccountSelection): Promise<Session> {
  const { session, attachment } = await ipc.createSessionHandoff(sourceSessionId, targetAgentType, model, account)
  setSessions(produce(s => { if (!s.find(x => x.id === session.id)) s.push(session) }))
  seedSessionAggregates(session)
  setOutputItems(session.id, [])
  saveDraftAttachments(session.id, [attachment])
  return session
}

/** Continue a Claude session started outside Verun, history included. */
export async function adoptOutsideSession(taskId: string, outside: OutsideSession): Promise<Session> {
  const session = await ipc.adoptOutsideSession(taskId, outside)
  // Rust broadcasts session-created too; dedup against it landing first.
  setSessions(produce(s => { if (!s.find(x => x.id === session.id)) s.push(session) }))
  seedSessionAggregates(session)
  return session
}

export async function reopenSession(sessionId: string): Promise<Session> {
  const session = await ipc.reopenSession(sessionId)
  // Rust broadcasts session-created on reopen (mirrors createSession); same
  // dedup against the broadcast landing before this await resolves.
  setSessions(produce(s => { if (!s.find(x => x.id === session.id)) s.push(session) }))
  seedSessionAggregates(session)
  return session
}

export function updateSessionModel(sessionId: string, model: string | null) {
  setSessions(s => s.id === sessionId, 'model', model)
  ipc.updateSessionModel(sessionId, model)
}

export function renameSession(sessionId: string, name: string) {
  const trimmed = name.trim()
  if (!trimmed) return
  setSessions(s => s.id === sessionId, 'name', trimmed)
  void ipc.renameSession(sessionId, trimmed).catch(() => {})
}

export async function moveSessionToNewTask(sessionId: string): Promise<TaskWithSession> {
  const result = await ipc.moveSessionToNewTask(sessionId)
  setTasks(prev => prev.some(t => t.id === result.task.id) ? prev : [result.task, ...prev])
  setSessions(produce(list => {
    const idx = list.findIndex(s => s.id === result.session.id)
    if (idx >= 0) list[idx] = result.session
    else list.push(result.session)
  }))
  seedSessionAggregates(result.session)
  return result
}

/**
 * Sends `message` on the session. Resolves `true` once the backend has taken
 * it, and `false` when the session's account stopped it (signed out, removed):
 * the user has been shown the account toast with a way to fix it, so there is
 * nothing to catch, and the message is out of the chat again. A caller that
 * reports success, or clears something it sends from, has to check which, and
 * give that back on `false`. Any other error is thrown.
 */
export async function sendMessage(sessionId: string, message: string, attachments?: AttachmentRef[], model?: string, planMode?: boolean, thinkingMode?: boolean, fastMode?: boolean): Promise<boolean> {
  const images = attachments?.filter(a => a.mimeType.startsWith('image/'))
  const files = attachments?.filter(a => !a.mimeType.startsWith('image/'))

  const item: OutputItem = {
    kind: 'userMessage',
    text: message,
    timestamp: Date.now(),
    ...(images && images.length > 0 ? { images } : {}),
    ...(files && files.length > 0 ? { files } : {}),
  }

  setOutputItems(produce(store => {
    const existing = store[sessionId]
    if (existing) {
      existing.push(item)
    } else {
      store[sessionId] = [item]
    }
  }))
  setSessions(s => s.id === sessionId, 'status', 'running')
  try {
    await ipc.sendMessage(sessionId, message, attachments, model, planMode, thinkingMode, fastMode)
    return true
  } catch (e) {
    setSessions(s => s.id === sessionId, 'status', 'idle')
    if (notifyAccountError(e)) {
      // Nothing was sent and the backend saved nothing of it, so the chat must
      // not go on showing the message.
      removeOutputItem(sessionId, item)
      return false
    }
    throw e
  }
}

/** Takes `item` out of the session's output, wherever it is now. */
function removeOutputItem(sessionId: string, item: OutputItem) {
  setOutputItems(produce(store => {
    const items = store[sessionId]
    if (!items) return
    // The newest items are last, and a message was appended a moment ago.
    for (let i = items.length - 1; i >= 0; i--) {
      if (unwrap(items[i]) === item) {
        items.splice(i, 1)
        return
      }
    }
  }))
}

/**
 * Sends a step that was just taken off the queue (`dequeueArmedStep`,
 * `extractStep`). When the session's account stops the send, the step goes back
 * on the queue where it was, and the queue is paused: nothing is lost, and
 * nothing retries by itself. It is sent, or armed again, once the account works.
 */
export async function sendStep(step: Step): Promise<boolean> {
  const attachments = step.attachmentsJson ? deserializeAttachments(step.attachmentsJson) : undefined
  const sent = await sendMessage(step.sessionId, step.message, attachments, step.model ?? undefined, step.planMode ?? undefined, step.thinkingMode ?? undefined, step.fastMode ?? undefined)
  if (!sent) {
    restoreStep({ ...step, armed: false })
    disarmAllSteps(step.sessionId)
  }
  return sent
}

export async function abortMessage(sessionId: string) {
  setAbortingSessions(sessionId, true)
  setSessions(s => s.id === sessionId, 'status', 'idle')
  try {
    await ipc.abortMessage(sessionId)
  } catch (e) {
    setAbortingSessions(produce(store => { delete store[sessionId] }))
    setSessions(s => s.id === sessionId, 'status', 'running')
    throw e
  }
}

/// Steer: queue the new message as an armed step, then abort the current turn.
/// session-aborted fires once graceful shutdown is done, and its listener
/// drains the armed step. Sending inline races the interrupt and hits Rust's
/// busy guard, which silently fails and leaves the UI desynced.
export async function steerSession(
  sessionId: string,
  message: string,
  attachments: AttachmentRef[] | undefined,
  model: string | undefined,
  planMode: boolean | undefined,
  thinkingMode: boolean | undefined,
  fastMode: boolean | undefined,
) {
  addStep({ sessionId, message, attachments, armed: true, model, planMode, thinkingMode, fastMode })
  await abortMessage(sessionId)
}

function isMissingApprovalError(e: unknown): boolean {
  const msg = e instanceof Error ? e.message : String(e)
  return msg.includes('No pending approval') || msg.includes('no_pending_approval')
}

async function sendApprovalResponse(
  requestId: string,
  sessionId: string,
  behavior: 'allow' | 'deny' | 'cancel',
  updatedInput?: Record<string, unknown>,
  message?: string,
) {
  try {
    await ipc.respondToApproval(requestId, behavior, updatedInput, message)
  } catch (e) {
    if (!isMissingApprovalError(e)) throw e
  }
  removeApproval(requestId, sessionId)
}

/** `updatedInput` runs the tool with something other than what it asked for. */
export async function approveToolUse(requestId: string, sessionId: string, updatedInput?: Record<string, unknown>) {
  await sendApprovalResponse(requestId, sessionId, 'allow', updatedInput)
}

export async function denyToolUse(requestId: string, sessionId: string, message?: string) {
  await sendApprovalResponse(requestId, sessionId, 'deny', undefined, message)
}

export async function answerQuestion(requestId: string, sessionId: string, answers: Record<string, string>, originalInput: Record<string, unknown>) {
  await sendApprovalResponse(requestId, sessionId, 'allow', { ...originalInput, answers })
}

// Answer an MCP server's question (McpElicitation pseudo approval).
export async function respondToElicitation(requestId: string, sessionId: string, action: 'accept' | 'decline' | 'cancel', content?: Record<string, unknown>) {
  const behavior = action === 'accept' ? 'allow' : action === 'decline' ? 'deny' : 'cancel'
  await sendApprovalResponse(requestId, sessionId, behavior, content)
}

function reconcilePendingApprovals(pending: ToolApprovalRequest[]) {
  const nextBySession = new Map<string, ToolApprovalRequest[]>()
  for (const req of pending) {
    const list = nextBySession.get(req.sessionId)
    if (list) {
      if (!list.some(e => e.requestId === req.requestId)) list.push(req)
    } else {
      nextBySession.set(req.sessionId, [req])
    }
  }
  setPendingApprovals(produce(store => {
    for (const sid of Object.keys(store)) {
      if (!nextBySession.has(sid)) delete store[sid]
    }
    for (const [sid, list] of nextBySession) {
      store[sid] = list
    }
  }))
}

function removeApproval(requestId: string, sessionId: string) {
  setPendingApprovals(produce(store => {
    const list = store[sessionId]
    if (list) {
      const idx = list.findIndex(r => r.requestId === requestId)
      if (idx >= 0) list.splice(idx, 1)
      if (list.length === 0) delete store[sessionId]
    }
  }))
}

export async function closeSession(sessionId: string) {
  // Clear any steps
  clearSteps(sessionId)
  // Remove from local store
  setSessions(prev => prev.filter(s => s.id !== sessionId))
  // Clean up output and usage from memory
  setOutputItems(produce(store => { delete store[sessionId] }))
  setSessionCosts(produce(store => { delete store[sessionId] }))
  setSessionTokens(produce(store => { delete store[sessionId] }))
  setAbortingSessions(produce(store => { delete store[sessionId] }))
  loadedSessionOutputs.delete(sessionId)
  outputPageState.delete(sessionId)
  // Persist closure to DB (status = 'closed', filtered from future loads)
  await ipc.closeSession(sessionId)
}

// Sessions whose output_lines have been pulled from SQLite in this window.
// Live streaming (session-output events) keeps the in-memory store fresh after
// the first load, so re-fetching on every task/session switch is pure waste —
// and it's not cheap: every NDJSON line round-trips through JSON.parse.
// Invalidated on clearOutputItems, closeSession, session-removed.
const loadedSessionOutputs = new Set<string>()

// Initial hydration is intentionally tight: 250 NDJSON lines parses + paints
// in a few tens of ms even on long-running sessions. Older history is fetched
// on demand via loadOlderOutputLines when the chat scrolls near the top.
export const INITIAL_OUTPUT_LINES_LIMIT = 250
export const OLDER_OUTPUT_PAGE_SIZE = 250

interface OutputPageState {
  oldestLineId: number | null
  hasMore: boolean
  loading: boolean
}
const outputPageState = new Map<string, OutputPageState>()

export function hasMoreOutputLines(sessionId: string): boolean {
  return outputPageState.get(sessionId)?.hasMore ?? false
}

export async function loadOutputLines(sessionId: string) {
  if (loadedSessionOutputs.has(sessionId)) return
  const lines = await ipc.getOutputLines(sessionId, INITIAL_OUTPUT_LINES_LIMIT)
  loadedSessionOutputs.add(sessionId)
  outputPageState.set(sessionId, {
    oldestLineId: lines.length > 0 ? lines[0].id : null,
    hasMore: lines.length === INITIAL_OUTPUT_LINES_LIMIT,
    loading: false,
  })
  const items: OutputItem[] = []
  for (const l of lines) {
    const parsed = parseNdjsonLine(l.line, l.emittedAt)
    if (parsed) items.push(...parsed)
  }
  // Don't overwrite live items (from sendMessage/streaming) when DB returned nothing
  const current = outputItems[sessionId]
  if (current && current.length > 0 && items.length === 0) return
  setOutputItems(sessionId, items)
}

/** Fetch the next page of older output_lines and prepend them to the in-memory
 *  store. Returns the number of OutputItems added, or 0 when there's nothing
 *  more to load (or a fetch is already in flight). */
export async function loadOlderOutputLines(sessionId: string): Promise<number> {
  const state = outputPageState.get(sessionId)
  if (!state || !state.hasMore || state.loading || state.oldestLineId == null) return 0
  state.loading = true
  try {
    const lines = await ipc.getOutputLines(sessionId, OLDER_OUTPUT_PAGE_SIZE, state.oldestLineId)
    if (lines.length === 0) {
      state.hasMore = false
      return 0
    }
    const olderItems: OutputItem[] = []
    for (const l of lines) {
      const parsed = parseNdjsonLine(l.line, l.emittedAt)
      if (parsed) olderItems.push(...parsed)
    }
    const current = outputItems[sessionId] ?? []
    setOutputItems(sessionId, [...olderItems, ...current])
    state.oldestLineId = lines[0].id
    state.hasMore = lines.length === OLDER_OUTPUT_PAGE_SIZE
    return olderItems.length
  } finally {
    state.loading = false
  }
}

/** Re-parse a persisted NDJSON line back into OutputItems (mirrors Rust parse_sdk_event) */
function parseNdjsonLine(line: string, emittedAt?: number): OutputItem[] | null {
  let v: Record<string, unknown>
  try {
    v = JSON.parse(line)
  } catch {
    return null
  }

  const type = v.type as string | undefined

  // Our synthetic user message
  if (type === 'verun_user_message') {
    const rawAtts = v.attachments
    const refs: AttachmentRef[] = Array.isArray(rawAtts)
      ? rawAtts
          .filter((a): a is Record<string, unknown> => typeof a === 'object' && a !== null)
          .filter(a => typeof (a as { hash?: unknown }).hash === 'string'
            && typeof (a as { mimeType?: unknown }).mimeType === 'string')
          .map(a => ({
            hash: String(a.hash),
            mimeType: String(a.mimeType),
            name: String(a.name ?? ''),
            size: Number(a.size ?? 0),
          }))
      : []
    const images = refs.filter(a => a.mimeType.startsWith('image/'))
    const files = refs.filter(a => !a.mimeType.startsWith('image/'))
    // ScheduleWakeup-fired turns persist the model's `reason` so the chat
    // renders a wakeup marker instead of a user bubble on reload (issue #230).
    const wakeupReason = typeof v.wakeup_reason === 'string'
      ? (v.wakeup_reason as string)
      : undefined
    return [{
      kind: 'userMessage',
      text: v.text as string,
      timestamp: emittedAt,
      ...(images.length > 0 ? { images } : {}),
      ...(files.length > 0 ? { files } : {}),
      ...(wakeupReason !== undefined ? { wakeupReason } : {}),
    }]
  }

  // Per-turn snapshot marker — attach the message uuid to the most recent
  // assistant block so the "fork from here" affordance has a stable id.
  if (type === 'verun_turn_snapshot') {
    const uuid = v.messageUuid as string | undefined
    if (uuid) return [{ kind: 'turnSnapshot', messageUuid: uuid }]
    return null
  }

  // Pre-parsed items persisted by Rust - all agent-specific parsing lives in Rust only
  if (type === 'verun_items') {
    const items = v.items as OutputItem[]
    if (!items?.length) return null
    for (const item of items) {
      if (item.kind === 'turnEnd' && emittedAt && !item.timestamp) {
        (item as any).timestamp = emittedAt
      }
    }
    return items
  }

  return null
}

export async function clearOutputItems(sessionId: string) {
  setOutputItems(sessionId, [])
  setSessionCosts(produce(store => { delete store[sessionId] }))
  setSessionTokens(produce(store => { delete store[sessionId] }))
  setSessionCompacting(produce(store => { delete store[sessionId] }))
  clearSessionCliCommands(sessionId)
  loadedSessionOutputs.delete(sessionId)
  outputPageState.delete(sessionId)
  // Also clear the Claude session context + persisted output in DB
  await ipc.clearSession(sessionId)
  setSessions(s => s.id === sessionId, 'resumeSessionId', null)
}

/**
 * Append an ephemeral UI-only system note to a session's chat stream (e.g.
 * output of local slash commands like `/context`, `/cost`, `/mcp`). Never
 * written to SQLite so transcripts and forks stay clean.
 */
export function appendLocalSystemMessage(sessionId: string, text: string) {
  setOutputItems(produce(store => {
    if (!store[sessionId]) store[sessionId] = []
    store[sessionId].push({ kind: 'system', text })
  }))
}

/** Rename a session in SQLite and reflect the new title immediately in the store. */
export async function renameSessionTitle(sessionId: string, name: string) {
  const trimmed = name.trim()
  if (!trimmed) return
  await ipc.renameSession(sessionId, trimmed)
  setSessions(s => s.id === sessionId, 'name', trimmed)
}

export async function syncSessionStatuses() {
  try {
    const activeIds = await ipc.getActiveSessions()
    const activeSet = new Set(activeIds)
    for (const s of sessions) {
      if (s.status === 'running' && !activeSet.has(s.id)) {
        setSessions(sess => sess.id === s.id, 'status', 'idle')
      } else if (s.status !== 'running' && activeSet.has(s.id)) {
        setSessions(sess => sess.id === s.id, 'status', 'running')
      }
    }
  } catch {
    // Backend may not be ready yet during startup
  }
}

/** Try to drain armed steps — call after editing finishes if session might be idle */
export function tryDrainSteps(sessionId: string) {
  const session = sessions.find(s => s.id === sessionId)
  if (session?.status === 'idle') {
    const next = dequeueArmedStep(sessionId)
    if (next) sendStep(next)
  }
}

const EMPTY_SESSIONS: Session[] = []

const sessionIndex = createRoot(() => createMemo(() => {
  const byId = new Map<string, Session>()
  const byTask = new Map<string, Session[]>()
  for (const s of sessions) {
    if (!byId.has(s.id)) byId.set(s.id, s)
    let list = byTask.get(s.taskId)
    if (!list) {
      list = []
      byTask.set(s.taskId, list)
    }
    list.push(s)
  }
  return { byId, byTask }
}))

export const sessionsForTask = (taskId: string) =>
  sessionIndex().byTask.get(taskId) ?? EMPTY_SESSIONS

export const sessionById = (id: string) =>
  sessionIndex().byId.get(id)

/** Sessions already told that Claude's auto mode isn't available to them. */
const toldAutoModeUnavailable = new Set<string>()

/** A session on the Auto tier runs without Claude's auto mode (its model or
 *  account can't use it), so Verun asks instead. Every turn reports it again;
 *  the user is told once per session. */
function tellAutoModeUnavailable(sessionId: string) {
  if (toldAutoModeUnavailable.has(sessionId)) return
  toldAutoModeUnavailable.add(sessionId)
  addToast("Claude's auto mode isn't available for this model or account, so Verun will ask instead.", 'info', { duration: 8000 })
}

// Event listeners — call once at app mount

let listenersInitialized = false

export async function initSessionListeners() {
  if (listenersInitialized) return
  listenersInitialized = true

  await listen<SessionOutputEvent>('session-output', (event) => {
    const { sessionId, items } = event.payload
    const now = Date.now()
    for (const item of items) {
      if ((item.kind === 'userMessage' || item.kind === 'turnEnd') && !item.timestamp) {
        (item as { timestamp?: number }).timestamp = now
      }
    }
    setOutputItems(produce(store => {
      const existing = store[sessionId]
      if (existing) {
        existing.push(...items)
        if (existing.length >= MAX_ITEMS_IN_MEMORY + OUTPUT_TRIM_CHUNK) {
          store[sessionId] = existing.slice(-MAX_ITEMS_IN_MEMORY)
        }
      } else {
        store[sessionId] = [...items]
      }
    }))
    for (const item of items) {
      if (item.kind === 'turnEnd') {
        if (item.cost) {
          setSessionCosts(produce(store => {
            store[sessionId] = (store[sessionId] || 0) + item.cost!
          }))
        }
        if (item.inputTokens || item.outputTokens) {
          setSessionTokens(produce(store => {
            const prev = store[sessionId] || { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }
            store[sessionId] = {
              input: prev.input + (item.inputTokens || 0),
              output: prev.output + (item.outputTokens || 0),
              cacheRead: prev.cacheRead + (item.cacheReadTokens || 0),
              cacheWrite: prev.cacheWrite + (item.cacheWriteTokens || 0),
            }
          }))
        }
      } else if (item.kind === 'codexPlanDelta') {
        appendCodexLivePlanDelta(sessionId, item.itemId, item.delta)
      } else if (item.kind === 'codexPlanReady') {
        // Flip from live streaming → file-backed viewer. MessageInput's
        // existing effect watches `planFilePathForSession` and reads the
        // markdown off disk so it restores on session reopen for free.
        clearCodexLivePlan(sessionId)
        if (item.filePath) {
          setPlanFilePathForSession(sessionId, item.filePath)
        }
      } else if (item.kind === 'userMessage') {
        // A new user turn invalidates any unresolved plan buffer.
        clearCodexLivePlan(sessionId)
      }
    }
  })

  await listen<SessionStatusEvent>('session-status', (event) => {
    const { sessionId, status, error } = event.payload
        setSessions(s => s.id === sessionId, 'status', status)
    setSessions(s => s.id === sessionId, 'error', status === 'error' ? error : undefined)
    // Clear pending approvals and compacting indicator when session stops running
    if (clearsPendingApprovals(status)) {
      setPendingApprovals(produce(store => { delete store[sessionId] }))
      setSessionCompacting(produce(store => { delete store[sessionId] }))
    }
    // Drain armed steps on idle — but only if this idle didn't come from an
    // abort that's still graceful-shutting-down. Spawning a new `--resume`
    // process while the old one is still writing its JSONL races the transcript
    // and the queued message gets eaten. Deferred drain happens in the
    // `session-aborted` listener below.
    if (status === 'idle' && !abortingSessions[sessionId]) {
      const next = dequeueArmedStep(sessionId)
      if (next) sendStep(next)
    }
    // Disarm all steps on error (keep them, just stop auto-send)
    if (status === 'error') {
      disarmAllSteps(sessionId)
    }
    // Notifications and unread markers: store/sessionNotifications.
  })

  await listen<ToolApprovalRequest>('tool-approval-request', (event) => {
    const req = event.payload
    setPendingApprovals(produce(store => {
      const existing = store[req.sessionId]
      if (existing) {
        if (!existing.some(e => e.requestId === req.requestId)) {
          existing.push(req)
        }
      } else {
        store[req.sessionId] = [req]
      }
    }))
  })

  await listen<{ requestId: string; sessionId: string }>('tool-approval-resolved', (event) => {
    removeApproval(event.payload.requestId, event.payload.sessionId)
  })

  await listen<{ sessionId: string; servers: McpServerStatus[] }>('mcp-servers', (event) => {
    setSessionMcpServers(event.payload.sessionId, event.payload.servers)
  })

  await listen<{ sessionId: string; commands: string[] }>('session-slash-commands', (event) => {
    setSessionCliCommands(event.payload.sessionId, event.payload.commands)
  })

  await listen<{ sessionId: string; compacting: boolean }>('session-compacting', (event) => {
    const { sessionId, compacting } = event.payload
    if (compacting) {
      setSessionCompacting(sessionId, true)
    } else {
      setSessionCompacting(produce(store => { delete store[sessionId] }))
    }
  })

  await listen<{ sessionId: string; name: string }>('session-name', (event) => {
    const { sessionId, name } = event.payload
    setSessions(s => s.id === sessionId, 'name', name)
  })

  await listen<{ sessionId: string; resumeSessionId: string }>('session-resume-id', (event) => {
    const { sessionId, resumeSessionId } = event.payload
    setSessions(s => s.id === sessionId, 'resumeSessionId', resumeSessionId || null)
  })

  await listen<string>('session-aborted', (event) => {
    const sid = event.payload
    setAbortingSessions(produce(store => { delete store[sid] }))
    // Now that graceful shutdown is done, drain any armed step that the
    // session-status:idle listener skipped to avoid racing the transcript.
    const session = sessions.find(s => s.id === sid)
    if (session?.status === 'idle') {
      const next = dequeueArmedStep(sid)
      if (next) sendStep(next)
    }
  })

  // Cross-window session lifecycle. New sessions or closes happening in another
  // window must reflect locally so the sidebar's per-task phase chip stays in
  // sync without forcing a full reload.
  await listen<Session>('session-created', (event) => {
    const s = event.payload
    if (sessions.some(x => x.id === s.id)) return
    setSessions(produce(list => { list.push(s) }))
    seedSessionAggregates(s)
  })

  await listen<{ session: Session; fromTaskId: string }>('session-moved', (event) => {
    const { session: moved } = event.payload
    setSessions(produce(list => {
      const idx = list.findIndex(x => x.id === moved.id)
      if (idx >= 0) list[idx] = moved
      else list.push(moved)
    }))
    seedSessionAggregates(moved)
  })

  await listen<{ sessionId: string; taskId: string | null }>('session-removed', (event) => {
    const { sessionId } = event.payload
    setSessions(prev => prev.filter(s => s.id !== sessionId))
    setOutputItems(produce(store => { delete store[sessionId] }))
    setPendingApprovals(produce(store => { delete store[sessionId] }))
    setSessionCosts(produce(store => { delete store[sessionId] }))
    setSessionTokens(produce(store => { delete store[sessionId] }))
    setSessionCompacting(produce(store => { delete store[sessionId] }))
    clearSessionCliCommands(sessionId)
    loadedSessionOutputs.delete(sessionId)
    outputPageState.delete(sessionId)
    clearSteps(sessionId)
  })

  await listen<{ taskId: string; name: string }>('task-name', (event) => {
    const { taskId, name } = event.payload
    setTasks(t => t.id === taskId, 'name', name)
  })

  await listen<PolicyAutoApprovedEvent>('policy-auto-approved', (event) => {
    const { sessionId } = event.payload
    setAutoApprovedCounts(produce(store => {
      store[sessionId] = (store[sessionId] || 0) + 1
    }))
  })

  await listen<AutoModeUnavailableEvent>('claude-auto-mode-unavailable', (event) => {
    tellAutoModeUnavailable(event.payload.sessionId)
  })

  await listen<RateLimitInfo>('rate-limit-info', (event) => {
    // The newest report is the whole picture for its account, so it replaces
    // the entry. A plain set would merge it into the older one and keep fields
    // the newer report no longer has.
    setRateLimitByAccount(event.payload.accountKey, reconcile(event.payload))
  })

  // Re-fetch any pending approvals that survived a frontend reload
  try {
    const pending = await ipc.getPendingApprovals()
    for (const req of pending) {
      setPendingApprovals(produce(store => {
        const existing = store[req.sessionId]
        if (existing) {
          if (!existing.some(e => e.requestId === req.requestId)) {
            existing.push(req)
          }
        } else {
          store[req.sessionId] = [req]
        }
      }))
    }
  } catch {
    // getPendingApprovals may not be available yet during startup
  }
}

export function clearSessionContextsForTask(taskId: string) {
  for (const s of sessionsForTask(taskId)) clearSessionContext(s.id)
}

export function cleanupSessionStorage(sessionId: string) {
  clearDraft(sessionId)
}
