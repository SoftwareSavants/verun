import { Component, For, Show, createSignal, createEffect, createMemo, onCleanup } from 'solid-js'
import { Portal } from 'solid-js/web'
import type { AccountSelection, AgentType, ModelOption, OutsideSession, Session } from '../types'
import { AGENT_DISPLAY_NAMES } from '../types'
import { agents } from '../store/agents'
import { clsx } from 'clsx'
import { Plus, ChevronRight, Loader2, Search, History, X, Sparkles } from 'lucide-solid'
import { registerDismissable } from '../lib/dismissable'
import { agentIcon, meetsVersionReq } from '../lib/agents'
import { agentRows } from '../lib/accounts'
import { formatDurationShort } from '../lib/format'
import * as ipc from '../lib/ipc'
import SvgIcon from './SvgIcon'
import { AccountDot } from './AccountDot'
import { AgentRowName } from './AgentRowName'
import { AgentInstallHint } from './AgentInstallHint'
import { ModelRow } from './ModelRow'
import { UpdateRequiredDialog } from './UpdateRequiredDialog'
import { ImportByIdPanel } from './ImportByIdPanel'

const MODEL_SEARCH_THRESHOLD = 10

type PaletteTab = 'new' | 'recent'

interface Props {
  disabled?: boolean
  defaultAgent?: AgentType
  taskId?: string
  taskName?: string | null
  /** The project of the task: its account for each harness is the one listed first. */
  projectId?: string
  /** `account` is the choice of the row picked; a harness without accounts has none. */
  onCreate: (agentType: AgentType, model?: string, account?: AccountSelection) => Promise<void>
  onReopen?: (sessionId: string) => Promise<void>
  /** Continue a session started outside Verun; without it those aren't offered. */
  onAdopt?: (session: OutsideSession) => Promise<void>
}

export const NewSessionMenu: Component<Props> = (props) => {
  const [open, setOpen] = createSignal(false)
  const [creating, setCreating] = createSignal(false)
  const [tab, setTab] = createSignal<PaletteTab>('new')
  const [hoveredAgent, setHoveredAgent] = createSignal<string | null>(null)
  const [recentSessions, setRecentSessions] = createSignal<Session[]>([])
  const [outsideSessions, setOutsideSessions] = createSignal<OutsideSession[]>([])
  const recentCount = () => recentSessions().length + outsideSessions().length
  const [reopeningId, setReopeningId] = createSignal<string | null>(null)
  const [modelQuery, setModelQuery] = createSignal('')
  const [recentQuery, setRecentQuery] = createSignal('')
  const [enterTick, setEnterTick] = createSignal(0)
  const [updateRequired, setUpdateRequired] = createSignal<{ model: ModelOption; hint: string } | null>(null)

  const installedAgents = () => {
    const list = agents.filter(a => a.installed)
    const def = props.defaultAgent ?? 'claude'
    return [...list].sort((a, b) => {
      if (a.id === def && b.id !== def) return -1
      if (b.id === def && a.id !== def) return 1
      return a.name.localeCompare(b.name)
    })
  }

  const uninstalledAgents = () =>
    agents.filter(a => !a.installed).sort((a, b) => a.name.localeCompare(b.name))

  const rows = createMemo(() => agentRows(installedAgents(), props.projectId))

  const openMenu = () => {
    setTab('new')
    setModelQuery('')
    setRecentQuery('')
    setHoveredAgent(rows()[0]?.key ?? uninstalledAgents()[0]?.id ?? null)
    setOpen(true)
    const tid = props.taskId
    if (tid && props.onReopen) {
      ipc
        .listClosedSessions(tid)
        .then(list => setRecentSessions(list))
        .catch(() => setRecentSessions([]))
    } else {
      setRecentSessions([])
    }
    if (tid && props.onAdopt) {
      ipc.listOutsideSessions(tid).then(setOutsideSessions).catch(() => setOutsideSessions([]))
    } else {
      setOutsideSessions([])
    }
  }

  const closeMenu = () => {
    setOpen(false)
    setHoveredAgent(null)
  }

  const handleReopen = async (session: Session) => {
    if (!props.onReopen) return
    setReopeningId(session.id)
    closeMenu()
    try {
      await props.onReopen(session.id)
    } finally {
      setReopeningId(null)
    }
  }

  const handleAdopt = async (session: OutsideSession) => {
    if (!props.onAdopt) return
    closeMenu()
    await props.onAdopt(session)
  }

  const sessionLabel = (session: Session) =>
    session.name || AGENT_DISPLAY_NAMES[session.agentType]

  const relativeTime = (session: Session) => {
    const end = session.closedAt ?? session.endedAt ?? session.startedAt
    return formatDurationShort(Date.now() - end)
  }

  createEffect(() => {
    if (!open()) return
    const unregister = registerDismissable(closeMenu)
    onCleanup(unregister)
  })

  const selectAgentRow = (key: string) => {
    if (hoveredAgent() !== key) setModelQuery('')
    setHoveredAgent(key)
  }

  const handleSelect = async (agentType: AgentType, model?: string, account?: AccountSelection) => {
    closeMenu()
    setCreating(true)
    try {
      await props.onCreate(agentType, model, account)
    } finally {
      setCreating(false)
    }
  }

  const filteredRecentSessions = createMemo(() => {
    const q = recentQuery().trim().toLowerCase()
    const list = recentSessions()
    if (!q) return list
    return list.filter(s =>
      sessionLabel(s).toLowerCase().includes(q) ||
      s.id.toLowerCase().includes(q) ||
      (s.resumeSessionId?.toLowerCase().includes(q) ?? false)
    )
  })

  const filteredOutsideSessions = createMemo(() => {
    const q = recentQuery().trim().toLowerCase()
    const list = outsideSessions()
    if (!q) return list
    return list.filter(o =>
      o.title.toLowerCase().includes(q) ||
      o.resumeId.toLowerCase().includes(q)
    )
  })

  const hoveredRow = () => {
    const key = hoveredAgent()
    return key ? rows().find(r => r.key === key) : undefined
  }
  const hoveredUninstalled = () => {
    const key = hoveredAgent()
    return key ? uninstalledAgents().find(a => a.id === key) : undefined
  }
  const hoveredAgentInfo = () => hoveredRow()?.agent
  const hoveredModels = () => hoveredAgentInfo()?.models ?? []
  const showModelSearch = () => hoveredModels().length > MODEL_SEARCH_THRESHOLD

  const filteredHoveredModels = createMemo(() => {
    const q = modelQuery().toLowerCase()
    const models = hoveredModels()
    if (!q) return models
    return models.filter(m =>
      m.label.toLowerCase().includes(q) || m.id.toLowerCase().includes(q)
    )
  })

  const handleModelClick = (model: ModelOption) => {
    const row = hoveredRow()!
    if (model.minVersion && !meetsVersionReq(row.agent.cliVersion, model.minVersion)) {
      const hint = row.agent.updateHint ?? row.agent.installHint ?? ''
      closeMenu()
      setUpdateRequired({ model, hint })
      return
    }
    handleSelect(row.agent.id, model.id, row.choice?.selection)
  }

  return (
    <>
      <button
        class="sticky left-0 z-20 h-8 w-8 shrink-0 flex items-center justify-center bg-surface-1 text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors disabled:opacity-40"
        onClick={openMenu}
        disabled={props.disabled || creating() || !!reopeningId()}
        title="New Session"
      >
        <Show when={creating() || !!reopeningId()} fallback={<Plus size={13} />}>
          <Loader2 size={13} class="animate-spin" />
        </Show>
      </button>

      <Show when={open()}>
        <Portal>
          <div
            data-new-session-palette
            class="fixed inset-0 z-60 bg-black/50 backdrop-blur-[2px] flex items-start justify-center pt-[14vh] px-4"
            onMouseDown={(e) => { if (e.target === e.currentTarget) closeMenu() }}
          >
            <section
              role="dialog"
              aria-modal="true"
              aria-label="New session"
              class="w-full max-w-[640px] max-h-[76vh] bg-surface-2 ring-1 ring-outline/12 rounded-xl shadow-2xl overflow-hidden flex flex-col"
            >
              <header class="flex items-center justify-between gap-2 px-3.5 py-2.5 border-b-1 border-b-solid border-b-outline/8 bg-surface-2 shrink-0">
                <div class="min-w-0 flex items-center gap-2 text-xs text-text-muted">
                  <Plus size={13} class="text-accent shrink-0" />
                  <span class="font-medium text-text-primary shrink-0">New session</span>
                  <Show when={props.taskName}>
                    <span class="text-text-dim shrink-0">/</span>
                    <span class="text-text-secondary truncate max-w-36" title={props.taskName ?? ''}>{props.taskName}</span>
                  </Show>
                  <div role="group" aria-label="Session source" class="flex items-center rounded-md bg-surface-1 ring-1 ring-outline/8 p-0.5 ml-1">
                    <button
                      type="button"
                      aria-pressed={tab() === 'new'}
                      onClick={() => setTab('new')}
                      class="h-5 px-2 flex items-center gap-1 rounded text-[11px] font-medium transition-colors"
                      classList={{ 'bg-surface-3 text-text-primary': tab() === 'new', 'text-text-muted hover:text-text-secondary': tab() !== 'new' }}
                    >
                      <Sparkles size={11} />New
                    </button>
                    <button
                      type="button"
                      aria-pressed={tab() === 'recent'}
                      onClick={() => { setTab('recent'); setRecentQuery('') }}
                      class="h-5 px-2 flex items-center gap-1 rounded text-[11px] font-medium transition-colors"
                      classList={{ 'bg-surface-3 text-text-primary': tab() === 'recent', 'text-text-muted hover:text-text-secondary': tab() !== 'recent' }}
                    >
                      <History size={11} />Recent
                      <Show when={recentCount() > 0}>
                        <span class="text-[10px] tabular-nums text-text-dim">{recentCount()}</span>
                      </Show>
                    </button>
                  </div>
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <kbd class="px-1.5 py-0.5 rounded bg-surface-1 ring-1 ring-outline/8 text-[10px] font-mono text-text-dim">Esc</kbd>
                  <button
                    type="button"
                    aria-label="Close new session"
                    class="p-1 rounded-md text-text-dim hover:text-text-primary hover:bg-surface-3 transition-colors"
                    onClick={closeMenu}
                  >
                    <X size={13} />
                  </button>
                </div>
              </header>

              <div class="flex-1 min-h-0 overflow-hidden bg-surface-1 flex flex-col">
                <Show when={tab() === 'new'}>
                  <Show
                    when={installedAgents().length > 0 || uninstalledAgents().length > 0}
                    fallback={<div class="px-4 py-8 text-center text-xs text-text-dim">No agents available</div>}
                  >
                    <div class="flex min-h-[260px] max-h-[56vh] overflow-hidden">
                      <div
                        data-new-session-menu
                        class="w-60 shrink-0 overflow-y-auto py-1.5 px-1.5 border-r-1 border-r-solid border-r-outline/8 flex flex-col gap-0.5"
                      >
                        <For each={rows()}>
                          {(row) => {
                            const hasModels = () => row.agent.models.length > 0
                            const isSelected = () => hoveredAgent() === row.key
                            const icon = () => agentIcon(row.agent.id)

                            return (
                              <button
                                type="button"
                                data-installed-agent
                                title={row.choice ? row.name : undefined}
                                class={clsx(
                                  'w-full text-left px-2.5 py-2 rounded-md text-xs flex items-center gap-2 transition-colors',
                                  isSelected()
                                    ? 'text-text-primary bg-surface-3'
                                    : 'text-text-secondary hover:text-text-primary hover:bg-surface-2'
                                )}
                                onMouseEnter={() => selectAgentRow(row.key)}
                                onClick={() => {
                                  if (!hasModels()) {
                                    handleSelect(row.agent.id, undefined, row.choice?.selection)
                                  } else {
                                    selectAgentRow(row.key)
                                  }
                                }}
                              >
                                <SvgIcon svg={icon()} size={13} />
                                <span class="flex-1 min-w-0">
                                  <AgentRowName row={row} class="font-medium" />
                                  <Show when={row.detail}>
                                    <span class="block truncate text-[10px] text-text-dim">{row.detail}</span>
                                  </Show>
                                </span>
                                <Show when={hasModels()}>
                                  <ChevronRight size={11} class="text-text-dim shrink-0" />
                                </Show>
                              </button>
                            )
                          }}
                        </For>
                        <Show when={uninstalledAgents().length > 0}>
                          <div class={clsx(rows().length > 0 && 'mt-1.5 pt-1.5 border-t-1 border-t-solid border-t-outline/8')}>
                            <div class="px-2.5 pb-1 text-[10px] font-medium uppercase tracking-wider text-text-dim">
                              Not installed
                            </div>
                            <For each={uninstalledAgents()}>
                              {(agent) => {
                                const isSelected = () => hoveredAgent() === agent.id
                                return (
                                  <button
                                    type="button"
                                    data-uninstalled-agent
                                    class={clsx(
                                      'w-full text-left px-2.5 py-1.5 rounded-md text-xs flex items-center gap-2 transition-colors',
                                      isSelected()
                                        ? 'text-text-secondary bg-surface-3'
                                        : 'text-text-dim hover:text-text-secondary hover:bg-surface-2',
                                    )}
                                    onMouseEnter={() => selectAgentRow(agent.id)}
                                    onClick={() => selectAgentRow(agent.id)}
                                  >
                                    <SvgIcon svg={agentIcon(agent.id)} size={13} class="opacity-50" />
                                    <span class="flex-1 min-w-0 truncate">{agent.name}</span>
                                  </button>
                                )
                              }}
                            </For>
                          </div>
                        </Show>
                      </div>

                      <div data-model-submenu class="flex-1 min-w-0 flex flex-col overflow-hidden py-1.5">
                        <Show
                          when={hoveredUninstalled()}
                          fallback={
                            <Show
                              when={hoveredAgentInfo() && hoveredAgentInfo()!.models.length > 0}
                              fallback={
                                <div class="flex-1 flex flex-col items-center justify-center px-6 text-center gap-2">
                                  <Show when={hoveredRow()}>
                                    {(row) => (
                                      <>
                                        <p class="text-xs text-text-secondary">
                                          <AgentRowName row={row()} class="font-medium text-text-primary" /> uses its default model.
                                        </p>
                                        <button
                                          type="button"
                                          class="btn-primary text-xs px-3 py-1.5"
                                          onClick={() => handleSelect(row().agent.id, undefined, row().choice?.selection)}
                                        >
                                          Start session
                                        </button>
                                      </>
                                    )}
                                  </Show>
                                </div>
                              }
                            >
                              <Show when={hoveredRow()?.choice ? hoveredRow() : undefined}>
                                {(row) => (
                                  <div
                                    data-submenu-header
                                    title={row().name}
                                    class="px-3 pb-1.5 mb-1 shrink-0 text-[11px] font-semibold text-text-primary border-b-1 border-b-solid border-b-outline/8"
                                  >
                                    <AgentRowName row={row()} />
                                  </div>
                                )}
                              </Show>
                              <Show when={showModelSearch()}>
                                <div class="px-2.5 pb-1.5 shrink-0">
                                  <div class="flex items-center gap-1.5 px-2.5 py-1.5 rounded-md bg-surface-0 ring-1 ring-outline/8 focus-within:ring-accent/50">
                                    <Search size={11} class="text-text-dim shrink-0" />
                                    <input
                                      type="text"
                                      class="bg-transparent text-xs text-text-primary outline-none w-full placeholder:text-text-dim"
                                      placeholder="Search models…"
                                      value={modelQuery()}
                                      onInput={(e) => setModelQuery(e.currentTarget.value)}
                                    />
                                  </div>
                                </div>
                              </Show>
                              <div class="flex-1 overflow-y-auto px-1">
                                <For each={filteredHoveredModels()}>
                                  {(model) => (
                                    <ModelRow
                                      model={model}
                                      locked={!meetsVersionReq(hoveredAgentInfo()?.cliVersion, model.minVersion)}
                                      onClick={() => handleModelClick(model)}
                                    />
                                  )}
                                </For>
                                <Show when={modelQuery() && filteredHoveredModels().length === 0}>
                                  <div class="px-3 py-2 text-xs text-text-dim">No matches</div>
                                </Show>
                              </div>
                            </Show>
                          }
                        >
                          {(agent) => <AgentInstallHint agent={agent()} variant="panel" />}
                        </Show>
                      </div>
                    </div>
                  </Show>
                </Show>

                <Show when={tab() === 'recent'}>
                  <div class="flex flex-col max-h-[56vh] overflow-hidden">
                    <div class="p-3 pb-2 shrink-0">
                      <div class="flex items-center gap-2 px-2.5 py-1.5 rounded-lg bg-surface-0 ring-1 ring-outline/8 focus-within:ring-accent/50">
                        <Search size={12} class="text-text-dim shrink-0" />
                        <input
                          type="text"
                          aria-label="Search recent sessions or paste ID"
                          class="bg-transparent text-xs text-text-primary outline-none w-full placeholder:text-text-dim"
                          placeholder="Search sessions or paste any ID to open / import…"
                          value={recentQuery()}
                          onInput={(e) => setRecentQuery(e.currentTarget.value)}
                          onKeyDown={(e) => {
                            if (e.key === 'Escape' && recentQuery()) {
                              e.stopPropagation()
                              setRecentQuery('')
                            } else if (e.key === 'Enter' && !e.isComposing && recentQuery().trim()) {
                              e.preventDefault()
                              setEnterTick(t => t + 1)
                            }
                          }}
                          ref={(el) => queueMicrotask(() => el.focus())}
                        />
                        <Show when={recentQuery()}>
                          <button
                            type="button"
                            aria-label="Clear session search"
                            class="text-text-dim hover:text-text-secondary shrink-0"
                            onClick={() => setRecentQuery('')}
                          >
                            <X size={12} />
                          </button>
                        </Show>
                      </div>
                    </div>
                    <div class="flex-1 overflow-y-auto px-2 pb-2">
                      <For each={filteredRecentSessions()}>
                        {(session) => (
                          <button
                            type="button"
                            class="w-full text-left px-3 py-2 rounded-md text-xs flex items-center gap-2 transition-colors text-text-secondary hover:text-text-primary hover:bg-surface-2"
                            onClick={() => handleReopen(session)}
                            title="Reopen session"
                          >
                            <SvgIcon svg={agentIcon(session.agentType)} size={13} />
                            <AccountDot accountId={session.accountId} />
                            <span class="flex-1 truncate">{sessionLabel(session)}</span>
                            <span class="text-[10px] font-mono text-text-dim hidden sm:inline shrink-0">{(session.resumeSessionId ?? session.id).slice(0, 8)}</span>
                            <span class="text-[10px] text-text-dim shrink-0">{relativeTime(session)}</span>
                          </button>
                        )}
                      </For>
                      <Show when={filteredOutsideSessions().length > 0}>
                        <div
                          class="px-3 pt-2 pb-1 text-[10px] font-medium uppercase tracking-wider text-text-dim"
                          classList={{ 'mt-1.5 border-t-1 border-t-solid border-t-outline/8': filteredRecentSessions().length > 0 }}
                        >
                          Started outside Verun
                        </div>
                        <For each={filteredOutsideSessions()}>
                          {(session) => (
                            <button
                              type="button"
                              class="w-full text-left px-3 py-2 rounded-md text-xs flex items-center gap-2 transition-colors text-text-secondary hover:text-text-primary hover:bg-surface-2"
                              onClick={() => handleAdopt(session)}
                              title="Continue this session in Verun"
                            >
                              <SvgIcon svg={agentIcon(session.agentType)} size={13} />
                              <AccountDot accountId={session.accountId} />
                              <span class="flex-1 truncate">{session.title}</span>
                              <span class="text-[10px] font-mono text-text-dim hidden sm:inline shrink-0">{session.resumeId.slice(0, 8)}</span>
                              <span class="text-[10px] text-text-dim shrink-0">{formatDurationShort(Date.now() - session.updatedAt)}</span>
                            </button>
                          )}
                        </For>
                      </Show>
                      <Show when={!recentQuery().trim() && recentCount() === 0}>
                        <div class="px-3 py-6 text-center text-xs text-text-dim">
                          No recent sessions yet. Paste any Verun task/session ID or external agent session ID above to open or import it.
                        </div>
                      </Show>
                      <Show when={recentQuery().trim() && filteredRecentSessions().length === 0 && filteredOutsideSessions().length === 0}>
                        <div class="px-3 pt-2 pb-1 text-[11px] text-text-dim">No matches</div>
                      </Show>
                      <Show when={props.taskId && props.projectId}>
                        <ImportByIdPanel
                          projectId={props.projectId!}
                          targetTaskId={props.taskId}
                          defaultAgent={props.defaultAgent}
                          externalQuery={recentQuery()}
                          hasLocalMatches={filteredRecentSessions().length > 0 || filteredOutsideSessions().length > 0}
                          skipVerunSessionIds={filteredRecentSessions().map(s => s.id)}
                          skipOutsideResumeIds={filteredOutsideSessions().map(o => o.resumeId)}
                          enterTick={enterTick()}
                          onDone={closeMenu}
                        />
                      </Show>
                    </div>
                  </div>
                </Show>
              </div>
            </section>
          </div>
        </Portal>
      </Show>

      <UpdateRequiredDialog
        open={!!updateRequired()}
        modelName={updateRequired()?.model.label ?? ''}
        minVersion={updateRequired()?.model.minVersion ?? ''}
        updateHint={updateRequired()?.hint ?? ''}
        onClose={() => setUpdateRequired(null)}
      />
    </>
  )
}
