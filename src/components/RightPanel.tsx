import { Component, For, Show, createSignal, createMemo } from 'solid-js'
import { clsx } from 'clsx'
import { ChevronDown, ChevronRight, Loader2, AlertCircle, Files, Search, GitBranch, PlayCircle } from 'lucide-solid'
import { CodeChanges } from './CodeChanges'
import { FilesPanel } from './FilesPanel'
import { GlobalSearchPanel } from './GlobalSearchPanel'
import { ProblemsPanel } from './ProblemsPanel'
import { ActionsPanel } from './ActionsPanel'
import { rightPanelTab, setRightPanelTab, type RightPanelTab } from '../store/ui'
import { problemCountForTask, isProblemsLoading } from '../store/problems'
import { problemsHeight, setProblemsHeight, setProblemsHeightAndPersist } from '../store/ui'
import { taskById } from '../store/tasks'
import { taskGit } from '../store/git'

interface Props {
  taskId: string
}

interface TabDef {
  id: RightPanelTab
  label: string
  icon: typeof Files
}

const BASE_TABS: TabDef[] = [
  { id: 'files', label: 'Files', icon: Files },
  { id: 'search', label: 'Search', icon: Search },
  { id: 'changes', label: 'Source Control', icon: GitBranch },
]

export const RightPanel: Component<Props> = (props) => {
  const [problemsOpen, setProblemsOpen] = createSignal(
    localStorage.getItem('verun:problemsOpen') === 'true'
  )
  const toggleProblems = () => {
    const next = !problemsOpen()
    setProblemsOpen(next)
    localStorage.setItem('verun:problemsOpen', String(next))
  }

  const counts = () => problemCountForTask(props.taskId)

  const isGit = () => taskById(props.taskId)?.isGit !== false
  const activeTab = () => !isGit() && ['changes', 'actions'].includes(rightPanelTab()) ? 'files' : rightPanelTab()
  const tabs = createMemo<TabDef[]>(() => {
    const list = BASE_TABS.filter(tab => isGit() || tab.id !== 'changes')
    if (isGit() && taskGit(props.taskId).github) {
      list.push({ id: 'actions', label: 'Actions', icon: PlayCircle })
    }
    return list
  })

  return (
    <div class="flex flex-col h-full bg-surface-1">
      {/* Tab bar — icon-only (Cursor/VS Code style) */}
      <div class="flex items-center gap-0.5 px-2 pt-10 pb-1.5 bg-surface-1 shrink-0 drag-region" data-tauri-drag-region>
        <For each={tabs()}>
          {tab => (
            <button
              class={clsx(
                'h-7 w-7 flex items-center justify-center rounded-md transition-colors no-drag',
                activeTab() === tab.id
                  ? 'bg-surface-3 text-text-secondary'
                  : 'text-text-dim hover:text-text-muted hover:bg-surface-2'
              )}
              onClick={() => setRightPanelTab(tab.id)}
              title={tab.label}
            >
              {(() => { const I = tab.icon; return <I size={15} /> })()}
            </button>
          )}
        </For>
      </div>

      {/* Content */}
      <div class="flex-1 min-h-0 overflow-hidden">
        <Show when={activeTab() === 'changes'}>
          <CodeChanges taskId={props.taskId} />
        </Show>
        <Show when={activeTab() === 'files'}>
          <FilesPanel taskId={props.taskId} />
        </Show>
        <Show when={activeTab() === 'search'}>
          <GlobalSearchPanel taskId={props.taskId} />
        </Show>
        <Show when={activeTab() === 'actions' && !!taskGit(props.taskId).github}>
          <ActionsPanel taskId={props.taskId} />
        </Show>
      </div>

      {/* Resize handle — always visible as a thin border, draggable when open */}
      <div
        class={`h-px bg-outline/8 shrink-0 ${problemsOpen() ? 'cursor-row-resize hover:bg-accent/50' : ''}`}
        onMouseDown={problemsOpen() ? (e: MouseEvent) => {
          e.preventDefault()
          const startY = e.clientY
          const startH = problemsHeight()
          const onMove = (ev: MouseEvent) => {
            const delta = startY - ev.clientY
            setProblemsHeight(Math.max(60, Math.min(400, startH + delta)))
          }
          const onUp = () => {
            document.removeEventListener('mousemove', onMove)
            document.removeEventListener('mouseup', onUp)
            setProblemsHeightAndPersist(problemsHeight())
          }
          document.addEventListener('mousemove', onMove)
          document.addEventListener('mouseup', onUp)
        } : undefined}
      />

      {/* Problems — collapsible bottom section (matches Branch Commits bar) */}
      <div class="shrink-0">
        <button
          class="w-full h-8 flex items-center gap-1.5 px-3 text-xs hover:bg-surface-2 transition-colors"
          onClick={toggleProblems}
        >
          {problemsOpen()
            ? <ChevronDown size={12} class="text-text-dim shrink-0" />
            : <ChevronRight size={12} class="text-text-dim shrink-0" />}
          <Show when={isProblemsLoading(props.taskId)} fallback={
            <AlertCircle size={12} class="text-text-dim shrink-0" />
          }>
            <Loader2 size={12} class="animate-spin text-text-dim shrink-0" />
          </Show>
          <span class="font-medium text-text-secondary">Problems</span>
          <Show when={!isProblemsLoading(props.taskId) && (counts().errors > 0 || counts().warnings > 0)}>
            <span class="px-1.5 py-0.5 rounded bg-surface-3 text-text-dim text-[10px] leading-none">
              {counts().errors + counts().warnings}
            </span>
          </Show>
        </button>
        <Show when={problemsOpen()}>
          <div
            style={{ height: `${problemsHeight()}px` }}
            class="overflow-hidden"
          >
            <ProblemsPanel taskId={props.taskId} />
          </div>
        </Show>
      </div>
    </div>
  )
}
