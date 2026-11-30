import { Component, For, Show, createSignal, createEffect, createMemo, onCleanup } from 'solid-js'
import { Portal } from 'solid-js/web'
import type { AccountSelection, AgentType, ModelOption, OutsideSession, Session } from '../types'
import { AGENT_DISPLAY_NAMES } from '../types'
import { agents } from '../store/agents'
import { clsx } from 'clsx'
import { Plus, ChevronRight, Loader2, Search, History, X } from 'lucide-solid'
import { registerDismissable } from '../lib/dismissable'
import { clampToViewport } from '../lib/clampToViewport'
import { agentIcon, meetsVersionReq } from '../lib/agents'
import { agentRows } from '../lib/accounts'
import { formatDurationShort } from '../lib/format'
import * as ipc from '../lib/ipc'
import SvgIcon from './SvgIcon'
import { AccountDot } from './AccountDot'
import { AgentRowName } from './AgentRowName'
import { ModelRow } from './ModelRow'
import { UpdateRequiredDialog } from './UpdateRequiredDialog'

const MODEL_SEARCH_THRESHOLD = 10

interface Props {
  disabled?: boolean
  defaultAgent?: AgentType
  taskId?: string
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
  const [menuRect, setMenuRect] = createSignal<{ left: number; top: number } | null>(null)
  // The row the pointer is on: an `AgentRow.key`, or `__recent__`.
  const [hoveredAgent, setHoveredAgent] = createSignal<string | null>(null)
  const [submenuRect, setSubmenuRect] = createSignal<{ left: number; top: number } | null>(null)
  const [recentSessions, setRecentSessions] = createSignal<Session[]>([])
  const [outsideSessions, setOutsideSessions] = createSignal<OutsideSession[]>([])
  const hasRecent = () => recentSessions().length > 0 || outsideSessions().length > 0
  const [reopeningId, setReopeningId] = createSignal<string | null>(null)
  let buttonRef: HTMLButtonElement | undefined

  const installedAgents = () => {
    const list = agents.filter(a => a.installed)
    const def = props.defaultAgent ?? 'claude'
    return [...list].sort((a, b) => {
      if (a.id === def && b.id !== def) return -1
      if (b.id === def && a.id !== def) return 1
      return a.name.localeCompare(b.name)
    })
  }

  // A harness with accounts is a row for each, with its own models. Those rows
  // are longer (`Claude Code · Acme`), so the menu grows to fit them, up to a point.
  const rows = createMemo(() => agentRows(installedAgents(), props.projectId))
  const hasAccounts = () => rows().some(r => r.choice)

  const openMenu = () => {
    if (buttonRef) {
      const r = buttonRef.getBoundingClientRect()
      setMenuRect({ left: r.left, top: r.bottom + 4 })
    }
    setHoveredAgent(null)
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

  const handleAgentHover = (key: string, rowEl: HTMLButtonElement | null) => {
    if (hoveredAgent() !== key) {
      setModelQuery('')
      setRecentQuery('')
    }
    setHoveredAgent(key)
    if (rowEl) {
      const r = rowEl.getBoundingClientRect()
      setSubmenuRect({ left: r.right - 4, top: r.top - 4 })
    }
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

  const [modelQuery, setModelQuery] = createSignal('')
  const [recentQuery, setRecentQuery] = createSignal('')
  const [updateModel, setUpdateModel] = createSignal<ModelOption | null>(null)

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

  const clampMenuEl = (el: HTMLDivElement) => {
    requestAnimationFrame(() => {
      const rect = el.getBoundingClientRect()
      const next = clampToViewport(
        { x: rect.left, y: rect.top },
        rect,
        { width: window.innerWidth, height: window.innerHeight },
      )
      el.style.left = `${next.x}px`
      el.style.top = `${next.y}px`
    })
  }

  const hoveredRow = () => {
    const key = hoveredAgent()
    return key ? rows().find(r => r.key === key) : undefined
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
      closeMenu()
      setUpdateModel(model)
      return
    }
    handleSelect(row.agent.id, model.id, row.choice?.selection)
  }

  return (
    <>
      <button
        ref={buttonRef}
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
            class="fixed inset-0 z-[100]"
            onMouseDown={(e) => e.preventDefault()}
            onClick={closeMenu}
            onContextMenu={(e) => { e.preventDefault(); closeMenu() }}
          />

          <div
            data-new-session-menu
            class="fixed z-[101] bg-surface-2 ring-1 ring-outline/8 rounded-md shadow-xl py-1"
            classList={{ 'w-52': !hasAccounts(), 'min-w-52 w-max max-w-80': hasAccounts() }}
            style={{
              left: `${menuRect()?.left ?? 0}px`,
              top: `${menuRect()?.top ?? 0}px`,
            }}
            onMouseDown={(e) => e.preventDefault()}
          >
            <Show when={hasRecent()}>
              {(() => {
                let recentRowRef: HTMLButtonElement | undefined
                const isHovered = () => hoveredAgent() === '__recent__'
                return (
                  <>
                    <button
                      ref={recentRowRef}
                      class={clsx(
                        'w-full text-left px-3 py-2 text-xs flex items-center gap-2 transition-colors',
                        isHovered()
                          ? 'text-text-primary bg-surface-3'
                          : 'text-text-secondary hover:text-text-primary hover:bg-surface-3'
                      )}
                      onMouseEnter={() => handleAgentHover('__recent__', recentRowRef ?? null)}
                    >
                      <History size={13} class="text-text-dim" />
                      <span class="flex-1 font-medium">Recent</span>
                      <ChevronRight size={11} class="text-text-dim shrink-0" />
                    </button>
                    <div class="my-1 h-px bg-outline/8" />
                  </>
                )
              })()}
            </Show>
            <Show
              when={installedAgents().length > 0}
              fallback={
                <div class="px-3 py-2 text-xs text-text-dim">No agents installed</div>
              }
            >
              <For each={rows()}>
                {(row) => {
                  let rowRef: HTMLButtonElement | undefined
                  const hasModels = () => row.agent.models.length > 0
                  const isHovered = () => hoveredAgent() === row.key
                  const icon = () => agentIcon(row.agent.id)

                  return (
                    <button
                      ref={rowRef}
                      title={row.choice ? row.name : undefined}
                      class={clsx(
                        'w-full text-left px-3 py-2 text-xs flex items-center gap-2 transition-colors',
                        isHovered()
                          ? 'text-text-primary bg-surface-3'
                          : 'text-text-secondary hover:text-text-primary hover:bg-surface-3'
                      )}
                      onMouseEnter={() => handleAgentHover(row.key, rowRef ?? null)}
                      onClick={() => {
                        if (!hasModels()) {
                          handleSelect(row.agent.id, undefined, row.choice?.selection)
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
            </Show>
          </div>

          <Show when={hoveredAgent() === '__recent__' && hasRecent()}>
            <div
              ref={clampMenuEl}
              class="fixed z-[102] bg-surface-2 ring-1 ring-outline/8 rounded-md shadow-xl py-1 w-64 max-h-80 flex flex-col"
              style={{
                left: `${submenuRect()?.left ?? 0}px`,
                top: `${submenuRect()?.top ?? 0}px`,
              }}
              onMouseDown={(e) => e.preventDefault()}
            >
              <div class="px-2 py-1 shrink-0">
                <div class="flex items-center gap-1.5 px-2 py-1 rounded bg-surface-1 ring-1 ring-outline/8 focus-within:ring-accent/50">
                  <Search size={10} class="text-text-dim shrink-0" />
                  <input
                    type="text"
                    aria-label="Search recent sessions"
                    class="bg-transparent text-[11px] text-text-primary outline-none w-full placeholder:text-text-dim"
                    placeholder="Search sessions or ID…"
                    value={recentQuery()}
                    onMouseDown={(e) => e.stopPropagation()}
                    onInput={(e) => setRecentQuery(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape' && recentQuery()) {
                        e.stopPropagation()
                        setRecentQuery('')
                      }
                    }}
                    ref={(el) => setTimeout(() => el.focus(), 0)}
                  />
                  <Show when={recentQuery()}>
                    <button
                      type="button"
                      aria-label="Clear session search"
                      class="text-text-dim hover:text-text-secondary shrink-0"
                      onMouseDown={(e) => e.stopPropagation()}
                      onClick={() => setRecentQuery('')}
                    >
                      <X size={10} />
                    </button>
                  </Show>
                </div>
              </div>
              <div class="overflow-y-auto">
                <For each={filteredRecentSessions()}>
                  {(session) => (
                    <button
                      class="w-full text-left px-3 py-2 text-xs flex items-center gap-2 transition-colors text-text-secondary hover:text-text-primary hover:bg-surface-3"
                      onClick={() => handleReopen(session)}
                      title="Reopen session"
                    >
                      <SvgIcon svg={agentIcon(session.agentType)} size={13} />
                      <AccountDot accountId={session.accountId} />
                      <span class="flex-1 truncate">{sessionLabel(session)}</span>
                      <span class="text-[10px] text-text-dim shrink-0">{relativeTime(session)}</span>
                    </button>
                  )}
                </For>
                <Show when={filteredOutsideSessions().length > 0}>
                  <div
                    class="px-3 pt-2 pb-1 text-[10px] font-medium text-text-dim"
                    classList={{ 'mt-1 border-t-1 border-t-solid border-t-outline/8': filteredRecentSessions().length > 0 }}
                  >
                    Started outside Verun
                  </div>
                  <For each={filteredOutsideSessions()}>
                    {(session) => (
                      <button
                        class="w-full text-left px-3 py-2 text-xs flex items-center gap-2 transition-colors text-text-secondary hover:text-text-primary hover:bg-surface-3"
                        onClick={() => handleAdopt(session)}
                        title="Continue this session in Verun"
                      >
                        <SvgIcon svg={agentIcon(session.agentType)} size={13} />
                        <AccountDot accountId={session.accountId} />
                        <span class="flex-1 truncate">{session.title}</span>
                        <span class="text-[10px] text-text-dim shrink-0">{formatDurationShort(Date.now() - session.updatedAt)}</span>
                      </button>
                    )}
                  </For>
                </Show>
                <Show when={recentQuery().trim() && filteredRecentSessions().length === 0 && filteredOutsideSessions().length === 0}>
                  <div class="px-3 py-2 text-[11px] text-text-dim">No matches</div>
                </Show>
              </div>
            </div>
          </Show>

          <Show when={hoveredAgentInfo() && hoveredAgentInfo()!.models.length > 0}>
            <div
              ref={clampMenuEl}
              data-model-submenu
              class="fixed z-[102] bg-surface-2 ring-1 ring-outline/8 rounded-md shadow-xl py-1 max-h-80 flex flex-col"
              // The header names the account, so the models of an account grow to fit it (up
              // to a point), as the menu does; those of a harness without accounts keep w-44.
              classList={{ 'w-44': !hoveredRow()?.choice, 'min-w-44 w-max max-w-80': !!hoveredRow()?.choice }}
              style={{
                left: `${submenuRect()?.left ?? 0}px`,
                top: `${submenuRect()?.top ?? 0}px`,
              }}
              onMouseDown={(e) => e.preventDefault()}
              onMouseEnter={() => {}}
            >
              {/* The rows of a harness's accounts open the same models, and the pointer crosses
                  them on its way here: this says which account the session will start on. */}
              <Show when={hoveredRow()?.choice ? hoveredRow() : undefined}>
                {(row) => (
                  <div
                    data-submenu-header
                    title={row().name}
                    class="px-3 py-1.5 mb-1 shrink-0 text-[11px] font-semibold text-text-primary border-b-1 border-b-solid border-b-outline/8"
                  >
                    <AgentRowName row={row()} />
                  </div>
                )}
              </Show>
              <Show when={showModelSearch()}>
                <div class="px-2 py-1 shrink-0">
                  <div class="flex items-center gap-1.5 px-2 py-1 rounded bg-surface-1 ring-1 ring-outline/6">
                    <Search size={10} class="text-text-dim shrink-0" />
                    <input
                      type="text"
                      class="bg-transparent text-[11px] text-text-secondary outline-none w-full placeholder:text-text-dim"
                      placeholder="Search models..."
                      value={modelQuery()}
                      onMouseDown={(e) => e.stopPropagation()}
                      onInput={(e) => setModelQuery(e.currentTarget.value)}
                      ref={(el) => setTimeout(() => el.focus(), 0)}
                    />
                  </div>
                </div>
              </Show>
              <div class="overflow-y-auto">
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
                  <div class="px-3 py-2 text-[11px] text-text-dim">No matches</div>
                </Show>
              </div>
            </div>
          </Show>
        </Portal>
      </Show>

      <UpdateRequiredDialog
        open={!!updateModel()}
        modelName={updateModel()?.label ?? ''}
        minVersion={updateModel()?.minVersion ?? ''}
        updateHint={hoveredAgentInfo()?.updateHint ?? hoveredAgentInfo()?.installHint ?? ''}
        onClose={() => setUpdateModel(null)}
      />
    </>
  )
}
