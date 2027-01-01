import { Component, Show, Suspense, createMemo, createSignal, lazy } from 'solid-js'
import { clsx } from 'clsx'
import { Columns2, Maximize2, Minimize2 } from 'lucide-solid'
import { renderMarkdown, handleMarkdownLinkClick, getWorktreePath } from '../lib/markdown'
import { openFile } from '../store/editorView'
import { markdownCommentsForDoc } from '../store/markdownComments'
import { editPlan, planChangesFrom, planDocKey, planNote, planReview, setPlanNote } from '../store/planReview'

const MarkdownEditor = lazy(() => import('./MarkdownEditor').then(m => ({ default: m.MarkdownEditor })))
const PlanChanges = lazy(() => import('./PlanChanges').then(m => ({ default: m.PlanChanges })))

const PLAN_EXPANDED_KEY = 'verun:planExpanded'
const [expanded, setExpandedSignal] = createSignal(localStorage.getItem(PLAN_EXPANDED_KEY) !== 'false')
function setExpanded(v: boolean) {
  setExpandedSignal(v)
  localStorage.setItem(PLAN_EXPANDED_KEY, String(v))
}

interface Props {
  taskId: string
  sessionId: string
  plan: string
  filePath: string | null
  streaming: boolean
  pending: boolean
  /** Approves the plan, or sends the note and comments back if there are any. */
  onSubmit: () => void
}

/** A session's plan: read it, edit it, comment on it, then approve it or ask for changes. */
export const PlanReview: Component<Props> = (props) => {
  const [showChanges, setShowChanges] = createSignal(false)
  // Without one the plan is still being written, or its file could not be read.
  const review = () => props.streaming ? undefined : planReview(props.sessionId)
  const before = () => {
    const r = review()
    return r && planChangesFrom(r)
  }
  const changesShown = () => showChanges() && before() !== undefined
  const note = () => planNote(props.sessionId)
  const comments = () => markdownCommentsForDoc(props.taskId, planDocKey(props.sessionId)).length
  const asksForChanges = () => !!note().trim() || comments() > 0
  const blocked = () => props.pending || props.streaming
  const label = () => {
    if (props.streaming) return 'Streaming...'
    if (props.pending) return 'Working...'
    if (!asksForChanges()) return 'Approve'
    return comments() > 0 ? `Send ${comments()} comment${comments() === 1 ? '' : 's'}` : 'Send'
  }

  const relativePath = () => {
    const root = getWorktreePath(props.taskId)?.replace(/\/?$/, '/')
    return root && root !== '/' && props.filePath?.startsWith(root) ? props.filePath.slice(root.length) : null
  }

  const html = createMemo(() => renderMarkdown(review()?.edited ?? props.plan, {
    worktreePath: getWorktreePath(props.taskId),
    cache: !props.streaming,
  }))
  const Rendered = () => (
    <div class="h-full overflow-auto px-6 py-4 select-text cursor-text min-w-0">
      <div
        class="prose-verun text-sm text-text-secondary leading-relaxed break-words [overflow-wrap:anywhere] min-w-0 max-w-full"
        onClick={(e) => handleMarkdownLinkClick(e, props.taskId)}
        innerHTML={html()}
      />
    </div>
  )

  return (
    <>
      <div
        class="absolute inset-0 bg-black/60 z-40"
        style={{
          opacity: expanded() ? 1 : 0,
          'pointer-events': expanded() ? 'auto' : 'none',
          transition: 'opacity 150ms cubic-bezier(0.4, 0, 0.2, 1)',
        }}
      />
      <div
        class="bg-surface-0 flex flex-col overflow-hidden absolute bottom-0 z-50"
        style={{
          left: expanded() ? '0' : '16px',
          right: expanded() ? '0' : '16px',
          height: expanded() ? '100%' : '50vh',
          'max-height': '100%',
          'border-radius': expanded() ? '0' : '12px 12px 0 0',
          'box-shadow': expanded() ? 'none' : 'inset 0 0 0 1px rgb(var(--outline-rgb) / 0.08)',
          transition: ['left', 'right', 'height', 'border-radius', 'box-shadow']
            .map(p => `${p} 150ms cubic-bezier(0.4, 0, 0.2, 1)`).join(', '),
        }}
      >
        <div class="flex items-center justify-between gap-2 px-4 py-3 border-b-1 border-b-solid border-b-border shrink-0">
          <div class="flex items-center gap-2 min-w-0">
            <span class="text-sm font-medium text-text-primary shrink-0">Plan Review</span>
            <Show
              when={relativePath()}
              fallback={<span class="text-[10px] text-text-dim font-mono truncate max-w-60">{props.filePath}</span>}
            >
              {(path) => (
                <button
                  class="text-[10px] text-text-dim font-mono truncate max-w-60 hover:text-text-secondary"
                  onClick={() => openFile(props.taskId, path(), path().split('/').pop() ?? path())}
                >
                  {path()}
                </button>
              )}
            </Show>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <Show when={before() !== undefined}>
              <button
                class={clsx(
                  'flex items-center gap-1.5 px-2 py-1 rounded-md text-[11px] transition-colors',
                  changesShown() ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-secondary hover:bg-surface-2',
                )}
                aria-pressed={changesShown()}
                title={review()?.previous !== undefined ? 'Compare with the plan you sent back' : 'Compare with the plan as you got it'}
                onClick={() => setShowChanges(v => !v)}
              >
                <Columns2 size={12} />
                Changes
              </button>
            </Show>
            <button
              class="p-1.5 rounded-md text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
              onClick={() => setExpanded(!expanded())}
              title={expanded() ? 'Collapse' : 'Expand'}
            >
              {expanded() ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
            </button>
          </div>
        </div>

        <div class="flex-1 min-h-0 min-w-0 overflow-hidden">
          <Show when={review()} fallback={<Rendered />}>
            {(r) => (
              <Suspense fallback={<Rendered />}>
                <Show
                  when={changesShown()}
                  fallback={
                    <MarkdownEditor
                      taskId={props.taskId}
                      docKey={planDocKey(props.sessionId)}
                      displayPath="the plan"
                      content={r().edited}
                      compact
                      showSendButton={false}
                      onChange={(markdown) => editPlan(props.sessionId, markdown)}
                    />
                  }
                >
                  <PlanChanges before={before() ?? ''} after={r().edited} />
                </Show>
              </Suspense>
            )}
          </Show>
        </div>

        <div class="flex items-center gap-3 px-4 py-3 border-t-1 border-t-solid border-t-border shrink-0 min-w-0">
          <input
            class="flex-1 min-w-0 bg-surface-1 border border-border rounded-lg px-3 py-2 text-sm text-text-primary outline-none placeholder-text-dim focus:border-border-active transition-colors disabled:opacity-60"
            placeholder={props.streaming ? 'Plan is still streaming...' : 'Request changes...'}
            value={note()}
            onInput={(e) => setPlanNote(props.sessionId, e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.isComposing || e.keyCode === 229) return
              if (e.key === 'Enter' && !e.shiftKey && !blocked()) {
                e.preventDefault()
                props.onSubmit()
              }
            }}
            disabled={blocked()}
          />
          <button
            class={clsx(
              'px-4 py-2 rounded-lg text-sm font-medium transition-colors shrink-0',
              blocked() && 'opacity-60 cursor-not-allowed',
              asksForChanges()
                ? 'bg-amber-500/15 text-amber-400 hover:bg-amber-500/25'
                : 'bg-status-running/15 text-status-running hover:bg-status-running/25',
            )}
            disabled={blocked()}
            onClick={() => props.onSubmit()}
          >
            {label()} <span class="text-text-dim ml-1">(Enter)</span>
          </button>
        </div>
      </div>
    </>
  )
}
