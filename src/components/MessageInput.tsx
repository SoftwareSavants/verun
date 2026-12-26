import { Component, createMemo, createSignal, createEffect, on, Show, For, onMount, onCleanup } from 'solid-js'
import { sendMessage, abortMessage, steerSession, clearOutputItems, appendLocalSystemMessage, renameSessionTitle, pendingApprovals, approveToolUse, denyToolUse, answerQuestion, respondToElicitation, sessionCosts, sessionTokens, outputItems, tryDrainSteps, sessionById, updateSessionModel, rateLimitFor, sendStep } from '../store/sessions'
import { planModeForSession, setPlanModeForSession, thinkingModeForSession, setThinkingModeForSession, fastModeForSession, setFastModeForSession, planFilePathForSession, setPlanFilePathForSession, codexLivePlanForSession } from '../store/sessionContext'
import { addToast, selectedTaskId, chatPrefillRequest, setChatPrefillRequest, showTaskBoard, showSettings, showArchived } from '../store/ui'
import { isSetupRunning, setupFailed, queueMessage, queuedMessages, clearQueuedMessage } from '../store/setup'
import { taskById } from '../store/tasks'
import { addStep, getSteps, updateStep, extractStep } from '../store/steps'
import { ModelSelector } from './ModelSelector'
import { CommandPalette } from './CommandPalette'
import { FileMention } from './FileMention'
import { openFile } from '../store/editorView'
import { renderMarkdown, handleMarkdownLinkClick, getWorktreePath } from '../lib/markdown'
import { primeSkills, type Command, type SkillContext } from '../store/commands'
import { projectById } from '../store/projects'
import { ArrowUp, Square, X, Plus, ShieldAlert, HelpCircle, Shield, ShieldCheck, ListChecks, Brain, Minimize2, Maximize2, Loader2, Activity, ListPlus, Check } from 'lucide-solid'
import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { clsx } from 'clsx'
import type { AttachmentRef, TrustLevel, AgentType } from '../types'
import { agents } from '../store/agents'
import * as ipc from '../lib/ipc'
import { copyToClipboard } from '../lib/clipboard'
import { Popover } from './Popover'
import { ImageViewer } from './ImageViewer'
import { BlobImage } from './BlobImage'
import { ImageHoverPreview } from './InlineImageBadge'
import { FileChip } from './FileChip'
import { formatImageRef, referencedImageIndices, removeImageRefAndRenumber, syncRemovedImageRefs } from '../lib/imageRefs'
import { openSideQuestion } from '../store/sideQuestion'
import { serializeAttachments, deserializeAttachments, uploadAttachments } from '../lib/binary'
import { clearDraft, loadDraftAttachments, loadDraftMessage, onDraftAppended, saveDraftAttachments, saveDraftMessage } from '../store/sessionDrafts'
import { formatCost as fmtCost, formatTokens as fmtTokens, formatDurationShort } from '../lib/format'
import { decidePlanAction } from '../lib/planAction'
import { isImagePath, mentionPathForFile } from '../lib/composerFiles'
import { extractDroppedText, hasDraggedFiles, readDroppedTextFiles } from '../lib/composerDrop'
import { formatMention } from '../lib/mentions'
import { decideQuestionKeyAction, QUESTION_SKIP_MESSAGE } from '../lib/questionKeyAction'
import { decideApprovalKeyAction } from '../lib/approvalKeyAction'
import { ELICITATION_TOOL_NAME } from '../lib/mcpElicitation'
import { McpElicitationCard } from './McpElicitationCard'
import { McpStatusChip } from './McpStatusChip'
import { accountKey, inheritedSelection } from '../lib/accounts'
import { openNewSession } from '../lib/newSession'
import { forkInTask } from '../store/fork'
import { mcpServers } from '../store/mcpServers'
import {
  isAppSlashCommand,
  formatContextUsageSummary,
  formatCostSummary,
  formatMcpSummary,
  findMatchingModel,
  extractLastAssistantReply,
} from '../lib/slashCommands'
import { fileDrag, onFileDrop } from '../store/fileDrag'
import { registerDictationTarget, voiceState, voiceAutoSend, showVoiceFloatingPill, stopDictation } from '../store/voice'
import { insertDictation, dictationInsertText } from '../lib/dictationInsert'
import { DictationControl } from './DictationControl'
import { ComposerEditor, type ComposerEditorHandle } from './ComposerEditor'

interface Props {
  sessionId: string | null
  isRunning: boolean
}

const SUPPORTED_IMAGE_TYPES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp'])
const MAX_FILE_SIZE = 10 * 1024 * 1024

async function fileToAttachmentRef(file: File): Promise<AttachmentRef | null> {
  if (!SUPPORTED_IMAGE_TYPES.has(file.type)) return null
  if (file.size > MAX_FILE_SIZE) return null
  try {
    const buf = await file.arrayBuffer()
    const refs = await uploadAttachments([{ name: file.name, mimeType: file.type, data: new Uint8Array(buf) }])
    return refs[0] ?? null
  } catch {
    return null
  }
}

const PLAN_EXPANDED_KEY = 'verun:planExpanded'

function getPlanExpanded(): boolean {
  const v = localStorage.getItem(PLAN_EXPANDED_KEY)
  return v === null ? true : v === 'true'
}

const [planExpanded, _setPlanExpanded] = createSignal(getPlanExpanded())

function setPlanExpanded(v: boolean) {
  _setPlanExpanded(v)
  localStorage.setItem(PLAN_EXPANDED_KEY, String(v))
}

// ---------------------------------------------------------------------------
// Usage chip + popover (rate limit info + session cost/tokens)
// ---------------------------------------------------------------------------

const [showUsagePopover, setShowUsagePopover] = createSignal(false)

type TrustOption = { value: TrustLevel; title: string; subtitle: string }

/** The tool policies, for a session of `agentType`. Auto runs Claude in Claude
 *  Code's own auto mode, and other agents in their own native modes. */
function trustOptions(agentType: string | undefined): ReadonlyArray<TrustOption> {
  return [
    { value: 'supervised', title: 'Ask every time', subtitle: 'Approve each tool call' },
    {
      value: 'normal',
      title: 'Auto',
      subtitle: agentType === 'claude' ? "Claude's auto mode decides" : 'The agent decides, asks when unsure',
    },
    { value: 'full_auto', title: 'Full auto', subtitle: 'No prompts. Anything goes.' },
  ]
}

function formatResetTime(epochSec: number): string {
  const d = new Date(epochSec * 1000)
  const now = new Date()
  const isToday = d.getUTCDate() === now.getUTCDate() && d.getUTCMonth() === now.getUTCMonth() && d.getUTCFullYear() === now.getUTCFullYear()
  const h = d.getUTCHours()
  const ampm = h >= 12 ? 'pm' : 'am'
  const h12 = h % 12 || 12
  if (isToday) return `${h12}${ampm} UTC`
  const months = ['Jan','Feb','Mar','Apr','May','Jun','Jul','Aug','Sep','Oct','Nov','Dec']
  return `${months[d.getUTCMonth()]} ${d.getUTCDate()} · ${h12}${ampm} UTC`
}

function UsageChip(chipProps: { sessionId: string | null }) {
  const cost = () => {
    const sid = chipProps.sessionId
    return sid ? (sessionCosts[sid] || 0) : 0
  }
  const tokens = () => {
    const sid = chipProps.sessionId
    return sid ? sessionTokens[sid] : undefined
  }
  const session = () => {
    const sid = chipProps.sessionId
    return sid ? sessionById(sid) : undefined
  }
  // Only Claude reports rate limits, and each Claude account has its own.
  const rl = () => {
    const s = session()
    return s?.agentType === 'claude' ? rateLimitFor(accountKey(s.agentType, s.accountId)) : null
  }

  const hasAnything = () => cost() > 0 || tokens() || rl()
  const hasCache = () => {
    const t = tokens()
    return !!t && (t.cacheRead > 0 || t.cacheWrite > 0)
  }

  const chipLabel = () => {
    const c = cost()
    const r = rl()
    if (c > 0 && r) return `${fmtCost(c)} · resets in ${formatDurationShort(r.resetsAt * 1000 - Date.now())}`
    if (c > 0) return fmtCost(c)
    if (r) return `resets in ${formatDurationShort(r.resetsAt * 1000 - Date.now())}`
    return 'Usage'
  }

  let usageBtnRef: HTMLButtonElement | undefined
  const [usagePos, setUsagePos] = createSignal<{ x: number; y: number } | undefined>()

  return (
    <Show when={hasAnything()}>
      <div class="relative">
        <button
          ref={usageBtnRef}
          class={clsx(
            'flex items-center gap-1.5 px-2 py-1 rounded-md text-[11px] transition-colors',
            rl()?.isUsingOverage
              ? 'text-status-error/80 hover:text-status-error hover:bg-status-error/10'
              : 'text-text-muted hover:text-text-secondary hover:bg-surface-2'
          )}
          onClick={() => {
            if (!showUsagePopover() && usageBtnRef) {
              const r = usageBtnRef.getBoundingClientRect()
              setUsagePos({ x: r.left, y: r.top - 6 })
            }
            setShowUsagePopover(!showUsagePopover())
          }}
          title="Usage info"
        >
          <Activity size={13} />
          <span>{chipLabel()}</span>
        </button>
        <Popover
          open={showUsagePopover()}
          onClose={() => setShowUsagePopover(false)}
          pos={usagePos()}
          placement="above"
          class="w-72 max-w-[calc(100vw-2rem)] overflow-hidden"
        >
          {/* Prominent cost header */}
          <Show when={cost() > 0}>
            <div class="px-4 pt-3.5 pb-3.5">
              <div class="text-[10px] uppercase tracking-wider text-text-muted font-medium mb-1">Session cost</div>
              <div class="text-[22px] leading-none font-mono font-semibold text-text-primary tabular-nums">{fmtCost(cost())}</div>
            </div>
          </Show>

          {/* Rate limit windows (Claude only) */}
          <Show when={rl()}>
            {(() => {
              const r = rl()!
              return (
                <div class={clsx(
                  'px-4 py-3 space-y-2.5',
                  cost() > 0 && 'border-t-1 border-t-solid border-t-border-subtle'
                )}>
                  <div class="text-[10px] uppercase tracking-wider text-text-muted font-medium">Rate limits</div>
                  <div>
                    <div class="flex items-baseline justify-between gap-3">
                      <span class="text-[11px] font-medium text-text-secondary">Current session</span>
                      <span class="text-[10px] font-mono tabular-nums text-text-muted">{formatDurationShort(r.resetsAt * 1000 - Date.now())}</span>
                    </div>
                    <div class="text-[10px] text-text-dim mt-0.5 truncate">Resets {formatResetTime(r.resetsAt)}</div>
                  </div>
                  <Show when={r.overageResetsAt > 0}>
                    <div class={clsx(
                      'rounded-md px-2.5 py-2',
                      r.isUsingOverage ? 'bg-status-error/8 ring-1 ring-status-error/20' : 'bg-surface-3/50 ring-1 ring-outline/6'
                    )}>
                      <div class="flex items-baseline justify-between gap-3">
                        <div class="flex items-center gap-1.5 min-w-0">
                          <span class={clsx(
                            'text-[11px] font-medium truncate',
                            r.isUsingOverage ? 'text-status-error' : 'text-text-secondary'
                          )}>Overage window</span>
                          <Show when={r.isUsingOverage}>
                            <span class="text-[9px] px-1.5 py-0.5 rounded-sm bg-status-error/20 text-status-error font-semibold uppercase tracking-wider flex-shrink-0">Active</span>
                          </Show>
                        </div>
                        <span class="text-[10px] font-mono tabular-nums text-text-muted flex-shrink-0">{formatDurationShort(r.overageResetsAt * 1000 - Date.now())}</span>
                      </div>
                      <div class={clsx(
                        'text-[10px] mt-0.5 truncate',
                        r.isUsingOverage ? 'text-status-error/70' : 'text-text-dim'
                      )}>Resets {formatResetTime(r.overageResetsAt)}</div>
                    </div>
                  </Show>
                </div>
              )
            })()}
          </Show>

          {/* Session token breakdown */}
          <Show when={tokens()}>
            <div class={clsx(
              'px-4 py-3',
              (cost() > 0 || rl()) && 'border-t-1 border-t-solid border-t-border-subtle'
            )}>
              <div class="text-[10px] uppercase tracking-wider text-text-muted font-medium mb-2">Tokens</div>
              <div class="grid grid-cols-[1fr_auto] gap-y-1.5 gap-x-4 text-[11px] items-baseline">
                <span class="text-text-dim">Input</span>
                <span class="text-text-secondary font-mono tabular-nums text-right">{fmtTokens(tokens()!.input)}</span>
                <Show when={hasCache()}>
                  <Show when={tokens()!.cacheRead > 0}>
                    <span class="text-text-dim">Cached read</span>
                    <span class="text-text-secondary font-mono tabular-nums text-right">{fmtTokens(tokens()!.cacheRead)}</span>
                  </Show>
                  <Show when={tokens()!.cacheWrite > 0}>
                    <span class="text-text-dim">Cached write</span>
                    <span class="text-text-secondary font-mono tabular-nums text-right">{fmtTokens(tokens()!.cacheWrite)}</span>
                  </Show>
                </Show>
                <span class="text-text-dim">Output</span>
                <span class="text-text-secondary font-mono tabular-nums text-right">{fmtTokens(tokens()!.output)}</span>
              </div>
            </div>
          </Show>
        </Popover>
      </div>
    </Show>
  )
}

/**
 * Why a task's queued prompt is waiting. It is queued while setup runs; one
 * still queued once setup is over is one the session's account stopped.
 */
function queuedNote(taskId: string): string {
  if (setupFailed(taskId)) return 'Setup failed. Prompt saved; retry setup or edit it.'
  if (isSetupRunning(taskId)) return 'Message queued - will send when setup completes'
  return 'Not sent. Prompt saved; once the account works, edit it to send.'
}

export const MessageInput: Component<Props> = (props) => {
  let fileInputRef!: HTMLInputElement
  let editorRef: ComposerEditorHandle | undefined
  let customAnswerRef!: HTMLInputElement

  const sessionAgent = () => {
    const sid = props.sessionId
    const at = sid ? sessionById(sid)?.agentType : undefined
    return at ? agents.find(a => a.id === at) : undefined
  }

  const getCursorOffset = (): number => editorRef?.getSelection().from ?? 0

  const setCursorToEnd = () => {
    if (!editorRef) return
    editorRef.setSelection(editorRef.getValue().length)
  }

  // Drafts are keyed by sessionId so each session inside a task has its own
  // composer text + attachments. Task-scoped settings (plan mode, model,
  // trust level, …) are still keyed by taskId further down.
  const [sessionMessages, setSessionMessages] = createSignal<Record<string, string>>({})
  const [sessionAttachments, setSessionAttachments] = createSignal<Record<string, AttachmentRef[]>>({})
  const [viewerAttachment, setViewerAttachment] = createSignal<AttachmentRef | null>(null)
  const [hoveredImage, setHoveredImage] = createSignal<{ att: AttachmentRef; index: number; rect: DOMRect } | null>(null)
  const message = () => sessionMessages()[props.sessionId ?? ''] ?? ''

  // Debounced localStorage persistence for drafts
  let draftSaveTimer: ReturnType<typeof setTimeout> | null = null
  let pendingDraftSid: string | null = null
  const flushPendingDraft = () => {
    if (!draftSaveTimer) return
    clearTimeout(draftSaveTimer)
    draftSaveTimer = null
    const sid = pendingDraftSid
    pendingDraftSid = null
    if (!sid) return
    const msg = sessionMessages()[sid] ?? ''
    const atts = sessionAttachments()[sid] ?? []
    saveDraftMessage(sid, msg)
    saveDraftAttachments(sid, atts)
  }
  const persistDraft = (sid: string) => {
    if (draftSaveTimer && pendingDraftSid && pendingDraftSid !== sid) {
      flushPendingDraft()
    }
    if (draftSaveTimer) clearTimeout(draftSaveTimer)
    pendingDraftSid = sid
    draftSaveTimer = setTimeout(() => {
      draftSaveTimer = null
      pendingDraftSid = null
      const msg = sessionMessages()[sid] ?? ''
      const atts = sessionAttachments()[sid] ?? []
      saveDraftMessage(sid, msg)
      saveDraftAttachments(sid, atts)
    }, 500)
  }
  const clearPersistedDraft = (sid: string) => {
    if (draftSaveTimer && pendingDraftSid === sid) {
      clearTimeout(draftSaveTimer)
      draftSaveTimer = null
      pendingDraftSid = null
    }
    clearDraft(sid)
  }
  onCleanup(flushPendingDraft)

  const setMessageRaw = (v: string) => {
    const sid = props.sessionId
    if (sid) {
      setSessionMessages(prev => ({ ...prev, [sid]: v }))
      // Clear persisted draft immediately when emptied (message sent), debounce otherwise
      if (v === '' && !sessionAttachments()[sid]?.length) clearPersistedDraft(sid)
      else persistDraft(sid)
    }
  }
  /** Set message signal + sync the CodeMirror composer */
  const setMessage = (v: string) => {
    setMessageRaw(v)
    if (!editorRef) return
    if (editorRef.getValue() !== v) {
      editorRef.setValue(v, { moveCursorToEnd: v.length > 0 })
    }
  }
  // Dictation target while a session is open and on screen (Settings, Archived,
  // and TaskBoard hide the task panel without unmounting it).
  const isComposerVisible = () => !showTaskBoard() && !showSettings() && !showArchived()
  const hasCoveringModal = () => !!document.querySelector('[role="dialog"], [data-new-task-palette], [data-new-session-palette]')
  const dictationTarget = () => !!props.sessionId && isComposerVisible() && !currentApproval() && !showPlanViewer()
  const [pendingDictationSend, setPendingDictationSend] = createSignal<string | null>(null)
  const isDictatingHere = () => dictationTarget() && voiceState() !== 'idle' && !showVoiceFloatingPill()
  const willAutoSend = () => isDictatingHere() && (pendingDictationSend() === props.sessionId || voiceAutoSend())

  createEffect(on(() => props.sessionId, () => {
    flushPendingDraft()
    setPendingDictationSend(null)
    setHoveredImage(null)
  }, { defer: true }))

  createEffect(() => {
    if (currentApproval() || showPlanViewer()) setHoveredImage(null)
  })

  // Disarm send-after-dictation if dictation finishes with no transcript (dropped/silent/cancelled/error).
  // Deferred by one microtask so a synchronous `live.insert` immediately following `release(take)` sees the armed flag first.
  createEffect(on(voiceState, (state) => {
    if (state === 'idle' && pendingDictationSend() !== null) {
      queueMicrotask(() => {
        if (voiceState() === 'idle' && pendingDictationSend() !== null) {
          setPendingDictationSend(null)
        }
      })
    }
  }))

  createEffect(() => {
    const sid = props.sessionId
    if (!sid || !dictationTarget()) return
    onCleanup(registerDictationTarget({ draftId: sid, insert: insertDictated }))
  })
  /**
   * Dictated text goes in as plain text (never a badge) and never opens or leaves
   * open the mention or command popover. Focused: at the caret, as one undoable
   * edit. Unfocused: appended at the end without stealing focus.
   */
  function insertDictated(take: string, opts?: { autoSend?: boolean }) {
    if (!editorRef) return
    const current = editorRef.getValue()
    const focused = editorRef.hasFocus()
    const sel = editorRef.getSelection()
    const range = focused ? { start: sel.from, end: sel.to } : null
    const text = dictationInsertText(current, take, range)
    if (!text) return
    const insertRange = focused
      ? { from: sel.from, to: sel.to }
      : { from: current.length, to: current.length }
    dictating = true
    try {
      editorRef.insertText(text, insertRange)
    } finally {
      dictating = false
    }
    if (focused) {
      overlaysHeldFor = { value: editorRef.getValue(), caret: editorRef.getSelection().from }
    }
    const sid = props.sessionId
    const shouldSend = Boolean(opts?.autoSend) || (!!sid && pendingDictationSend() === sid)
    if (shouldSend) {
      setPendingDictationSend(null)
      if (message().trim().length > 0 || attachments().length > 0) {
        if (editingStepId() !== null || editingMessageIdx() !== null) {
          handleSaveEdit()
        } else if (props.isRunning) {
          handleAddStep(false)
        } else {
          void handleSend()
        }
      }
    }
  }
  // A take saved to the stored draft of a session this composer holds in memory
  // (the user switched away while it was transcribing): merge it here too, or the
  // in-memory draft would win on switching back and overwrite storage.
  onCleanup(onDraftAppended((sid, take) => {
    if (sid === props.sessionId) return insertDictated(take)
    const mem = sessionMessages()[sid]
    if (mem === undefined) return
    const next = insertDictation(mem, take, null).text
    setSessionMessages(prev => ({ ...prev, [sid]: next }))
    saveDraftMessage(sid, next)
  }))
  const attachments = () => sessionAttachments()[props.sessionId ?? ''] ?? []
  const setAttachments = (v: AttachmentRef[] | ((prev: AttachmentRef[]) => AttachmentRef[])) => {
    const sid = props.sessionId
    if (!sid) return
    const resolved = typeof v === 'function' ? v(sessionAttachments()[sid] ?? []) : v
    setSessionAttachments(prev => ({ ...prev, [sid]: resolved }))
    if (resolved.length === 0 && !sessionMessages()[sid]) clearPersistedDraft(sid)
    else persistDraft(sid)
  }
  const [sending, setSending] = createSignal(false)
  const [dragOver, setDragOver] = createSignal(false)
  const [showPalette, setShowPalette] = createSignal(false)

  const skillContext = (): SkillContext | null => {
    const sid = props.sessionId
    const sess = sid ? sessionById(sid) : null
    const task = sess ? taskById(sess.taskId) : null
    const project = task ? projectById(task.projectId) : null
    if (!sess || !task || !project) return null
    return {
      agentKind: sess.agentType,
      sessionId: sess.id,
      accountId: sess.accountId ?? null,
      projectRoot: project.repoPath,
      taskId: task.id,
      worktreePath: task.worktreePath,
    }
  }

  // Prime skills when palette opens or session changes.
  createEffect(on([showPalette, () => props.sessionId], ([open]) => {
    if (!open) return
    const ctx = skillContext()
    if (ctx) primeSkills(ctx)
  }))

  const [showFileMention, setShowFileMention] = createSignal(false)
  const [fileMentionQuery, setFileMentionQuery] = createSignal('')
  const [worktreeFiles, setWorktreeFiles] = createSignal<string[]>([])
  const [filesLoaded, setFilesLoaded] = createSignal<string | null>(null)
  const [trustLevel, setTrustLevelLocal] = createSignal<TrustLevel>('normal')
  const [showTrustMenu, setShowTrustMenu] = createSignal(false)
  const trustMenu = () => trustOptions(props.sessionId ? sessionById(props.sessionId)?.agentType : undefined)

  // Edit last message state — ArrowUp loads last user/queued message, Escape restores draft
  const [editingMessageIdx, setEditingMessageIdx] = createSignal<number | null>(null)
  const [editingStepId, setEditingStepId] = createSignal<string | null>(null)
  const [savedDraft, setSavedDraft] = createSignal<string>('')
  const [savedDraftAttachments, setSavedDraftAttachments] = createSignal<AttachmentRef[]>([])

  // Per-session edit state so switching tasks preserves in-progress edits
  type SessionEditState = { messageIdx: number | null; stepId: string | null; draft: string; draftAttachments: AttachmentRef[] }
  const sessionEditStates = new Map<string, SessionEditState>()

  // React to prefill requests from the editor, diff review, or terminal error banner
  createEffect(on(chatPrefillRequest, (req) => {
    if (!req) return
    setChatPrefillRequest(null) // consume
    const existing = message()
    const nextText = req.mode === 'append' && existing.trim().length > 0
      ? `${existing.trimEnd()}\n\n${req.text}`
      : req.text
    setMessage(nextText)
    requestAnimationFrame(() => {
      if (editorRef) {
        editorRef.setValue(nextText, { moveCursorToEnd: true })
        editorRef.focus()
      }
    })
  }))

  // Load trust level when task changes + reset file cache
  createEffect(on(selectedTaskId, async (taskId) => {
    setFilesLoaded(null)
    setWorktreeFiles([])
    if (taskId) {
      try {
        const level = await ipc.getTrustLevel(taskId) as TrustLevel
        setTrustLevelLocal(level)
      } catch { /* default to normal */ }
    }
  }))

  // Restore persisted draft when the visible session changes
  let prevSessionId: string | undefined
  createEffect(on(() => props.sessionId, (sid) => {
    if (!sid) return
    // Save edit state for the session we're leaving
    if (prevSessionId && (editingStepId() !== null || editingMessageIdx() !== null)) {
      sessionEditStates.set(prevSessionId, {
        messageIdx: editingMessageIdx(),
        stepId: editingStepId(),
        draft: savedDraft(),
        draftAttachments: savedDraftAttachments(),
      })
    }
    // Restore edit state for the session we're entering, or clear
    const saved = sessionEditStates.get(sid)
    if (saved) {
      sessionEditStates.delete(sid)
      setEditingMessageIdx(saved.messageIdx)
      setEditingStepId(saved.stepId)
      setSavedDraft(saved.draft)
      setSavedDraftAttachments(saved.draftAttachments)
    } else {
      setEditingMessageIdx(null)
      setEditingStepId(null)
      setSavedDraft('')
      setSavedDraftAttachments([])
    }
    prevSessionId = sid
    if (!sessionMessages()[sid]) {
      const savedMsg = loadDraftMessage(sid)
      if (savedMsg) setSessionMessages(prev => ({ ...prev, [sid]: savedMsg }))
    }
    if (!sessionAttachments()[sid]?.length) {
      const savedAtt = loadDraftAttachments(sid)
      if (savedAtt.length > 0) setSessionAttachments(prev => ({ ...prev, [sid]: savedAtt }))
    }
    // Restore per-session editor state (including undo/redo history, cursor, scroll)
    if (editorRef) {
      const msg = sessionMessages()[sid] ?? ''
      editorRef.switchSession(sid, msg)
    }
  }))

  const handleTrustChange = async (level: TrustLevel) => {
    const taskId = selectedTaskId()
    if (!taskId) return
    await ipc.setTrustLevel(taskId, level)
    setTrustLevelLocal(level)
    setShowTrustMenu(false)
  }

  // Plan mode
  const [planFeedback, setPlanFeedback] = createSignal('')

  const planMode = () => {
    const sid = props.sessionId
    return sid ? planModeForSession(sid) : false
  }

  const setPlanMode = (on: boolean) => {
    const sid = props.sessionId
    if (!sid) return
    setPlanModeForSession(sid, on)
  }

  const thinkingMode = () => {
    const sid = props.sessionId
    return sid ? thinkingModeForSession(sid) : true
  }

  const setThinking = (on: boolean) => {
    const sid = props.sessionId
    if (!sid) return
    setThinkingModeForSession(sid, on)
  }

  const fastMode = () => {
    const sid = props.sessionId
    return sid ? fastModeForSession(sid) : false
  }

  const setFast = (on: boolean) => {
    const sid = props.sessionId
    if (!sid) return
    setFastModeForSession(sid, on)
  }

  const showPlanResponse = () => {
    const sid = props.sessionId
    if (!sid || props.isRunning) return false
    if (showPlanViewer() && planContent()) return false
    if (currentApproval()) return false
    return !!planFilePathForSession(sid)
  }

  const [planActionPending, setPlanActionPending] = createSignal(false)

  const handleApprovePlan = async () => {
    if (planActionPending()) return
    const sid = props.sessionId
    if (!sid) return
    setPlanActionPending(true)
    const planPath = planFilePathForSession(sid)
    const wasPlanMode = planMode()
    setPlanFilePathForSession(sid, null)
    setPlanMode(false)
    try {
      const sent = await sendMessage(sid, 'The plan is approved. Please implement it now.', undefined, currentModel(), false)
      // false: the session's account stopped the send and sendMessage said why.
      // The plan is still waiting to be approved.
      if (!sent) {
        setPlanFilePathForSession(sid, planPath)
        setPlanModeForSession(sid, wasPlanMode)
        setPlanActionPending(false)
      }
    } catch (error) {
      setPlanActionPending(false)
      throw error
    }
  }

  // Handles both live ExitPlanMode approval and persisted plan viewer
  const handlePlanViewerAction = async (feedback: string) => {
    const action = decidePlanAction({
      sessionId: props.sessionId,
      feedback,
      approval: currentApproval(),
      pending: planActionPending(),
    })
    if (action.kind === 'noop') return
    setPlanActionPending(true)
    try {
      switch (action.kind) {
        case 'deny':
          setPlanChanges('')
          setPlanFilePathForSession(action.sessionId, null)
          // Forward the feedback as the tool-deny message so Claude sees it as
          // the reason and continues the same turn. No separate sendMessage.
          await denyToolUse(action.requestId, action.sessionId, action.message)
          break
        case 'sendFeedback': {
          const planPath = planFilePathForSession(action.sessionId)
          setPlanChanges('')
          setPlanFilePathForSession(action.sessionId, null)
          // false: the session's account stopped the send and sendMessage said
          // why. The plan and the changes asked for stay as they were.
          if (!await sendMessage(action.sessionId, action.message, undefined, currentModel(), true)) {
            setPlanFilePathForSession(action.sessionId, planPath)
            setPlanChanges(action.message)
            setPlanActionPending(false)
          }
          break
        }
        case 'approve':
          setPlanMode(false)
          setPlanFilePathForSession(action.sessionId, null)
          await approveToolUse(action.requestId, action.sessionId)
          break
        case 'sendImplementation': {
          const planPath = planFilePathForSession(action.sessionId)
          const wasPlanMode = planMode()
          setPlanMode(false)
          setPlanFilePathForSession(action.sessionId, null)
          if (!await sendMessage(action.sessionId, 'The plan is approved. Please implement it now.', undefined, currentModel(), false)) {
            setPlanFilePathForSession(action.sessionId, planPath)
            setPlanModeForSession(action.sessionId, wasPlanMode)
            setPlanActionPending(false)
          }
          break
        }
      }
    } catch (error) {
      setPlanActionPending(false)
      throw error
    }
  }

  const handlePlanFeedback = async () => {
    const text = planFeedback().trim()
    if (!text) return
    const sid = props.sessionId
    if (!sid) return
    setPlanFeedback('')
    // false: the session's account stopped the send and sendMessage said why.
    // The words come back, ahead of anything typed since.
    if (!await sendMessage(sid, text, undefined, currentModel(), true)) {
      setPlanFeedback([text, planFeedback()].filter(Boolean).join(' '))
    }
  }

  const currentModel = (): string | undefined => {
    const sid = props.sessionId
    const session = sid ? sessionById(sid) : undefined
    return session?.model ?? undefined
  }

  const cycleModel = (direction: 1 | -1) => {
    const sid = props.sessionId
    const agent = sessionAgent()
    if (!sid || !agent || props.isRunning || !agent.supportsModelSelection) return false

    const models = agent.models
    if (models.length < 2) return false

    const current = currentModel()
    const currentIdx = models.findIndex(model => model.id === current)
    const startIdx = currentIdx >= 0 ? currentIdx : 0
    const nextIdx = (startIdx + direction + models.length) % models.length
    const nextModel = models[nextIdx]
    if (!nextModel || nextModel.id === current) return false

    updateSessionModel(sid, nextModel.id)
    return true
  }

  const currentApproval = () => {
    const sid = props.sessionId
    if (!sid) return null
    const list = pendingApprovals[sid]
    return list && list.length > 0 ? list[0] : null
  }

  const isExitPlanMode = () => currentApproval()?.toolName === 'ExitPlanMode'
  const isElicitation = () => currentApproval()?.toolName === ELICITATION_TOOL_NAME
  const [planFileContent, setPlanFileContent] = createSignal<string | null>(null)
  const [planFilePathSignal, setPlanFilePathSignal] = createSignal<string | null>(null)

  const codexLivePlanText = () => {
    const sid = props.sessionId
    if (!sid) return null
    const live = codexLivePlanForSession(sid)
    return live && live.text ? live.text : null
  }

  // Whether to show the full plan viewer (live approval, streaming Codex plan, or persisted plan file)
  const showPlanViewer = () => {
    if (planActionPending()) return false
    if (isExitPlanMode()) return true
    // Streaming Codex plan — show viewer even while the session is running
    if (codexLivePlanText()) return true
    // Never show while session is running (implementing)
    if (props.isRunning) return false
    // No live approval — show viewer when plan file is pending and content is loaded
    const sid = props.sessionId
    if (sid && planFilePathForSession(sid) && planFileContent()) return true
    return false
  }

  // Load plan file content — from live approval or persisted path
  createEffect(on(
    () => {
      const sid = props.sessionId
      return [isExitPlanMode(), sid, sid ? planFilePathForSession(sid) : null] as const
    },
    async ([isExit, sid]) => {
      // From live ExitPlanMode approval
      if (isExit) {
        const approval = currentApproval()
        if (!approval) return
        const inlinePlan = approval.toolInput.plan as string | undefined
        const filePath = approval.toolInput.planFilePath as string | undefined
        if (filePath && !planActionPending()) setPlanFilePathForSession(approval.sessionId, filePath)
        setPlanFilePathSignal(filePath || null)
        if (inlinePlan) {
          setPlanFileContent(inlinePlan)
        } else if (filePath) {
          try {
            const content = await invoke<string>('read_text_file', { path: filePath })
            setPlanFileContent(content)
          } catch {
            setPlanFileContent('*Could not read plan file.*')
          }
        }
        return
      }
      // From persisted plan file path
      if (sid) {
        const filePath = planFilePathForSession(sid)
        if (filePath) {
          setPlanFilePathSignal(filePath)
          try {
            const content = await invoke<string>('read_text_file', { path: filePath })
            setPlanFileContent(content)
          } catch {
            setPlanFileContent(`*Plan file not found:* \`${filePath}\``)
          }
          return
        }
      }
      setPlanFileContent(null)
      setPlanFilePathSignal(null)
    }
  ))

  const planContent = () => {
    const live = codexLivePlanText()
    if (live) return { plan: live, filePath: null as string | null, streaming: true }
    const content = planFileContent()
    if (!content) return null
    return { plan: content, filePath: planFilePathSignal(), streaming: false }
  }
  const [planChanges, setPlanChanges] = createSignal('')

  createEffect(on(() => currentApproval()?.requestId, (requestId) => {
    if (requestId) setPlanActionPending(false)
  }))

  createEffect(on(() => props.isRunning, (isRunning) => {
    if (!isRunning) setPlanActionPending(false)
  }))

  const pendingCount = () => {
    const sid = props.sessionId
    if (!sid) return 0
    return pendingApprovals[sid]?.length ?? 0
  }

  // AskUserQuestion state
  const isQuestion = () => currentApproval()?.toolName === 'AskUserQuestion'
  const questions = () => {
    const approval = currentApproval()
    if (!approval || !isQuestion()) return []
    const qs = approval.toolInput.questions
    return Array.isArray(qs) ? qs as Array<{ question: string; header?: string; options?: Array<{ label: string; description?: string }>; multiSelect?: boolean }> : []
  }
  const [questionIndex, setQuestionIndex] = createSignal(0)
  const [questionAnswers, setQuestionAnswers] = createSignal<Record<string, string>>({})
  const [customAnswers, setCustomAnswers] = createSignal<Record<string, string>>({})
  const [isCustomSelected, setIsCustomSelected] = createSignal<Record<string, boolean>>({})
  const currentQuestion = () => questions()[questionIndex()]
  const customAnswer = () => customAnswers()[currentQuestion()?.question ?? ''] ?? ''
  const setCustomAnswer = (val: string) => {
    const q = currentQuestion()
    if (q) setCustomAnswers(prev => ({ ...prev, [q.question]: val }))
  }

  // Reset question state when approval changes
  createEffect(on(() => currentApproval()?.requestId, () => {
    setQuestionIndex(0)
    setQuestionAnswers({})
    setCustomAnswers({})
    setIsCustomSelected({})
  }))

  // Focus composer when task changes
  createEffect(on(selectedTaskId, () => {
    setPlanFeedback('')
    if (editorRef && props.sessionId) {
      requestAnimationFrame(() => { editorRef?.focus(); setCursorToEnd() })
    }
  }))

  // Auto-focus input when user starts typing anywhere
  onMount(() => {
    requestAnimationFrame(() => {
      if (editorRef && props.sessionId) editorRef.focus()
    })

    const handler = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return
      if (!isComposerVisible() || hasCoveringModal()) return
      if (currentApproval() || showPlanViewer()) return
      const active = document.activeElement
      if (active && (active.tagName === 'INPUT' || active.tagName === 'TEXTAREA' || active.tagName === 'SELECT')) return
      if (active && ((active as HTMLElement).isContentEditable || active.closest('.cm-editor'))) return
      if (e.metaKey || e.ctrlKey || e.altKey) return
      if (e.key.length !== 1) return // non-printable
      if (!editorRef || !props.sessionId) return

      editorRef.focus()
    }
    window.addEventListener('keydown', handler)
    onCleanup(() => window.removeEventListener('keydown', handler))
  })

  // Refocus input when the window regains focus, but only if nothing else
  // (e.g. an xterm instance) is already holding focus — otherwise we steal it.
  onMount(() => {
    const handler = () => {
      if (!editorRef || !props.sessionId) return
      const active = document.activeElement
      const editorDom = editorRef.dom()
      if (active && active !== document.body && active !== editorDom && !active.closest('.cm-editor')) return
      requestAnimationFrame(() => editorRef?.focus())
    }
    window.addEventListener('focus', handler)
    onCleanup(() => window.removeEventListener('focus', handler))
  })

  const imageAttachments = () => attachments().filter(a => a.mimeType.startsWith('image/'))

  const appendImagesWithInlineRefs = (valid: AttachmentRef[]) => {
    if (valid.length === 0) return
    const existingImages = valid.filter(a => a.mimeType.startsWith('image/'))
    const startIdx = imageAttachments().length + 1
    setAttachments(prev => [...prev, ...valid])
    if (existingImages.length === 0 || !editorRef) return

    const cur = editorRef.getValue()
    const focused = editorRef.hasFocus()
    const range = focused
      ? editorRef.getSelection()
      : { from: cur.length, to: cur.length }
    const needsLeadSpace = range.from > 0 && !/\s$/.test(cur.slice(0, range.from))
    const tokens = existingImages.map((_, i) => formatImageRef(startIdx + i)).join(' ')
    const insert = `${needsLeadSpace ? ' ' : ''}${tokens} `
    editorRef.replaceRange(range.from, range.to, insert)
    editorRef.focus()
  }

  const insertDroppedText = (raw: string) => {
    if (!editorRef || !props.sessionId || !raw) return
    const focused = editorRef.hasFocus()
    const range = focused
      ? editorRef.getSelection()
      : { from: editorRef.getValue().length, to: editorRef.getValue().length }
    editorRef.insertText(raw, range)
    editorRef.focus()
  }

  const addFiles = async (files: FileList | File[]) => {
    const list = Array.from(files)
    const imageFiles = list.filter(f => SUPPORTED_IMAGE_TYPES.has(f.type))
    const otherFiles = list.filter(f => !SUPPORTED_IMAGE_TYPES.has(f.type))
    const [results, droppedText] = await Promise.all([
      Promise.all(imageFiles.map(fileToAttachmentRef)),
      readDroppedTextFiles(otherFiles),
    ])
    const valid = results.filter((a): a is AttachmentRef => a !== null)
    appendImagesWithInlineRefs(valid)
    if (droppedText) insertDroppedText(droppedText)
  }

  /** Insert @-mention tokens at the caret (or at the end if the input isn't focused). */
  const insertMentions = (filePaths: string[]) => {
    if (!editorRef || filePaths.length === 0) return
    const cur = editorRef.getValue()
    const tokens = filePaths.map(p => `${formatMention(p)} `).join('')
    const focused = editorRef.hasFocus()
    const range = focused
      ? editorRef.getSelection()
      : { from: cur.length, to: cur.length }
    const needsLeadSpace = range.from > 0 && !/\s$/.test(cur.slice(0, range.from))
    editorRef.replaceRange(range.from, range.to, `${needsLeadSpace ? ' ' : ''}${tokens}`)
    editorRef.focus()
  }

  /** Native file paths (drop / Finder paste): images attach, everything else becomes an @-mention. */
  const addFilePaths = async (paths: string[]) => {
    const images = paths.filter(isImagePath)
    const others = paths.filter(p => !isImagePath(p))
    const worktree = taskById(selectedTaskId() ?? '')?.worktreePath
    insertMentions(others.map(p => mentionPathForFile(p, worktree)))
    const refs = await Promise.all(images.map(async (p): Promise<AttachmentRef | null> => {
      try {
        const ref = await ipc.uploadAttachmentFromPath(p)
        return { hash: ref.hash, mimeType: ref.mime, name: p.split('/').pop() ?? p, size: ref.size }
      } catch {
        return null
      }
    }))
    const valid = refs.filter((a): a is AttachmentRef => a !== null)
    appendImagesWithInlineRefs(valid)
  }

  const removeAttachment = (index: number) => {
    const list = attachments()
    const target = list[index]
    if (target?.mimeType.startsWith('image/')) {
      let imgNum = 0
      for (let i = 0; i <= index; i++) {
        if (list[i].mimeType.startsWith('image/')) imgNum++
      }
      removeImageByNumber(imgNum)
      return
    }
    setAttachments(prev => prev.filter((_, i) => i !== index))
  }

  const removeImageByNumber = (imageNum: number) => {
    setHoveredImage(null)
    const list = attachments()
    let seen = 0
    let removeAt = -1
    for (let i = 0; i < list.length; i++) {
      if (list[i].mimeType.startsWith('image/')) {
        seen++
        if (seen === imageNum) {
          removeAt = i
          break
        }
      }
    }
    if (removeAt >= 0) {
      setAttachments(prev => prev.filter((_, i) => i !== removeAt))
    }
    const nextText = removeImageRefAndRenumber(message(), imageNum)
    if (nextText !== message()) {
      setMessage(nextText)
    }
  }

  /**
   * Puts back what a send cleared from the composer of session `sid`, ahead of
   * anything typed since. The user may have gone to another session while the
   * send was out: its text goes back to the composer it came from, which shows
   * it when that session is shown again.
   */
  const restoreComposer = (sid: string, text: string, atts: AttachmentRef[]) => {
    const restored = [text, sessionMessages()[sid]].filter(Boolean).join('\n')
    if (sid === props.sessionId) {
      setMessage(restored)
    } else {
      setSessionMessages(prev => ({ ...prev, [sid]: restored }))
    }
    if (atts.length > 0) setSessionAttachments(prev => ({ ...prev, [sid]: [...atts, ...(prev[sid] ?? [])] }))
    persistDraft(sid)
  }

  const handleSend = async () => {
    const sid = props.sessionId
    const msg = message().trim()
    const atts = attachments()
    if (!sid || (!msg && atts.length === 0) || sending()) return

    if (atts.length === 0 && msg.startsWith('/')) {
      const cmdName = msg.slice(1).split(/\s+/)[0]
      if (isAppSlashCommand(cmdName)) {
        await handleAppCommand({ name: cmdName, description: '', category: 'app' }, msg)
        return
      }
    }

    const tid = selectedTaskId()

    // If setup hook is still running, queue the message for auto-send on completion
    if (tid && isSetupRunning(tid)) {
      queueMessage(tid, {
        sessionId: sid,
        message: msg,
        attachments: atts.length > 0 ? atts : undefined,
        model: currentModel(),
        planMode: planMode(),
        thinkingMode: thinkingMode(),
        fastMode: fastMode(),
      })
      setMessage('')
      setAttachments([])
      setShowPalette(false)
      return
    }

    setSending(true)
    setHoveredImage(null)
    setEditingMessageIdx(null)
    setEditingStepId(null)
    setSavedDraft('')
    setMessage('')
    setAttachments([])
    setShowPalette(false)
    // Dismiss any persisted plan panel — the user has moved on from that plan.
    const planPath = planFilePathForSession(sid)
    if (planPath) setPlanFilePathForSession(sid, null)
    try {
      const sent = await sendMessage(sid, msg, atts.length > 0 ? atts : undefined, currentModel(), planMode(), thinkingMode(), fastMode())
      // false: the session's account stopped the send, and sendMessage said why
      // and took the message back out of the chat. Give back what was cleared
      // above, so the only copy of what the user wrote is not gone.
      if (!sent) {
        restoreComposer(sid, msg, atts)
        if (planPath) setPlanFilePathForSession(sid, planPath)
      }
    } catch (e) {
      console.error('Failed to send message:', e)
    } finally {
      setSending(false)
    }
  }

  const handleSendOrDictationSend = () => {
    if (isDictatingHere()) {
      const sid = props.sessionId
      if (!sid || sending()) return
      setPendingDictationSend(sid)
      stopDictation()
      return
    }
    void handleSend()
  }

  const handleAddStepOrDictationSend = () => {
    if (isDictatingHere()) {
      const sid = props.sessionId
      if (!sid || sending()) return
      setPendingDictationSend(sid)
      stopDictation()
      return
    }
    handleAddStep(false)
  }

  const handleAbort = async () => {
    const sid = props.sessionId
    if (sid) await abortMessage(sid)
  }

  const handleAddStep = (armed: boolean) => {
    const sid = props.sessionId
    const msg = message().trim()
    const atts = attachments()
    if (!sid || (!msg && atts.length === 0)) return

    addStep({
      sessionId: sid,
      message: msg,
      attachments: atts.length > 0 ? atts : undefined,
      armed,
      model: currentModel(),
      planMode: planMode(),
      thinkingMode: thinkingMode(),
      fastMode: fastMode(),
    })
    setMessage('')
    setAttachments([])
    setShowPalette(false)
  }

  const handleSteer = async () => {
    const sid = props.sessionId
    const msg = message().trim()
    const atts = attachments()
    if (!sid || (!msg && atts.length === 0)) return

    setMessage('')
    setAttachments([])
    setShowPalette(false)
    setSending(true)
    try {
      await steerSession(sid, msg, atts.length > 0 ? atts : undefined, currentModel(), planMode(), thinkingMode(), fastMode())
    } catch (e) {
      console.error('Failed to steer:', e)
    } finally {
      setSending(false)
    }
  }

  const handleFireNextStep = async () => {
    const sid = props.sessionId
    if (!sid) return
    const steps = getSteps(sid)
    if (steps.length === 0) return
    const step = extractStep(sid, steps[0].id)
    if (!step) return
    await sendStep(step)
  }

  const handleAppCommand = async (cmd: Command, rawInput?: string) => {
    const sid = props.sessionId
    const inputText = (rawInput ?? message()).trim()
    const args = inputText.replace(new RegExp(`^/${cmd.name}\\b\\s*`, 'i'), '').trim()

    setMessage('')
    setShowPalette(false)

    switch (cmd.name.toLowerCase()) {
      case 'new-session': {
        const tid = selectedTaskId()
        if (tid) {
          // The new session runs where this one does: the same harness, and the
          // same account, whatever the project uses by now.
          const current = sessionById(sid ?? '')
          await openNewSession(tid, current?.agentType ?? 'claude', undefined, current ? inheritedSelection(current.accountId) : undefined)
        }
        break
      }
      case 'clear': {
        if (sid) clearOutputItems(sid)
        break
      }
      case 'plan': {
        setPlanMode(!planMode())
        break
      }
      case 'think': {
        const next = !thinkingMode()
        setThinking(next)
        addToast(next ? 'Thinking mode enabled' : 'Thinking mode disabled', 'info')
        break
      }
      case 'fast': {
        const next = !fastMode()
        setFast(next)
        addToast(next ? 'Fast mode enabled' : 'Fast mode disabled', 'info')
        break
      }
      case 'fork': {
        if (!sid) break
        try {
          await forkInTask(sid, null)
          addToast('Forked in this task', 'success')
        } catch (e) {
          addToast(e instanceof Error ? e.message : String(e), 'error')
        }
        break
      }
      case 'cost': {
        if (!sid) break
        appendLocalSystemMessage(sid, formatCostSummary(sessionCosts[sid] || 0, sessionTokens[sid]))
        break
      }
      case 'context': {
        if (!sid) break
        try {
          const usage = await ipc.getSessionContextUsage(sid)
          appendLocalSystemMessage(sid, formatContextUsageSummary(usage))
        } catch (e) {
          const msg = e instanceof Error ? e.message : String(e)
          appendLocalSystemMessage(sid, `Context usage\nUnavailable: ${msg}`)
        }
        break
      }
      case 'mcp': {
        if (!sid) break
        try {
          const servers = await ipc.getMcpStatus(sid)
          appendLocalSystemMessage(sid, formatMcpSummary(servers))
        } catch {
          appendLocalSystemMessage(sid, formatMcpSummary(mcpServers[sid] ?? []))
        }
        break
      }
      case 'model': {
        if (!sid) break
        const models = sessionAgent()?.models ?? []
        if (!args) {
          const cur = currentModel()
          const curLabel = models.find(m => m.id === cur)?.label ?? cur ?? 'default'
          const list = models.map(m => `  ${m.id} (${m.label})`).join('\n')
          appendLocalSystemMessage(
            sid,
            `Current model: ${curLabel}${list ? `\nAvailable models:\n${list}\nUse /model <name> to switch.` : ''}`,
          )
          break
        }
        const matched = findMatchingModel(models, args)
        if (!matched) {
          addToast(`No model matching "${args}"`, 'error')
          break
        }
        updateSessionModel(sid, matched.id)
        addToast(`Model switched to ${matched.label}`, 'success')
        break
      }
      case 'rename': {
        if (!sid) break
        if (!args) {
          addToast('Usage: /rename <new title>', 'info')
          break
        }
        try {
          await renameSessionTitle(sid, args)
          addToast(`Renamed session to "${args}"`, 'success')
        } catch (e) {
          addToast(e instanceof Error ? e.message : String(e), 'error')
        }
        break
      }
      case 'copy': {
        if (!sid) break
        const lastReply = extractLastAssistantReply(outputItems[sid] ?? [])
        if (!lastReply) {
          addToast('No assistant reply to copy yet', 'info')
          break
        }
        try {
          await copyToClipboard(lastReply)
          addToast('Copied last reply to clipboard', 'success')
        } catch (e) {
          addToast(e instanceof Error ? e.message : 'Failed to copy to clipboard', 'error')
        }
        break
      }
      case 'btw': {
        if (!sid) break
        // Strip the `/btw ` prefix; whatever's left becomes the side question.
        // Empty rest means "open the panel" - pass undefined so the panel
        // restores the remembered Q/A instead of blanking it.
        openSideQuestion(sid, args.length > 0 ? args : undefined, args.length > 0)
        break
      }
    }
  }

  const handleCommandSelect = (cmd: Command) => {
    // Commands that require arguments (/btw, /rename) insert `/name ` so the
    // user can type the argument before executing.
    if (cmd.category === 'app' && !cmd.takesArgs) {
      void handleAppCommand(cmd)
    } else if (cmd.category === 'cli' && !cmd.takesArgs && !props.isRunning) {
      // CLI-native commands like /compact run right away on Enter/click;
      // pressing Tab inserts `/compact ` for optional focus instructions.
      setMessage(`/${cmd.name}`)
      setShowPalette(false)
      void handleSend()
    } else {
      setMessage(`/${cmd.name} `)
      setShowPalette(false)
      editorRef?.focus()
      setCursorToEnd()
    }
  }

  const handleFileMentionSelect = (filePath: string) => {
    if (!editorRef) return
    setShowFileMention(false)
    const val = editorRef.getValue()
    const cursorPos = editorRef.getSelection().from
    const before = val.slice(0, cursorPos)
    const atMatch = before.match(/(?:^|[\s])(@[^\s]*)$/)
    if (!atMatch) return
    const atStart = cursorPos - atMatch[1].length
    editorRef.replaceRange(atStart, cursorPos, `${formatMention(filePath)} `)
    editorRef.focus()
  }

  const handleCancelEdit = () => {
    const draft = savedDraft()
    const draftAtts = savedDraftAttachments()
    setEditingMessageIdx(null)
    setEditingStepId(null)
    setSavedDraft('')
    setSavedDraftAttachments([])
    setMessage(draft)
    setAttachments(draftAtts)
  }

  const handleSaveEdit = () => {
    const esId = editingStepId()
    if (esId && props.sessionId) {
      const editedMsg = message().trim()
      const atts = attachments()
      if (editedMsg) {
        updateStep(props.sessionId, esId, {
          message: editedMsg,
          model: currentModel(),
          planMode: planMode(),
          thinkingMode: thinkingMode(),
          fastMode: fastMode(),
          attachmentsJson: atts.length > 0 ? serializeAttachments(atts) : null,
        })
      }
      setEditingStepId(null)
      setSavedDraft('')
      setSavedDraftAttachments([])
      setMessage('')
      setAttachments([])
      setShowPalette(false)
      if (!props.isRunning) {
        tryDrainSteps(props.sessionId)
      }
      return true
    }
    return false
  }

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || e.keyCode === 229) return

    // Forward to file mention if open (only unmodified navigation/selection keys)
    if (showFileMention() && !e.metaKey && !e.ctrlKey && !e.altKey) {
      const handler = (window as any).__fileMentionKeyDown as ((ev: KeyboardEvent) => boolean | void) | undefined
      if (handler && ['ArrowDown', 'ArrowUp', 'Tab', 'Escape'].includes(e.key)) {
        if (handler(e) !== false) return
      }
      if (handler && e.key === 'Enter' && !e.shiftKey) {
        if (handler(e) !== false) return
      }
    }

    // Forward to command palette if open and actively mounted with items
    if (showPalette() && skillContext() && !e.metaKey && !e.ctrlKey && !e.altKey) {
      const handler = (window as any).__commandPaletteKeyDown as ((ev: KeyboardEvent) => boolean | void) | undefined
      if (handler && ['ArrowDown', 'ArrowUp', 'Tab', 'Escape'].includes(e.key)) {
        if (handler(e) !== false) return
      }
      if (handler && e.key === 'Enter' && !e.shiftKey) {
        if (handler(e) !== false) return
      }
    }

    if (e.key === 'Tab' && e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey) {
      if (cycleModel(-1)) e.preventDefault()
      return
    }

    // Cmd+Enter (without Shift)
    if (e.key === 'Enter' && e.metaKey && !e.shiftKey) {
      e.preventDefault()
      if (props.isRunning) {
        handleSteer() // abort + send immediately
      } else {
        handleFireNextStep() // fire next step from list
      }
      return
    }

    // Cmd+Shift+Enter while running = add armed step
    if (e.key === 'Enter' && e.shiftKey && e.metaKey && props.isRunning) {
      e.preventDefault()
      handleAddStep(true)
      return
    }

    if (e.key === 'Enter' && !e.shiftKey && !e.metaKey && !e.altKey && !e.ctrlKey) {
      e.preventDefault()
      // Check if it's an app-handled slash command (CLI commands like /compact pass through to handleSend)
      const msg = message().trim()
      if (msg.startsWith('/')) {
        const cmdName = msg.slice(1).split(/\s+/)[0]
        if (isAppSlashCommand(cmdName)) {
          void handleAppCommand({ name: cmdName, description: '', category: 'app' }, msg)
          return
        }
      }
      // If dictating, finish dictation and send/add-step once transcription lands
      if (isDictatingHere()) {
        if (props.isRunning && editingStepId() === null && editingMessageIdx() === null) {
          handleAddStepOrDictationSend()
        } else {
          handleSendOrDictationSend()
        }
        return
      }
      // If editing a step, save the edit back
      if (handleSaveEdit()) return
      if (props.isRunning) {
        handleAddStep(false) // add paused step
      } else {
        handleSend()
      }
    }

    // ArrowUp with empty input — edit last step or last unsent user message
    if (e.key === 'ArrowUp' && editingMessageIdx() === null && editingStepId() === null) {
      if (!message().trim() && editorRef && editorRef.isAtStart()) {
        const sid = props.sessionId
        if (!sid) return

        // Check steps first — edit the last step
        const steps = getSteps(sid)
        if (steps.length > 0) {
          const last = steps[steps.length - 1]
          e.preventDefault()
          setSavedDraft(message())
          setSavedDraftAttachments(attachments())
          setEditingStepId(last.id)
          setMessage(last.message)
          const stepAtts: AttachmentRef[] = last.attachmentsJson ? deserializeAttachments(last.attachmentsJson) : []
          setAttachments(stepAtts)
          return
        }

        // No steps — check if last output item is an unsent user message
        if (!props.isRunning) {
          const items = outputItems[sid]
          if (!items) return
          const lastItem = items[items.length - 1]
          if (lastItem?.kind === 'userMessage') {
            e.preventDefault()
            setSavedDraft(message())
            setEditingMessageIdx(items.length - 1)
            const text = (lastItem as { text: string }).text
            setMessage(text)
          }
        }
      }
    }

    // Escape while editing — restore saved draft
    if (e.key === 'Escape' && (editingMessageIdx() !== null || editingStepId() !== null)) {
      e.preventDefault()
      handleCancelEdit()
    }
  }

  /** Set while a dictated take is typed in: its input is text, not a shortcut or a popover trigger. */
  let dictating = false
  /**
   * The text and caret a focused take left. The popovers stay closed while both
   * are unchanged, and follow the caret again once the user types or moves it.
   */
  let overlaysHeldFor: { value: string; caret: number } | null = null

  const handleEditorChange = (val: string) => {
    const prevVal = message()
    let nextVal = val
    if (attachments().length > 0) {
      const synced = syncRemovedImageRefs(prevVal, val, attachments())
      if (synced.changed) {
        setHoveredImage(null)
        setAttachments(synced.attachments)
        if (synced.text !== val) {
          const cursor = editorRef?.getSelection().from ?? 0
          nextVal = synced.text
          setMessageRaw(nextVal)
          if (editorRef) {
            editorRef.setValue(nextVal)
            editorRef.setSelection(Math.min(cursor, nextVal.length))
          }
        } else {
          setMessageRaw(nextVal)
        }
      } else {
        setMessageRaw(nextVal)
      }
    } else {
      setMessageRaw(nextVal)
    }

    if (dictating) {
      setShowPalette(false)
      setShowFileMention(false)
      return
    }

    // /plan + space → toggle plan mode and clear
    if (nextVal === '/plan ') {
      setPlanMode(!planMode())
      setMessage('')
      setShowPalette(false)
      return
    }

    updateOverlays(nextVal)
  }

  /** Check cursor position and show/hide command palette + file mention overlay */
  const updateOverlays = (val?: string, explicitCursor?: number) => {
    if (val === undefined) val = message()
    const cursorPos = explicitCursor ?? getCursorOffset()

    if (overlaysHeldFor) {
      if (overlaysHeldFor.value === val && overlaysHeldFor.caret === cursorPos) {
        setShowPalette(false)
        setShowFileMention(false)
        return
      }
      overlaysHeldFor = null
    }

    // Show/hide command palette
    if (val.startsWith('/') && val.indexOf(' ') === -1) {
      setShowPalette(true)
    } else {
      setShowPalette(false)
    }

    // Detect @ file mentions
    const textBeforeCursor = val.slice(0, cursorPos)
    // Find the last @ that's either at start or after a space
    const atMatch = textBeforeCursor.match(/(?:^|[\s])@([^\s]*)$/)
    if (atMatch) {
      const query = atMatch[1]
      setFileMentionQuery(query)
      setShowFileMention(true)

      // Load files lazily on first @
      const tid = selectedTaskId()
      if (tid && filesLoaded() !== tid) {
        setFilesLoaded(tid)
        ipc.listWorktreeFiles(tid).then(setWorktreeFiles).catch(() => {})
      }
    } else {
      setShowFileMention(false)
    }
  }

  const handlePaste = async (e: ClipboardEvent) => {
    const items = e.clipboardData?.items
    if (!items) return
    const files: File[] = []
    let hasOtherFile = false
    for (const item of Array.from(items)) {
      if (item.kind !== 'file') continue
      if (SUPPORTED_IMAGE_TYPES.has(item.type)) {
        const file = item.getAsFile()
        if (file) files.push(file)
      } else {
        hasOtherFile = true
      }
    }
    // Documents copied in Finder: the webview only exposes their bytes, so
    // ask Rust for the real paths and mention them.
    if (hasOtherFile) {
      e.preventDefault()
      const clip = await ipc.readClipboardPaste().catch(() => null)
      if (clip?.kind === 'files') {
        await addFilePaths(clip.paths)
        return
      }
      if (files.length > 0) await addFiles(files)
      return
    }
    if (files.length > 0) {
      e.preventDefault()
      await addFiles(files)
      return
    }
    // Plain-text paste is handled natively by ComposerEditor (preserves scroll,
    // cursor position, exact whitespace/newlines, and full Cmd+Z undo history).
  }

  // Files dropped anywhere on the chat land here: from Finder as native Tauri
  // events (with paths; the webview never sees them as DOM drops), and from
  // Verun's file tree as a pointer drag (store/fileDrag). Only the visible
  // composer whose chat is under the pointer reacts.
  let composerRoot: HTMLDivElement | undefined
  /** The chat view around this composer, or the composer alone outside one. */
  const dropZone = () => composerRoot?.closest<HTMLElement>('[data-chat-drop-zone]') ?? composerRoot
  /** Whether client point (x, y) is over the visible drop zone; no point means anywhere. */
  const isOverDropZone = (x?: number, y?: number) => {
    if (document.querySelector('[data-new-task-palette]')) return false
    const zone = dropZone()
    if (!zone?.getClientRects().length) return false
    if (x === undefined || y === undefined) return true
    const rect = zone.getBoundingClientRect()
    return x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
  }
  /** Tauri reports drop positions in physical pixels. */
  const isNativeOverDropZone = (position?: { x: number; y: number }) => {
    const scale = window.devicePixelRatio || 1
    return position ? isOverDropZone(position.x / scale, position.y / scale) : isOverDropZone()
  }
  /** A file tree drag is over this chat. */
  const fileTreeDragOver = () => {
    const d = fileDrag()
    return !!d && isOverDropZone(d.x, d.y)
  }
  const showDropTarget = () => dragOver() || fileTreeDragOver()
  onMount(() => {
    const target = { target: { kind: 'Webview' as const, label: getCurrentWebview().label } }
    const unlisteners: Promise<UnlistenFn>[] = [
      listen<{ paths: string[]; position?: { x: number; y: number } }>('tauri://drag-over', (ev) => {
        setDragOver(isNativeOverDropZone(ev.payload.position))
      }, target),
      listen('tauri://drag-leave', () => setDragOver(false), target),
      listen<{ paths: string[]; position?: { x: number; y: number } }>('tauri://drag-drop', (ev) => {
        setDragOver(false)
        const paths = ev.payload.paths ?? []
        if (paths.length === 0 || !isNativeOverDropZone(ev.payload.position)) return
        void addFilePaths(paths)
      }, target),
    ]
    onCleanup(onFileDrop((paths, x, y) => {
      if (!isOverDropZone(x, y)) return false
      void addFilePaths(paths)
      return true
    }))
    onCleanup(() => { for (const u of unlisteners) u.then(fn => fn()).catch(() => {}) })
  })

  const isOtherEditableTarget = (target: EventTarget | null): boolean => {
    if (!(target instanceof Element)) return false
    if (target.closest('.composer-editor')) return false
    return !!target.closest('input, textarea, select, [contenteditable="true"]')
  }

  const handleDragOver = (e: DragEvent) => {
    if (currentApproval() || showPlanViewer() || isOtherEditableTarget(e.target)) return
    e.preventDefault()
    if (hasDraggedFiles(e.dataTransfer)) setDragOver(true)
  }
  const handleDragLeave = (e: DragEvent) => {
    if (e.currentTarget && e.relatedTarget instanceof Node && (e.currentTarget as HTMLElement).contains(e.relatedTarget)) return
    setDragOver(false)
  }
  const handleDrop = async (e: DragEvent) => {
    setDragOver(false)
    if (e.defaultPrevented) return
    if (currentApproval() || showPlanViewer() || isOtherEditableTarget(e.target)) return
    const files = e.dataTransfer?.files
    if (files && files.length > 0) {
      e.preventDefault()
      await addFiles(files)
      return
    }
    const text = extractDroppedText(e.dataTransfer)
    if (text) {
      e.preventDefault()
      insertDroppedText(text)
    }
  }


  const isEditableFocused = (el: Element | null): boolean =>
    !!el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || (el as HTMLElement).isContentEditable || !!el.closest('.cm-editor'))

  const isButtonLikeFocused = (el: Element | null): boolean =>
    !!el && !!el.closest('button, a, select')

  // Keyboard shortcuts for approval/question UI
  onMount(() => {
    const approvalKeyHandler = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return
      if (!isComposerVisible() || hasCoveringModal()) return
      // Plan response: Enter to approve (only when feedback input, composer, or a button isn't focused)
      if (showPlanResponse() && !currentApproval()) {
        const isInputFocused = isEditableFocused(document.activeElement)
        if (e.key === 'Enter' && !e.shiftKey && !isInputFocused && !isButtonLikeFocused(document.activeElement) && !planActionPending()) {
          e.preventDefault()
          handleApprovePlan()
          return
        }
        if (e.key === 'Escape') {
          e.preventDefault()
          const sid = props.sessionId
          if (sid) setPlanFilePathForSession(sid, null)
          return
        }
        return
      }

      const approval = currentApproval()
      if (!approval) return
      if (e.metaKey || e.ctrlKey || e.altKey) return

      // MCP elicitation: the card owns its inputs; Escape dismisses.
      if (isElicitation()) {
        if (e.key === 'Escape') {
          e.preventDefault()
          respondToElicitation(approval.requestId, approval.sessionId, 'cancel')
        }
        return
      }

      // AskUserQuestion: number keys select options, Escape to skip.
      // When any input is focused (e.g. custom-answer field), printable keys
      // must reach the input — only Escape still skips. See decideQuestionKeyAction.
      if (isQuestion()) {
        const q = currentQuestion()
        if (!q) return
        if (e.key === 'Enter' && isButtonLikeFocused(document.activeElement)) return
        const isInputFocused = isEditableFocused(document.activeElement)
        const action = decideQuestionKeyAction({
          key: e.key,
          shiftKey: e.shiftKey,
          isInputFocused,
          options: q.options ?? [],
          hasMoreQuestions: questionIndex() < questions().length - 1,
        })
        switch (action.kind) {
          case 'deny':
            e.preventDefault()
            denyToolUse(approval.requestId, approval.sessionId, action.message)
            break
          case 'selectOption':
            e.preventDefault()
            selectQuestionOption(action.label)
            break
          case 'focusCustom':
            e.preventDefault()
            customAnswerRef?.focus()
            break
          case 'next':
            e.preventDefault()
            setQuestionIndex(i => i + 1)
            break
          case 'submit':
            e.preventDefault()
            submitQuestionAnswers()
            break
          case 'noop':
            break
        }
        return
      }

      // Skip shortcuts when plan viewer is active (it has its own input)
      if (showPlanViewer()) return

      // If user tabbed to a button (e.g. Deny), let Enter press that button
      if (e.key === 'Enter' && isButtonLikeFocused(document.activeElement)) return

      // Skip y/n shortcuts when an input is focused
      const isInputFocused = isEditableFocused(document.activeElement)

      // Tool approval: Enter = Allow, Escape = Deny, y/n only when not typing.
      // Default-to-no approvals can only be allowed by clicking.
      const keyAction = decideApprovalKeyAction({
        key: e.key,
        isInputFocused: !!isInputFocused,
        defaultToNo: !!approval.prompt?.defaultToNo,
      })
      if (keyAction === 'allow') {
        e.preventDefault()
        approveToolUse(approval.requestId, approval.sessionId)
      } else if (keyAction === 'deny') {
        e.preventDefault()
        denyToolUse(approval.requestId, approval.sessionId)
      }
    }
    window.addEventListener('keydown', approvalKeyHandler)
    onCleanup(() => window.removeEventListener('keydown', approvalKeyHandler))
  })

  const selectQuestionOption = (label: string) => {
    const q = currentQuestion()
    if (!q) return
    setIsCustomSelected(prev => ({ ...prev, [q.question]: false }))

    if (q.multiSelect) {
      // Toggle selection in comma-separated list
      setQuestionAnswers(prev => {
        const current = prev[q.question] || ''
        const selected = current ? current.split(', ') : []
        const idx = selected.indexOf(label)
        if (idx >= 0) {
          selected.splice(idx, 1)
        } else {
          selected.push(label)
        }
        return { ...prev, [q.question]: selected.join(', ') }
      })
    } else {
      setQuestionAnswers(prev => ({ ...prev, [q.question]: label }))
      // Auto-advance to next question after short delay
      const qs = questions()
      if (questionIndex() < qs.length - 1) {
        setTimeout(() => setQuestionIndex(i => i + 1), 200)
      }
    }
  }

  const selectCustomOption = () => {
    const q = currentQuestion()
    if (!q) return
    setIsCustomSelected(prev => ({ ...prev, [q.question]: true }))
    // Clear the preset selection so custom is the answer
    setQuestionAnswers(prev => {
      const next = { ...prev }
      delete next[q.question]
      return next
    })
    customAnswerRef?.focus()
  }

  const getEffectiveAnswers = () => {
    const answers = { ...questionAnswers() }
    const customs = customAnswers()
    const customFlags = isCustomSelected()
    for (const q of questions()) {
      if (customFlags[q.question] && customs[q.question]?.trim()) {
        answers[q.question] = customs[q.question].trim()
      }
    }
    return answers
  }

  const submitQuestionAnswers = () => {
    const approval = currentApproval()
    if (!approval) return
    const answers = getEffectiveAnswers()
    const qs = questions()
    const allAnswered = qs.every(q => answers[q.question])
    if (!allAnswered && qs.length > 0) return
    answerQuestion(approval.requestId, approval.sessionId, answers, approval.toolInput)
  }

  const formatToolInput = (input: Record<string, unknown>) => {
    const keys = Object.keys(input)
    if (keys.length === 0) return null
    // For Bash, just show the command
    if ('command' in input && typeof input.command === 'string') return input.command
    // For Edit/Write, show file path
    if ('file_path' in input && typeof input.file_path === 'string') return input.file_path as string
    return JSON.stringify(input, null, 2)
  }

  let trustBtnRef: HTMLButtonElement | undefined
  const [trustPos, setTrustPos] = createSignal<{ x: number; y: number } | undefined>()

  const planHtml = createMemo(() => {
    const p = planContent()
    if (!p) return ''
    return renderMarkdown(p.plan, {
      worktreePath: getWorktreePath(selectedTaskId() ?? undefined),
      cache: !p.streaming,
    })
  })

  return (
    <div
      ref={composerRoot}
      class="shrink-0 px-4 pb-3 min-w-0"
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      {/* MCP server asking for input */}
      <Show when={isElicitation() && currentApproval()} keyed>
        {(approval) => (
          <McpElicitationCard
            approval={approval}
            pendingCount={pendingCount()}
            onRespond={(action, content) => respondToElicitation(approval.requestId, approval.sessionId, action, content)}
          />
        )}
      </Show>

      {/* AskUserQuestion UI */}
      <Show when={isQuestion() && currentApproval()}>
        {(_approval) => {
          const q = () => currentQuestion()
          const qs = () => questions()
          return (
            <div class="bg-surface-1 ring-1 ring-accent/30 rounded-xl p-3 mb-0 min-w-0 overflow-hidden">
              <div class="flex items-center justify-between mb-2">
                <div class="flex items-center gap-2">
                  <HelpCircle size={14} class="text-accent" />
                  <span class="text-xs font-medium text-accent">Question from {sessionAgent()?.name ?? 'Agent'}</span>
                  <Show when={qs().length > 1}>
                    <span class="text-[10px] bg-accent/15 text-accent px-1.5 py-0.5 rounded-full">
                      {questionIndex() + 1}/{qs().length}
                    </span>
                  </Show>
                </div>
                <button
                  class="p-1 rounded-md text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
                  onClick={() => denyToolUse(currentApproval()!.requestId, currentApproval()!.sessionId, QUESTION_SKIP_MESSAGE)}
                  title="Skip (Esc)"
                >
                  <X size={14} />
                </button>
              </div>
              <Show when={q()}>
                {(question) => (
                  <>
                    <Show when={question().header}>
                      <div class="text-[11px] text-text-muted mb-0.5">{question().header}</div>
                    </Show>
                    <div class="text-sm text-text-primary mb-2">{question().question}</div>
                    <Show when={question().options && question().options!.length > 0}>
                      <div class="flex flex-col gap-1 mb-2">
                        <For each={question().options!}>
                          {(opt, i) => {
                            const selected = () => {
                              const val = questionAnswers()[question().question] || ''
                              if (question().multiSelect) {
                                return val.split(', ').includes(opt.label)
                              }
                              return val === opt.label
                            }
                            return (
                              <button
                                class={clsx(
                                  'flex items-start gap-2 px-2.5 py-1.5 rounded-lg text-left text-xs transition-colors min-w-0',
                                  selected()
                                    ? 'bg-accent/15 border border-accent/30 text-accent'
                                    : 'bg-surface-2 border border-border text-text-secondary hover:border-border-active'
                                )}
                                onClick={() => selectQuestionOption(opt.label)}
                              >
                                <span class={clsx(
                                  'w-4 h-4 rounded flex items-center justify-center text-[10px] font-medium shrink-0 mt-0.5',
                                  selected() ? 'bg-accent text-accent-foreground' : 'bg-surface-3 text-text-dim'
                                )}>
                                  {i() + 1}
                                </span>
                                <div class="min-w-0">
                                  <div class="font-medium">{opt.label}</div>
                                  <Show when={opt.description}>
                                    <div class="text-text-dim text-[11px] mt-0.5">{opt.description}</div>
                                  </Show>
                                </div>
                              </button>
                            )
                          }}
                        </For>
                      </div>
                    </Show>
                    {(() => {
                      const customActive = () => isCustomSelected()[question().question] ?? false
                      return (
                        <div
                          class={clsx(
                            'flex items-start gap-2 px-2.5 py-1.5 rounded-lg text-left text-xs transition-colors min-w-0 cursor-text mb-2',
                            customActive()
                              ? 'bg-accent/15 ring-1 ring-accent/30 text-accent'
                              : 'bg-surface-2 ring-1 ring-border text-text-secondary hover:ring-border-active'
                          )}
                          onClick={() => selectCustomOption()}
                        >
                          <span class={clsx(
                            'w-4 h-4 rounded flex items-center justify-center text-[10px] font-medium shrink-0 mt-0.5',
                            customActive() ? 'bg-accent text-accent-foreground' : 'bg-surface-3 text-text-dim'
                          )}>
                            {(question().options?.length ?? 0) + 1}
                          </span>
                          <input
                            ref={(el) => { customAnswerRef = el }}
                            type="text"
                            class="flex-1 min-w-0 bg-transparent outline-none text-xs text-text-primary placeholder-text-dim"
                            style={{ outline: 'none' }}
                            placeholder="Or type a custom answer..."
                            value={customAnswer()}
                            onInput={(e) => {
                              setCustomAnswer(e.currentTarget.value)
                              if (!customActive()) selectCustomOption()
                            }}
                            onFocus={() => { if (!customActive()) selectCustomOption() }}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') {
                                e.preventDefault(); e.stopPropagation()
                                const qs = questions()
                                if (questionIndex() < qs.length - 1) {
                                  setQuestionIndex(i => i + 1)
                                } else {
                                  submitQuestionAnswers()
                                }
                              }
                            }}
                          />
                        </div>
                      )
                    })()}
                  </>
                )}
              </Show>
              <div class="flex gap-2">
                <Show when={qs().length > 1 && questionIndex() > 0}>
                  <button
                    class="px-3 py-1.5 rounded-lg bg-surface-3 text-text-secondary text-xs font-medium hover:bg-surface-4 transition-colors"
                    onClick={() => setQuestionIndex(i => i - 1)}
                  >
                    Back
                  </button>
                </Show>
                <Show
                  when={questionIndex() < qs().length - 1}
                  fallback={
                    <button
                      class="flex-1 py-1.5 rounded-lg bg-accent/15 text-accent text-xs font-medium hover:bg-accent/25 transition-colors disabled:opacity-30"
                      onClick={submitQuestionAnswers}
                      disabled={(() => {
                        const answers = getEffectiveAnswers()
                        return !questions().every(q => answers[q.question])
                      })()}
                    >
                      Submit <span class="text-text-dim ml-1">(Enter)</span>
                    </button>
                  }
                >
                  <button
                    class="flex-1 py-1.5 rounded-lg bg-accent/15 text-accent text-xs font-medium hover:bg-accent/25 transition-colors disabled:opacity-30"
                    onClick={() => setQuestionIndex(i => i + 1)}
                    disabled={!questionAnswers()[currentQuestion()?.question ?? ''] && !(isCustomSelected()[currentQuestion()?.question ?? ''] && customAnswer().trim())}
                  >
                    Next <span class="text-text-dim ml-1">(Enter)</span>
                  </button>
                </Show>
              </div>
            </div>
          )
        }}
      </Show>

      {/* Backdrop for plan viewer */}
      <Show when={showPlanViewer() && planContent()}>
        <div
          class="absolute inset-0 bg-black/60 z-40"
          style={{
            opacity: planExpanded() ? 1 : 0,
            'pointer-events': planExpanded() ? 'auto' : 'none',
            transition: 'opacity 150ms cubic-bezier(0.4, 0, 0.2, 1)',
          }}
        />
      </Show>

      {/* Plan viewer — live ExitPlanMode approval or persisted plan file */}
      <Show when={showPlanViewer() && planContent()}>
        {(plan) => (
          <div
            class="bg-surface-0 flex flex-col overflow-hidden absolute bottom-0 z-50"
            style={{
              left: planExpanded() ? '0' : '16px',
              right: planExpanded() ? '0' : '16px',
              'max-height': planExpanded() ? '100%' : '50vh',
              'border-radius': planExpanded() ? '0' : '12px 12px 0 0',
              'box-shadow': planExpanded() ? 'none' : 'inset 0 0 0 1px rgb(var(--outline-rgb) / 0.08)',
              transition: 'left 150ms cubic-bezier(0.4, 0, 0.2, 1), right 150ms cubic-bezier(0.4, 0, 0.2, 1), max-height 150ms cubic-bezier(0.4, 0, 0.2, 1), border-radius 150ms cubic-bezier(0.4, 0, 0.2, 1), box-shadow 150ms cubic-bezier(0.4, 0, 0.2, 1)',
            }}
          >
            {/* Header */}
            <div class="flex items-center justify-between gap-2 px-4 py-3 border-b-1 border-b-solid border-b-border shrink-0">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-sm font-medium text-text-primary">Plan Review</span>
                <Show when={plan().filePath}>
                  {(fp) => {
                    const tid = selectedTaskId()
                    const task = tid ? taskById(tid) : undefined
                    const rel = () => {
                      if (!task?.worktreePath) return null
                      const wt = task.worktreePath.endsWith('/') ? task.worktreePath : task.worktreePath + '/'
                      return fp().startsWith(wt) ? fp().slice(wt.length) : null
                    }
                    return (
                      <Show
                        when={rel()}
                        fallback={<span class="text-[10px] text-text-dim font-mono truncate max-w-60">{fp()}</span>}
                      >
                        {(r) => (
                          <button
                            class="text-[10px] text-text-dim font-mono truncate max-w-60 hover:text-text-secondary"
                            onClick={() => tid && openFile(tid, r(), r().split('/').pop() ?? r())}
                          >
                            {r()}
                          </button>
                        )}
                      </Show>
                    )
                  }}
                </Show>
              </div>
              <div class="flex items-center gap-1.5">
                <button
                  class="p-1.5 rounded-md text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
                  onClick={() => setPlanExpanded(!planExpanded())}
                  title={planExpanded() ? 'Collapse' : 'Expand'}
                >
                  {planExpanded() ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
                </button>
              </div>
            </div>

            {/* Plan content */}
            <div class="flex-1 overflow-auto px-6 py-4 select-text cursor-text min-w-0">
              <div
                class="prose-verun text-sm text-text-secondary leading-relaxed break-words [overflow-wrap:anywhere] min-w-0 max-w-full"
                onClick={(e) => handleMarkdownLinkClick(e, selectedTaskId() ?? undefined)}
                innerHTML={planHtml()}
              />
            </div>

            {/* Footer actions */}
            <div class="flex items-center gap-3 px-4 py-3 border-t-1 border-t-solid border-t-border shrink-0 min-w-0">
              <input
                class="flex-1 min-w-0 bg-surface-1 border border-border rounded-lg px-3 py-2 text-sm text-text-primary outline-none placeholder-text-dim focus:border-border-active transition-colors disabled:opacity-60"
                style={{ outline: 'none' }}
                placeholder={plan().streaming ? 'Plan is still streaming...' : 'Request changes...'}
                value={planChanges()}
                onInput={(e) => setPlanChanges(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && !planActionPending() && !plan().streaming) {
                    e.preventDefault()
                    handlePlanViewerAction(planChanges().trim())
                  }
                }}
                disabled={planActionPending() || plan().streaming}
              />
              <button
                class={clsx(
                  'px-4 py-2 rounded-lg text-sm font-medium transition-colors shrink-0',
                  (planActionPending() || plan().streaming) && 'opacity-60 cursor-not-allowed',
                  planChanges().trim()
                    ? 'bg-amber-500/15 text-amber-400 hover:bg-amber-500/25'
                    : 'bg-status-running/15 text-status-running hover:bg-status-running/25'
                )}
                disabled={planActionPending() || plan().streaming}
                onClick={() => handlePlanViewerAction(planChanges().trim())}
              >
                {plan().streaming ? 'Streaming...' : planActionPending() ? 'Working...' : planChanges().trim() ? 'Send' : 'Approve'} <span class="text-text-dim ml-1">(Enter)</span>
              </button>
            </div>
          </div>
        )}
      </Show>

      {/* Tool approval overlay */}
      <Show when={!isQuestion() && !isExitPlanMode() && !isElicitation() && currentApproval()}>
        {(approval) => (
          <div class="bg-surface-1 ring-1 ring-amber-500/30 rounded-xl p-3 mb-0 min-w-0 overflow-hidden">
            <div class="flex items-center justify-between mb-2">
              <div class="flex items-center gap-2">
                <ShieldAlert size={14} class="text-amber-500" />
                <span class="text-xs font-medium text-amber-500">Tool Approval</span>
                <Show when={pendingCount() > 1}>
                  <span class="text-[10px] bg-amber-500/15 text-amber-500 px-1.5 py-0.5 rounded-full">
                    +{pendingCount() - 1} more
                  </span>
                </Show>
              </div>
            </div>
            <div class="text-sm font-medium text-text-primary mb-1">{approval().prompt?.title ?? approval().prompt?.displayName ?? approval().toolName}</div>
            <Show when={approval().prompt?.description}>
              <div class="text-xs text-text-muted mb-1 whitespace-pre-wrap break-words">{approval().prompt?.description}</div>
            </Show>
            <Show when={approval().prompt?.requiresUserInteraction}>
              <div class="text-[11px] text-amber-500 mb-1">Needs your decision — never auto-approved</div>
            </Show>
            <Show when={formatToolInput(approval().toolInput)}>
              {(detail) => (
                <pre class="text-[11px] text-text-muted font-mono bg-surface-2 rounded-lg p-2 mb-2 max-h-32 overflow-auto whitespace-pre-wrap break-all">
                  {detail()}
                </pre>
              )}
            </Show>
            <div class="flex gap-2">
              <button
                class="flex-1 py-1.5 rounded-lg bg-status-running/15 text-status-running text-xs font-medium hover:bg-status-running/25 transition-colors"
                onClick={() => approveToolUse(approval().requestId, approval().sessionId)}
              >
                Allow <Show when={!approval().prompt?.defaultToNo}><span class="text-text-dim ml-1">(Enter)</span></Show>
              </button>
              <button
                class="flex-1 py-1.5 rounded-lg bg-status-error/15 text-status-error text-xs font-medium hover:bg-status-error/25 transition-colors"
                onClick={() => denyToolUse(approval().requestId, approval().sessionId)}
              >
                Deny <span class="text-text-dim ml-1">{approval().prompt?.defaultToNo ? '(Enter/Esc)' : '(Esc)'}</span>
              </button>
            </div>
          </div>
        )}
      </Show>

      {/* Plan response panel */}
      <Show when={showPlanResponse() && !currentApproval()}>
        <div class="bg-surface-1 ring-1 ring-accent/30 rounded-xl p-3 mb-0 min-w-0 overflow-hidden">
          <div class="flex items-center justify-between mb-3">
            <div class="flex items-center gap-2">
              <ListChecks size={14} class="text-accent" />
              <span class="text-xs font-medium text-accent">Plan ready</span>
            </div>
            <div class="flex items-center gap-1.5">
              <button
                class="p-1 rounded-md text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
                onClick={() => { const sid = props.sessionId; if (sid) setPlanFilePathForSession(sid, null) }}
                title="Dismiss (Esc)"
              >
                <X size={14} />
              </button>
              <button
                class={clsx(
                  'px-3 py-1.5 rounded-lg text-xs font-medium transition-colors',
                  planActionPending()
                    ? 'bg-status-running/15 text-status-running opacity-60 cursor-not-allowed'
                    : 'bg-status-running/15 text-status-running hover:bg-status-running/25'
                )}
                disabled={planActionPending()}
                onClick={handleApprovePlan}
              >
                {planActionPending() ? 'Working...' : 'Approve'} <span class="text-text-dim ml-1">(Enter)</span>
              </button>
            </div>
          </div>
          <div class="flex gap-2 min-w-0">
            <input
              class="flex-1 min-w-0 bg-surface-2 border border-border rounded-lg px-3 py-1.5 text-xs text-text-primary outline-none placeholder-text-dim focus:border-border-active transition-colors"
              placeholder="Ask for changes..."
              value={planFeedback()}
              onInput={(e) => setPlanFeedback(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault()
                  handlePlanFeedback()
                }
              }}
            />
            <button
              class="px-3 py-1.5 rounded-lg bg-surface-3 text-text-secondary text-xs font-medium hover:bg-surface-4 transition-colors disabled:opacity-30"
              onClick={handlePlanFeedback}
              disabled={!planFeedback().trim()}
            >
              Send
            </button>
          </div>
        </div>
      </Show>

      {/* Queued message indicator (setup hook still running) */}
      <Show when={selectedTaskId() && queuedMessages[selectedTaskId()!]}>
        <div class="flex items-center gap-2 min-w-0 px-3 py-1.5 mb-1 text-xs text-text-dim bg-surface-1 rounded-lg ring-1 ring-accent/10">
          <Show when={isSetupRunning(selectedTaskId()!)}><Loader2 size={10} class="animate-spin text-accent shrink-0" /></Show>
          <span class="min-w-0 flex-1 truncate">{queuedNote(selectedTaskId()!)}</span>
          <button
            class="ml-auto shrink-0 text-text-dim hover:text-text-muted transition-colors"
            onClick={() => {
              const tid = selectedTaskId()!
              const queued = queuedMessages[tid]
              if (queued) {
                setMessage(queued.message)
                clearQueuedMessage(tid)
              }
            }}
            title="Cancel queued message"
          >
            <X size={12} />
          </button>
        </div>
      </Show>

      <Show when={editingMessageIdx() !== null || editingStepId() !== null}>
        <div class="px-3 pb-0.5">
          <span class="text-[10px] text-text-dim">
            Editing next step · Escape to cancel
          </span>
        </div>
      </Show>
      <Show when={props.isRunning && editingMessageIdx() === null && editingStepId() === null && (message().trim() || attachments().length > 0)}>
        <div class="px-3 pb-0.5">
          <span class="text-[10px] text-text-dim">
            Enter to add next step · Cmd+Shift+Enter to add & arm · Cmd+Enter to redirect
          </span>
        </div>
      </Show>
      <Show when={!props.isRunning && editingMessageIdx() === null && editingStepId() === null && getSteps(props.sessionId).length > 0}>
        <div class="px-3 pb-0.5">
          <span class="text-[10px] text-text-dim">
            Cmd+Enter to send next step
          </span>
        </div>
      </Show>

      <div class={clsx(
        'relative bg-surface-1 rounded-xl transition-all outline-none',
        currentApproval() || (showPlanViewer() && planContent()) ? 'hidden' : '',
        (editingMessageIdx() !== null || editingStepId() !== null)
          ? 'ring-1 ring-amber-500/40 shadow-[0_0_0_2px_rgba(245,158,11,0.12)]'
          : planMode()
            ? 'ring-1 ring-accent/40 shadow-[0_0_0_2px_rgba(59,130,246,0.15)]'
            : showDropTarget()
              ? 'ring-1 ring-accent/50 bg-accent/5'
              : ''
      )}>
        {/* Command palette — onMouseDown preventDefault keeps focus in the input */}
        <Show when={showPalette() && skillContext()}>
          <div onMouseDown={e => e.preventDefault()}>
            <CommandPalette
              query={message()}
              context={skillContext()!}
              onSelect={handleCommandSelect}
              onTab={(cmd) => {
                if (cmd.name === 'plan') {
                  setPlanMode(!planMode())
                  setMessage('')
                  setShowPalette(false)
                  return
                }
                setMessage(`/${cmd.name} `)
                setShowPalette(false)
              }}
              onDismiss={() => setShowPalette(false)}
            />
          </div>
        </Show>

        {/* File mention palette */}
        <Show when={showFileMention()}>
          <div onMouseDown={e => e.preventDefault()}>
            <FileMention
              query={fileMentionQuery()}
              files={worktreeFiles()}
              onSelect={handleFileMentionSelect}
              onDismiss={() => setShowFileMention(false)}
            />
          </div>
        </Show>

        {/* Non-inline attachments (non-image files + any unreferenced image attachments) */}
        {(() => {
          const stripItems = () => {
            const refs = referencedImageIndices(message())
            let imgNum = 0
            return attachments()
              .map((att, idx) => {
                const isImg = att.mimeType.startsWith('image/')
                const num = isImg ? ++imgNum : 0
                return { att, idx, isImg, num }
              })
              .filter(item => !item.isImg || !refs.has(item.num))
          }
          return (
            <Show when={stripItems().length > 0}>
              <div class="flex gap-2 px-3 pt-2 pb-1 overflow-x-auto">
                <For each={stripItems()}>
                  {(item) => (
                    <Show
                      when={item.isImg}
                      fallback={<div class="shrink-0 self-end"><FileChip file={item.att} onRemove={() => removeAttachment(item.idx)} /></div>}
                    >
                      <div class="relative shrink-0 group">
                        <button
                          type="button"
                          class="block cursor-pointer"
                          onClick={() => setViewerAttachment(item.att)}
                          title="Open image"
                        >
                          <BlobImage
                            hash={item.att.hash}
                            mimeType={item.att.mimeType}
                            alt={item.att.name}
                            class="w-16 h-16 object-cover rounded-xl border border-border transition-all duration-150 hover:border-border-active hover:brightness-110 hover:scale-[1.03]"
                          />
                        </button>
                        <button
                          class="absolute -top-1 -right-1 w-4 h-4 rounded-full bg-surface-3 border border-border flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity"
                          onClick={() => removeAttachment(item.idx)}
                        >
                          <X size={10} class="text-text-muted" />
                        </button>
                      </div>
                    </Show>
                  )}
                </For>
              </div>
            </Show>
          )
        })()}

        <input
          type="file"
          accept="image/png,image/jpeg,image/gif,image/webp"
          multiple
          class="hidden"
          ref={(el) => { fileInputRef = el }}
          onChange={(e) => {
            const files = e.currentTarget.files
            if (files) addFiles(files)
            e.currentTarget.value = ''
          }}
        />

        {/* CodeMirror 6 composer — native macOS editing, undo/redo, inline mention chips */}
        <div class="relative">
          <Show when={!message()}>
            <div class="absolute inset-0 text-sm text-text-dim leading-normal px-3.5 pt-3 pb-2 pointer-events-none select-none">
              {showDropTarget()
                ? 'Drop files here...'
                : props.sessionId
                  ? 'Ask for changes, @reference files, use /skills'
                  : 'Select a session first'}
            </div>
          </Show>
          <ComposerEditor
            ref={(h) => { editorRef = h }}
            sessionId={props.sessionId}
            value={message()}
            images={imageAttachments()}
            editable={!!props.sessionId}
            onChange={handleEditorChange}
            onSelectionChange={(pos) => { if (!dictating) updateOverlays(undefined, pos) }}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            onDropFiles={(files) => { setDragOver(false); void addFiles(files) }}
            onFocus={() => updateOverlays()}
            onBlur={() => {
              setShowPalette(false)
              setShowFileMention(false)
              setHoveredImage(null)
            }}
            onMentionClick={(filePath) => {
              const tid = selectedTaskId()
              const name = filePath.split('/').pop() ?? filePath
              if (tid) openFile(tid, filePath, name)
            }}
            onImageClick={(_idx, att) => setViewerAttachment(att)}
            onRemoveImage={(idx) => removeImageByNumber(idx)}
            onImageHover={(att, index, rect) => setHoveredImage({ att, index, rect })}
            onImageHoverEnd={() => setHoveredImage(null)}
          />
          <Show when={hoveredImage()}>
            {(h) => <ImageHoverPreview attachment={h().att} index={h().index} rect={h().rect} />}
          </Show>
        </div>

        {/* Bottom toolbar */}
        <div class="flex items-end justify-between gap-2 px-2 pb-2 pt-0.5">
          <div class="flex flex-wrap items-center gap-0.5 min-w-0 whitespace-nowrap">
            {/* Model selector */}
            <ModelSelector
              model={currentModel()}
              agentType={sessionAgent()?.id ?? 'claude' as AgentType}
              onChange={(m) => {
                const sid = props.sessionId
                if (sid) updateSessionModel(sid, m)
              }}
              disabled={!props.sessionId}
            />

            <Show when={sessionAgent()?.supportsPlanMode !== false}>
              <button
                class={clsx(
                  'flex items-center gap-1 px-2 py-1 rounded-md text-[11px] transition-colors',
                  planMode()
                    ? 'text-accent'
                    : 'text-text-muted hover:text-text-secondary hover:bg-surface-2',
                  'disabled:opacity-30'
                )}
                onClick={() => setPlanMode(!planMode())}
                disabled={!props.sessionId}
                title="Plan mode - agent will plan before acting"
              >
                <ListChecks size={13} />
                <span>Plan</span>
              </button>
            </Show>

            <Show when={sessionAgent()?.supportsEffort !== false}>
              <button
                class={clsx(
                  'flex items-center gap-1 px-2 py-1 rounded-md text-[11px] transition-colors',
                  thinkingMode()
                    ? 'text-accent'
                    : 'text-text-muted hover:text-text-secondary hover:bg-surface-2',
                  'disabled:opacity-30'
                )}
                onClick={() => {
                  // Cycle reasoning effort: Max (--effort max) -> Med (default) -> Low (--effort low) -> Max
                  if (thinkingMode()) {
                    setThinking(false)
                    setFast(false)
                  } else if (!fastMode()) {
                    setThinking(false)
                    setFast(true)
                  } else {
                    setFast(false)
                    setThinking(true)
                  }
                }}
                disabled={!props.sessionId}
                title="Reasoning effort (Max / Med / Low)"
              >
                <Brain size={13} />
                <span>
                  {thinkingMode() ? 'Effort: Max' : fastMode() ? 'Effort: Low' : 'Effort: Med'}
                </span>
              </button>
            </Show>

            {/* Trust level selector */}
            <div class="relative">
              <button
                ref={trustBtnRef}
                class={clsx(
                  'flex items-center gap-1 px-2 py-1 rounded-md text-[11px] transition-colors',
                  trustLevel() === 'full_auto'
                    ? 'text-status-running bg-status-running/10 hover:bg-status-running/15'
                    : trustLevel() === 'supervised'
                      ? 'text-amber-400 bg-amber-400/10 hover:bg-amber-400/15'
                      : 'text-text-muted hover:text-text-secondary hover:bg-surface-2',
                  'disabled:opacity-30'
                )}
                onClick={() => {
                  if (!showTrustMenu() && trustBtnRef) {
                    const r = trustBtnRef.getBoundingClientRect()
                    setTrustPos({ x: r.left, y: r.top - 6 })
                  }
                  setShowTrustMenu(!showTrustMenu())
                }}
                disabled={!props.sessionId}
                title={`Tool policy: ${trustMenu().find(o => o.value === trustLevel())?.title ?? trustLevel()}`}
              >
                {trustLevel() === 'full_auto' ? <ShieldCheck size={13} /> :
                 trustLevel() === 'supervised' ? <ShieldAlert size={13} /> :
                 <Shield size={13} />}
                <span>
                  {trustLevel() === 'full_auto' ? 'Full auto' :
                   trustLevel() === 'supervised' ? 'Ask' :
                   'Auto'}
                </span>
              </button>
              <Popover open={showTrustMenu()} onClose={() => setShowTrustMenu(false)} pos={trustPos()} placement="above" class="py-2 w-64 max-w-[calc(100vw-2rem)]">
                <div class="px-3 pb-2 text-[10px] uppercase tracking-wider text-text-muted font-medium">Tool policy</div>
                <For each={trustMenu()}>
                  {(opt) => {
                    const selected = () => trustLevel() === opt.value
                    return (
                      <button
                        class={clsx(
                          'w-full text-left px-3 py-2 text-[11px] flex items-center gap-2 transition-colors',
                          selected()
                            ? 'bg-accent/10 text-text-primary'
                            : 'text-text-secondary hover:bg-surface-3 hover:text-text-primary'
                        )}
                        onClick={() => handleTrustChange(opt.value)}
                      >
                        <div class="flex-1 min-w-0">
                          <div class={clsx('font-medium text-[12px]', selected() ? 'text-text-primary' : 'text-text-primary/90')}>
                            {opt.title}
                          </div>
                          <div class="text-[10px] text-text-dim mt-0.5">{opt.subtitle}</div>
                        </div>
                        <Show when={selected()}>
                          <Check size={13} class="text-accent-hover flex-shrink-0" />
                        </Show>
                      </button>
                    )
                  }}
                </For>
              </Popover>
            </div>

            {/* Usage chip */}
            <UsageChip sessionId={props.sessionId} />
            <Show when={props.sessionId}>
              {(sid) => <McpStatusChip sessionId={sid()} />}
            </Show>
          </div>

          <div class="flex items-center gap-1 shrink-0">
            {/* Attach button */}
            <button
              class="w-7 h-7 flex items-center justify-center rounded-lg text-text-dim hover:text-text-muted hover:bg-surface-2 transition-colors shrink-0 disabled:opacity-30"
              onClick={() => fileInputRef?.click()}
              disabled={!props.sessionId}
              title="Attach image"
            >
              <Plus size={16} />
            </button>

            {/* Stop button */}
            <Show when={props.isRunning}>
              <button
                class="w-7 h-7 flex items-center justify-center rounded-lg bg-status-error/10 text-status-error hover:bg-status-error/20 transition-colors"
                onClick={handleAbort}
                title="Stop session"
              >
                <Square size={14} />
              </button>
            </Show>

            <Show when={!(props.isRunning && editingStepId() === null && editingMessageIdx() === null)}>
              <Show
                when={editingStepId() !== null || editingMessageIdx() !== null}
                fallback={
                  <button
                    class={clsx(
                      'w-7 h-7 flex items-center justify-center rounded-lg transition-colors',
                      (!message().trim() && attachments().length === 0) || !props.sessionId
                        ? 'text-text-dim/20'
                        : 'text-text-dim hover:text-accent hover:bg-accent/10'
                    )}
                    onClick={() => handleAddStep(false)}
                    disabled={(!message().trim() && attachments().length === 0) || !props.sessionId}
                    title="Add as next step"
                  >
                    <ListPlus size={16} />
                  </button>
                }
              >
                <button
                  class="w-7 h-7 flex items-center justify-center rounded-lg text-text-dim hover:text-status-error hover:bg-status-error/10 transition-colors"
                  onClick={handleCancelEdit}
                  title="Cancel edit (Esc)"
                >
                  <X size={16} />
                </button>
              </Show>
            </Show>

            <DictationControl available={dictationTarget()} />

            {/* Primary Send / Save / Add-next-step button */}
            <Show
              when={props.isRunning && editingStepId() === null && editingMessageIdx() === null}
              fallback={
                <Show
                  when={editingStepId() !== null || editingMessageIdx() !== null}
                  fallback={
                    <button
                      aria-label="Send"
                      class={clsx(
                        'w-7 h-7 flex items-center justify-center rounded-lg transition-colors',
                        (!message().trim() && attachments().length === 0 && !isDictatingHere()) || !props.sessionId || sending()
                          ? 'text-text-dim/30 border border-border'
                          : willAutoSend()
                            ? 'text-accent bg-accent/15 border border-accent/40 hover:bg-accent/25'
                            : 'text-text-primary bg-surface-3 border border-border-active hover:bg-surface-4'
                      )}
                      onClick={handleSendOrDictationSend}
                      disabled={(!message().trim() && attachments().length === 0 && !isDictatingHere()) || !props.sessionId || sending()}
                      title={
                        willAutoSend()
                          ? 'Will send when dictation finishes'
                          : isDictatingHere()
                            ? 'Finish dictating and send'
                            : 'Send (Enter)'
                      }
                    >
                      <ArrowUp size={16} />
                    </button>
                  }
                >
                  <button
                    class={clsx(
                      'w-7 h-7 flex items-center justify-center rounded-lg transition-colors',
                      !message().trim() && !isDictatingHere()
                        ? 'text-text-dim/30 border border-border'
                        : 'text-amber-500 bg-amber-500/10 border border-amber-500/30 hover:bg-amber-500/20'
                    )}
                    onClick={() => {
                      if (isDictatingHere() && props.sessionId) {
                        setPendingDictationSend(props.sessionId)
                        stopDictation()
                        return
                      }
                      handleSaveEdit()
                    }}
                    disabled={!message().trim() && !isDictatingHere()}
                    title="Save edit (Enter)"
                  >
                    <Check size={16} />
                  </button>
                </Show>
              }
            >
              <button
                class={clsx(
                  'w-7 h-7 flex items-center justify-center rounded-lg transition-colors relative',
                  (!message().trim() && attachments().length === 0 && !isDictatingHere()) || !props.sessionId || sending()
                    ? 'text-text-dim/30 border border-border'
                    : 'text-accent bg-accent/10 border border-accent/30 hover:bg-accent/20'
                )}
                onClick={handleAddStepOrDictationSend}
                disabled={(!message().trim() && attachments().length === 0 && !isDictatingHere()) || !props.sessionId || sending()}
                title={
                  willAutoSend()
                    ? 'Will add step when dictation finishes'
                    : isDictatingHere()
                      ? 'Finish dictating and add step'
                      : 'Add next step (Enter)'
                }
              >
                <ListPlus size={16} />
              </button>
            </Show>
          </div>
        </div>
      </div>
      <Show when={viewerAttachment()}>
        {(att) => (
          <ImageViewer
            open={true}
            hash={att().hash}
            mimeType={att().mimeType}
            name={att().name}
            onClose={() => setViewerAttachment(null)}
          />
        )}
      </Show>
    </div>
  )
}
