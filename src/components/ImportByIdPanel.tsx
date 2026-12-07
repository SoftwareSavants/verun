import { For, Show, createEffect, createSignal, onCleanup, type Component } from 'solid-js'
import { produce } from 'solid-js/store'
import { ArrowRight, CheckCircle2, FolderOpen, Hash, Loader2, Sparkles, X } from 'lucide-solid'
import * as ipc from '../lib/ipc'
import type { AgentType } from '../types'
import { AGENT_DISPLAY_NAMES } from '../types'
import { agents } from '../store/agents'
import { projectById } from '../store/projects'
import { setTasks } from '../store/tasks'
import { reopenSession, setOutputItems, setSessions } from '../store/sessions'
import { setMainView } from '../store/editorView'
import {
  addToast,
  focusOrSelectTask,
  setPendingSessionNav,
  setSelectedSessionIdForTask,
} from '../store/ui'
import { agentIcon } from '../lib/agents'
import SvgIcon from './SvgIcon'

export interface ImportByIdPanelProps {
  projectId: string
  /** When set, imports into this existing task instead of creating a new task. */
  targetTaskId?: string
  /** Workspace overrides when importing as a new task (from NewTaskView). */
  baseBranch?: string
  directory?: string
  defaultAgent?: AgentType
  /** Called when lookup detects an outside session matching a known Verun project. */
  onSuggestProject?: (projectId: string) => void
  onDone: () => void
  /**
   * Embedded mode (used inside Recent tab): drives lookup from a parent search input
   * instead of rendering a separate ID input box.
   */
  externalQuery?: string
  /** In embedded mode, skip showing the notFound fallback while local Recent results exist. */
  hasLocalMatches?: boolean
  /** In embedded mode, skip duplicating Verun sessions already listed in Recent. */
  skipVerunSessionIds?: string[]
  /** In embedded mode, skip duplicating outside sessions already listed in Recent. */
  skipOutsideResumeIds?: string[]
  /** Increment to trigger an immediate lookup (e.g. when pressing Enter in parent input). */
  enterTick?: number
}

const RESUMABLE_FALLBACK: AgentType[] = ['claude', 'codex', 'antigravity', 'cursor', 'opencode', 'grok']

export const ImportByIdPanel: Component<ImportByIdPanelProps> = (props) => {
  const [internalQuery, setInternalQuery] = createSignal('')
  const isEmbedded = () => props.externalQuery !== undefined
  const query = () => (props.externalQuery !== undefined ? props.externalQuery : internalQuery())
  const [lookingUp, setLookingUp] = createSignal(false)
  const [result, setResult] = createSignal<ipc.SessionLookupResult | null>(null)
  const [manualAgent, setManualAgent] = createSignal<AgentType>(props.defaultAgent ?? 'claude')
  const [customTitle, setCustomTitle] = createSignal('')
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal('')
  let inputRef: HTMLInputElement | undefined
  let lookupSeq = 0
  let lastEnterTick = props.enterTick ?? 0

  const agentOptions = () => {
    const installed = agents.filter(a => a.installed).map(a => a.id)
    return installed.length > 0 ? installed : RESUMABLE_FALLBACK
  }

  const runLookup = async (raw: string) => {
    const id = raw.trim()
    const seq = ++lookupSeq
    setError('')
    if (!id) {
      setResult(null)
      setLookingUp(false)
      return
    }
    setLookingUp(true)
    try {
      const res = await ipc.lookupSessionById(id)
      if (seq !== lookupSeq) return
      setResult(res)
      if (res.kind === 'outsideSession' && res.matchedProjectId && !props.targetTaskId) {
        props.onSuggestProject?.(res.matchedProjectId)
      }
    } catch (e) {
      if (seq !== lookupSeq) return
      setResult({ kind: 'notFound' })
      setError(String(e).replace(/^Error: /, ''))
    } finally {
      if (seq === lookupSeq) setLookingUp(false)
    }
  }

  createEffect(() => {
    const q = query()
    if (!q.trim()) {
      lookupSeq++
      setResult(null)
      setLookingUp(false)
      setError('')
      return
    }
    const timer = setTimeout(() => { void runLookup(q) }, 180)
    onCleanup(() => clearTimeout(timer))
  })

  createEffect(() => {
    const tick = props.enterTick ?? 0
    if (tick > lastEnterTick) {
      lastEnterTick = tick
      if (query().trim()) void runLookup(query())
    }
  })

  const openExistingTask = (task: ipc.SessionLookupResult & { kind: 'verunTask' }) => {
    setTasks(prev => prev.some(t => t.id === task.task.id) ? prev : [task.task, ...prev])
    if (task.sessionId) {
      setPendingSessionNav(task.sessionId, task.task.id)
      setSelectedSessionIdForTask(task.task.id, task.sessionId)
    }
    focusOrSelectTask(task.task)
    setMainView(task.task.id, 'session')
    props.onDone()
  }

  const openExistingSession = async (found: ipc.SessionLookupResult & { kind: 'verunSession' }) => {
    setBusy(true)
    setError('')
    try {
      setTasks(prev => prev.some(t => t.id === found.task.id) ? prev : [found.task, ...prev])
      if (found.session.closedAt != null) {
        await reopenSession(found.session.id)
      } else {
        setSessions(produce(list => {
          if (!list.some(s => s.id === found.session.id)) list.push(found.session)
        }))
      }
      setPendingSessionNav(found.session.id, found.task.id)
      focusOrSelectTask(found.task)
      setSelectedSessionIdForTask(found.task.id, found.session.id)
      setMainView(found.task.id, 'session')
      props.onDone()
    } catch (e) {
      setError(String(e).replace(/^Error: /, ''))
    } finally {
      setBusy(false)
    }
  }

  const performImport = async (agentType: AgentType, title?: string | null, accountId?: string | null) => {
    const id = query().trim()
    if (!id || busy()) return
    setBusy(true)
    setError('')
    try {
      const res = await ipc.importSessionById({
        resumeId: id,
        agentType,
        title: title ?? (customTitle().trim() || null),
        accountId: accountId ?? null,
        targetTaskId: props.targetTaskId ?? null,
        projectId: props.targetTaskId ? null : props.projectId,
        baseBranch: props.targetTaskId ? null : (props.baseBranch ?? null),
        directory: props.targetTaskId ? null : (props.directory ?? null),
      })
      setTasks(prev => prev.some(t => t.id === res.task.id) ? prev : [res.task, ...prev])
      setSessions(produce(list => {
        if (!list.some(s => s.id === res.session.id)) list.push(res.session)
      }))
      setOutputItems(res.session.id, [])
      setPendingSessionNav(res.session.id, res.task.id)
      focusOrSelectTask(res.task)
      setSelectedSessionIdForTask(res.task.id, res.session.id)
      setMainView(res.task.id, 'session')
      addToast(props.targetTaskId ? 'Session imported into task' : 'Session imported as new task', 'success')
      props.onDone()
    } catch (e) {
      setError(String(e).replace(/^Error: /, ''))
    } finally {
      setBusy(false)
    }
  }

  const triggerPrimary = () => {
    if (busy()) return
    const res = result()
    if (!res) {
      if (query().trim()) void runLookup(query())
      return
    }
    if (res.kind === 'verunTask') openExistingTask(res)
    else if (res.kind === 'verunSession') void openExistingSession(res)
    else if (res.kind === 'outsideSession') {
      void performImport(res.session.agentType, res.session.title, res.session.accountId)
    } else {
      void performImport(manualAgent())
    }
  }

  const shouldShowResult = () => {
    const res = result()
    if (!res) return false
    if (res.kind === 'verunSession' && props.skipVerunSessionIds?.includes(res.session.id)) return false
    if (res.kind === 'outsideSession' && props.skipOutsideResumeIds?.includes(res.session.resumeId)) return false
    if (res.kind === 'notFound' && isEmbedded() && props.hasLocalMatches) return false
    return true
  }

  return (
    <Show when={!isEmbedded() || query().trim().length > 0}>
      <div class={isEmbedded() ? 'px-1 pt-2 pb-1 flex flex-col gap-2' : 'p-4 flex flex-col gap-3'}>
        <Show when={!isEmbedded()}>
          <div class="flex items-center gap-2 px-3 py-2 rounded-lg bg-surface-0 ring-1 ring-outline/10 focus-within:ring-accent/50 transition-colors">
            <Hash size={13} class="text-text-dim shrink-0" />
            <input
              ref={(el) => { inputRef = el; queueMicrotask(() => el.focus()) }}
              type="text"
              aria-label="Session or task ID"
              placeholder="Paste a Claude, Codex, Antigravity, or Verun session/task ID…"
              class="flex-1 bg-transparent text-xs font-mono text-text-primary placeholder:text-text-dim placeholder:font-sans outline-none min-w-0"
              value={query()}
              disabled={busy()}
              onInput={(e) => setInternalQuery(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.isComposing) {
                  e.preventDefault()
                  triggerPrimary()
                }
              }}
              autocomplete="off"
              autocorrect="off"
              autocapitalize="off"
              spellcheck={false}
            />
            <Show when={lookingUp()}>
              <Loader2 size={13} class="animate-spin text-text-dim shrink-0" />
            </Show>
            <Show when={!lookingUp() && query()}>
              <button
                type="button"
                aria-label="Clear ID"
                class="text-text-dim hover:text-text-secondary shrink-0"
                onClick={() => { setInternalQuery(''); inputRef?.focus() }}
              >
                <X size={13} />
              </button>
            </Show>
          </div>

          <Show when={!query().trim()}>
            <p class="text-xs text-text-muted leading-relaxed">
              Paste any Verun task/session ID or CLI resume ID. If it already exists in Verun, it opens directly; otherwise Verun locates local Claude/Codex transcripts automatically or imports it to resume with your chosen agent.
            </p>
          </Show>
        </Show>

        <Show when={isEmbedded() && lookingUp() && !shouldShowResult()}>
          <div class="px-2 py-1.5 flex items-center gap-1.5 text-[11px] text-text-dim">
            <Loader2 size={11} class="animate-spin shrink-0" />
            <span>Looking up ID…</span>
          </div>
        </Show>

        <Show when={shouldShowResult() ? result() : null}>
        {(res) => (
          <>
            <Show when={res().kind === 'verunTask'}>
              {(() => {
                const found = res() as Extract<ipc.SessionLookupResult, { kind: 'verunTask' }>
                const proj = projectById(found.task.projectId)
                return (
                  <div class="rounded-lg bg-surface-2 ring-1 ring-accent/30 p-3 flex items-center gap-3">
                    <CheckCircle2 size={16} class="text-accent shrink-0" />
                    <div class="flex-1 min-w-0">
                      <div class="flex items-center gap-1.5">
                        <span class="text-xs font-medium text-text-primary truncate">{found.task.name || 'New task'}</span>
                        <span class="px-1.5 py-0.5 rounded bg-accent/15 text-accent text-[10px] font-medium shrink-0">Already in Verun</span>
                        <Show when={found.task.archived}>
                          <span class="px-1.5 py-0.5 rounded bg-surface-3 text-text-muted text-[10px] shrink-0">Archived</span>
                        </Show>
                      </div>
                      <p class="text-[11px] text-text-muted truncate mt-0.5">
                        Task in {proj?.name ?? found.task.projectId} · <span class="font-mono">{found.task.branch}</span>
                      </p>
                    </div>
                    <button
                      type="button"
                      class="btn-primary text-xs px-3 py-1.5 flex items-center gap-1.5 shrink-0"
                      onClick={() => openExistingTask(found)}
                    >
                      Open task <ArrowRight size={12} />
                    </button>
                  </div>
                )
              })()}
            </Show>

            <Show when={res().kind === 'verunSession'}>
              {(() => {
                const found = res() as Extract<ipc.SessionLookupResult, { kind: 'verunSession' }>
                const proj = projectById(found.task.projectId)
                const isClosed = found.session.closedAt != null
                return (
                  <div class="rounded-lg bg-surface-2 ring-1 ring-accent/30 p-3 flex items-center gap-3">
                    <SvgIcon svg={agentIcon(found.session.agentType)} size={16} />
                    <div class="flex-1 min-w-0">
                      <div class="flex items-center gap-1.5">
                        <span class="text-xs font-medium text-text-primary truncate">
                          {found.session.name || AGENT_DISPLAY_NAMES[found.session.agentType]}
                        </span>
                        <span class="px-1.5 py-0.5 rounded bg-accent/15 text-accent text-[10px] font-medium shrink-0">Already in Verun</span>
                        <Show when={isClosed}>
                          <span class="px-1.5 py-0.5 rounded bg-surface-3 text-text-muted text-[10px] shrink-0">Closed · will reopen</span>
                        </Show>
                      </div>
                      <p class="text-[11px] text-text-muted truncate mt-0.5">
                        {found.task.name || 'New task'} · {proj?.name ?? found.task.projectId}
                      </p>
                    </div>
                    <button
                      type="button"
                      disabled={busy()}
                      class="btn-primary text-xs px-3 py-1.5 flex items-center gap-1.5 shrink-0"
                      onClick={() => { void openExistingSession(found) }}
                    >
                      <Show when={busy()} fallback={<>Open session <ArrowRight size={12} /></>}>
                        <Loader2 size={12} class="animate-spin" /> Opening…
                      </Show>
                    </button>
                  </div>
                )
              })()}
            </Show>

            <Show when={res().kind === 'outsideSession'}>
              {(() => {
                const found = res() as Extract<ipc.SessionLookupResult, { kind: 'outsideSession' }>
                return (
                  <div class="rounded-lg bg-surface-2 ring-1 ring-outline/10 p-3 flex items-center gap-3">
                    <SvgIcon svg={agentIcon(found.session.agentType)} size={16} />
                    <div class="flex-1 min-w-0">
                      <div class="flex items-center gap-1.5">
                        <span class="text-xs font-medium text-text-primary truncate">{found.session.title}</span>
                        <span class="px-1.5 py-0.5 rounded bg-accent/15 text-accent text-[10px] font-medium shrink-0">Found on this Mac</span>
                        <span class="px-1.5 py-0.5 rounded bg-surface-3 text-text-secondary text-[10px] shrink-0">
                          {AGENT_DISPLAY_NAMES[found.session.agentType]}
                        </span>
                      </div>
                      <Show when={found.session.sourceCwd}>
                        <p class="text-[11px] text-text-dim truncate mt-0.5 flex items-center gap-1">
                          <FolderOpen size={10} class="shrink-0" />
                          <span class="truncate font-mono">{found.session.sourceCwd}</span>
                        </p>
                      </Show>
                    </div>
                    <button
                      type="button"
                      disabled={busy()}
                      class="btn-primary text-xs px-3 py-1.5 flex items-center gap-1.5 shrink-0"
                      onClick={() => { void performImport(found.session.agentType, found.session.title, found.session.accountId) }}
                    >
                      <Show when={busy()} fallback={<>{props.targetTaskId ? 'Import session' : 'Import as task'} <ArrowRight size={12} /></>}>
                        <Loader2 size={12} class="animate-spin" /> Importing…
                      </Show>
                    </button>
                  </div>
                )
              })()}
            </Show>

            <Show when={res().kind === 'notFound'}>
              <div class="rounded-lg bg-surface-2 ring-1 ring-outline/10 p-3 flex flex-col gap-2.5">
                <div class="flex items-center gap-1.5 text-xs text-text-secondary">
                  <Sparkles size={13} class="text-text-dim shrink-0" />
                  <span>Import by ID — pick the agent to resume <span class="font-mono text-text-primary">{query().trim()}</span>:</span>
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  <For each={agentOptions()}>
                    {(agentId) => (
                      <button
                        type="button"
                        aria-pressed={manualAgent() === agentId}
                        onClick={() => setManualAgent(agentId)}
                        class="px-2 py-1 rounded-md text-[11px] flex items-center gap-1.5 transition-colors"
                        classList={{
                          'bg-accent/15 text-accent ring-1 ring-accent/40 font-medium': manualAgent() === agentId,
                          'bg-surface-1 text-text-secondary ring-1 ring-outline/8 hover:bg-surface-3': manualAgent() !== agentId,
                        }}
                      >
                        <SvgIcon svg={agentIcon(agentId)} size={12} />
                        {AGENT_DISPLAY_NAMES[agentId]}
                      </button>
                    )}
                  </For>
                </div>
                <div class="flex items-center gap-2">
                  <input
                    type="text"
                    aria-label="Optional session name"
                    placeholder="Optional label (defaults to agent name)…"
                    class="flex-1 min-w-0 px-2.5 py-1.5 rounded-md bg-surface-0 ring-1 ring-outline/8 focus:ring-accent/50 text-xs text-text-primary placeholder:text-text-dim outline-none"
                    value={customTitle()}
                    disabled={busy()}
                    onInput={(e) => setCustomTitle(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !e.isComposing) {
                        e.preventDefault()
                        void performImport(manualAgent())
                      }
                    }}
                  />
                  <button
                    type="button"
                    disabled={busy() || !query().trim()}
                    class="btn-primary text-xs px-3 py-1.5 flex items-center gap-1.5 shrink-0"
                    onClick={() => { void performImport(manualAgent()) }}
                  >
                    <Show when={busy()} fallback={<>{props.targetTaskId ? 'Import session' : 'Import as task'} <ArrowRight size={12} /></>}>
                      <Loader2 size={12} class="animate-spin" /> Importing…
                    </Show>
                  </button>
                </div>
              </div>
            </Show>
          </>
        )}
        </Show>

        <Show when={error()}>
          <p role="alert" class="text-xs text-status-error">{error()}</p>
        </Show>
      </div>
    </Show>
  )
}
