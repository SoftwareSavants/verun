import { isExternalFile } from '../lib/editorFilePath'
import { Component, Switch, Match, Show, For, Suspense, lazy, createSignal, createEffect, createMemo, on } from 'solid-js'
import { convertFileSrc } from '@tauri-apps/api/core'
import { renderMarkdown, handleMarkdownLinkClick, getWorktreePath } from '../lib/markdown'
import { Image, Film, Music, Eye, Pencil, Code2, Loader2, AlertCircle } from 'lucide-solid'
const CodeEditor = lazy(() => import('./CodeEditor').then(m => ({ default: m.CodeEditor })))
const MarkdownEditor = lazy(() => import('./MarkdownEditor').then(m => ({ default: m.MarkdownEditor })))
const DiffEditor = lazy(() => import('./DiffEditor').then(m => ({ default: m.DiffEditor })))
import { BreadcrumbBar } from './BreadcrumbBar'
import { getPreviewType } from '../lib/fileTypes'
import * as ipc from '../lib/ipc'
import { getCachedContent, getCachedOriginal, setCachedContent, isDiffKey, pathFromDiffKey } from '../store/files'
import { createPreviewContent } from './previewContent'
import { saveEditorFile } from '../store/fileSync'
import { openTabs, pendingGoToLine, setTabDirty } from '../store/editorView'

interface Props {
  taskId: string
  relativePath: string
}

// ── FileViewer — routes to the correct sub-viewer by file type ─────────

export const FileViewer: Component<Props> = (props) => {
  // Diff tabs use a synthetic key — look up the tab to recover source/path.
  const diffTab = () => {
    if (!isDiffKey(props.relativePath)) return null
    return openTabs(props.taskId).find(t => t.relativePath === props.relativePath) ?? null
  }

  // If mainView holds a stale diff key whose tab no longer exists, fall back
  // to the real file path so viewers don't try to read the synthetic key.
  const resolvedPath = () => {
    if (!isDiffKey(props.relativePath) || diffTab()) return props.relativePath
    return pathFromDiffKey(props.relativePath) ?? props.relativePath
  }

  const type = () => getPreviewType(resolvedPath())

  return (
    <Show when={!diffTab()} fallback={
      <Suspense>
        <DiffEditor
          taskId={props.taskId}
          source={diffTab()!.diffSource!}
          relativePath={diffTab()!.diffPath!}
        />
      </Suspense>
    }>
    <Switch fallback={
      <div class="flex flex-col h-full min-h-0">
        <div class="flex items-center px-3 py-1 shrink-0">
          <BreadcrumbBar taskId={props.taskId} currentPath={resolvedPath()} />
        </div>
        <div class="flex-1 min-h-0 overflow-hidden">
          <Suspense>
            <CodeEditor taskId={props.taskId} relativePath={resolvedPath()} />
          </Suspense>
        </div>
      </div>
    }>
      <Match when={isExternalFile(resolvedPath()) && !['image', 'video', 'audio', 'pdf'].includes(type())}>
        <div class="flex flex-col h-full min-h-0">
          <div class="text-xs text-text-muted px-3 py-2 truncate" title={resolvedPath()}>{resolvedPath()} · Read-only</div>
          <div class="flex-1 min-h-0">
            <Suspense>
              <CodeEditor taskId={props.taskId} relativePath={resolvedPath()} />
            </Suspense>
          </div>
        </div>
      </Match>
      <Match when={type() === 'image'}>
        <ImageViewer taskId={props.taskId} relativePath={resolvedPath()} />
      </Match>
      <Match when={type() === 'video'}>
        <VideoViewer taskId={props.taskId} relativePath={resolvedPath()} />
      </Match>
      <Match when={type() === 'audio'}>
        <AudioViewer taskId={props.taskId} relativePath={resolvedPath()} />
      </Match>
      <Match when={type() === 'markdown'}>
        <MarkdownViewer taskId={props.taskId} relativePath={resolvedPath()} />
      </Match>
      <Match when={type() === 'svg'}>
        <SvgViewer taskId={props.taskId} relativePath={resolvedPath()} />
      </Match>
    </Switch>
    </Show>
  )
}

// ── Shared toolbar for viewers ─────────────────────────────────────────

const ViewerToolbar: Component<{
  taskId: string
  relativePath: string
  icon?: Component<{ size: number; class?: string }>
  children?: any
}> = (props) => (
  <div class="flex items-center gap-2 px-3 py-1.5 shrink-0">
    <Show when={props.icon}>
      {(() => { const I = props.icon!; return <I size={14} class="text-text-dim shrink-0" /> })()}
    </Show>
    <BreadcrumbBar taskId={props.taskId} currentPath={props.relativePath} />
    <div class="flex-1" />
    {props.children}
  </div>
)

// ── Shared hook: resolve absolute path → asset:// URL ──────────────────

function useAssetUrl(taskId: () => string, relativePath: () => string) {
  const [url, setUrl] = createSignal<string | null>(null)
  const [error, setError] = createSignal<string | null>(null)
  const [loading, setLoading] = createSignal(true)

  createEffect(on([taskId, relativePath], async ([tid, rp]) => {
    setLoading(true)
    setError(null)
    try {
      const absPath = isExternalFile(rp) ? rp : await ipc.resolveWorktreeFilePath(tid, rp)
      setUrl(convertFileSrc(absPath))
    } catch (e) {
      setError(String(e))
    } finally {
      setLoading(false)
    }
  }))

  return { url, error, loading }
}

// ── ImageViewer ────────────────────────────────────────────────────────

const ImageViewer: Component<Props> = (props) => {
  const { url, error, loading } = useAssetUrl(() => props.taskId, () => props.relativePath)
  const filename = () => props.relativePath.split('/').pop() ?? props.relativePath
  const [dimensions, setDimensions] = createSignal<{ w: number; h: number } | null>(null)

  return (
    <div class="flex flex-col h-full">
      <ViewerToolbar taskId={props.taskId} relativePath={props.relativePath} icon={Image}>
        <Show when={dimensions()}>
          <span class="text-[11px] text-text-dim">{dimensions()!.w} × {dimensions()!.h}</span>
        </Show>
      </ViewerToolbar>
      <div class="flex-1 overflow-auto flex items-center justify-center bg-[#0a0a0a]" style="background-image: url('data:image/svg+xml,<svg xmlns=%22http://www.w3.org/2000/svg%22 width=%2216%22 height=%2216%22><rect width=%228%22 height=%228%22 fill=%22%23111%22/><rect x=%228%22 y=%228%22 width=%228%22 height=%228%22 fill=%22%23111%22/></svg>'); background-size: 16px 16px;">
        <Show when={loading()}>
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </Show>
        <Show when={error()}>
          <div class="flex flex-col items-center gap-2 text-text-dim">
            <AlertCircle size={24} />
            <span class="text-xs">{error()}</span>
          </div>
        </Show>
        <Show when={url()}>
          <img
            src={url()!}
            alt={filename()}
            class="max-w-full max-h-full object-contain"
            onLoad={(e) => {
              const img = e.currentTarget
              setDimensions({ w: img.naturalWidth, h: img.naturalHeight })
            }}
          />
        </Show>
      </div>
    </div>
  )
}

// ── VideoViewer ────────────────────────────────────────────────────────

const VideoViewer: Component<Props> = (props) => {
  const { url, error, loading } = useAssetUrl(() => props.taskId, () => props.relativePath)

  return (
    <div class="flex flex-col h-full">
      <ViewerToolbar taskId={props.taskId} relativePath={props.relativePath} icon={Film} />
      <div class="flex-1 overflow-auto flex items-center justify-center bg-[#0a0a0a]">
        <Show when={loading()}>
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </Show>
        <Show when={error()}>
          <div class="flex flex-col items-center gap-2 text-text-dim">
            <AlertCircle size={24} />
            <span class="text-xs">{error()}</span>
          </div>
        </Show>
        <Show when={url()}>
          <video
            src={url()!}
            controls
            preload="metadata"
            class="max-w-full max-h-full"
          />
        </Show>
      </div>
    </div>
  )
}

// ── AudioViewer ────────────────────────────────────────────────────────

const AudioViewer: Component<Props> = (props) => {
  const { url, error, loading } = useAssetUrl(() => props.taskId, () => props.relativePath)
  const filename = () => props.relativePath.split('/').pop() ?? props.relativePath

  return (
    <div class="flex flex-col h-full">
      <ViewerToolbar taskId={props.taskId} relativePath={props.relativePath} icon={Music} />
      <div class="flex-1 flex flex-col items-center justify-center gap-4 bg-surface-0">
        <Show when={loading()}>
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </Show>
        <Show when={error()}>
          <div class="flex flex-col items-center gap-2 text-text-dim">
            <AlertCircle size={24} />
            <span class="text-xs">{error()}</span>
          </div>
        </Show>
        <Show when={url()}>
          <Music size={48} class="text-text-dim" />
          <span class="text-sm text-text-secondary font-mono">{filename()}</span>
          <audio src={url()!} controls preload="metadata" class="w-80" />
        </Show>
      </div>
    </div>
  )
}

// ── MarkdownViewer — edit as it looks, preview, or edit the source ─────

const MARKDOWN_MODES = [
  { id: 'edit', label: 'Edit', icon: Pencil },
  { id: 'preview', label: 'Preview', icon: Eye },
  { id: 'source', label: 'Source', icon: Code2 },
] as const

const MarkdownViewer: Component<Props> = (props) => {
  const [mode, setMode] = createSignal<typeof MARKDOWN_MODES[number]['id']>('edit')
  const { content, setContent, loading, error } = createPreviewContent(() => props.taskId, () => props.relativePath)
  const fileDir = () => props.relativePath.includes('/') ? props.relativePath.replace(/\/[^/]+$/, '') : undefined

  // Opening from workspace search (or any pending go-to-line) for this file
  // jumps straight to the source, which has the line.
  createEffect(() => {
    const req = pendingGoToLine(props.taskId)
    if (req && req.relativePath === props.relativePath) setMode('source')
  })

  const switchTo = (next: ReturnType<typeof mode>) => {
    // The source editor keeps what is typed in the cache.
    setContent(getCachedContent(props.taskId, props.relativePath) ?? content())
    setMode(next)
  }

  const handleChange = (markdown: string) => {
    setContent(markdown)
    setCachedContent(props.taskId, props.relativePath, markdown)
    setTabDirty(props.taskId, props.relativePath, markdown !== getCachedOriginal(props.taskId, props.relativePath))
  }

  const renderedHtml = createMemo(() => mode() === 'preview'
    ? renderMarkdown(content(), { worktreePath: getWorktreePath(props.taskId), fileDir: fileDir() })
    : '')

  return (
    <div class="flex flex-col h-full">
      <ViewerToolbar taskId={props.taskId} relativePath={props.relativePath}>
        <div class="flex items-center bg-surface-2 rounded-md p-0.5 gap-0.5">
          <For each={MARKDOWN_MODES}>
            {(m) => (
              <button
                class={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] transition-colors ${
                  mode() === m.id ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-muted'
                }`}
                aria-pressed={mode() === m.id}
                onClick={() => switchTo(m.id)}
              >
                <m.icon size={12} />
                {m.label}
              </button>
            )}
          </For>
        </div>
      </ViewerToolbar>

      <Show when={loading()}>
        <div class="flex-1 flex items-center justify-center">
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </div>
      </Show>

      <Show when={error()}>
        <div class="flex-1 flex items-center justify-center">
          <div class="flex flex-col items-center gap-2 text-text-dim">
            <AlertCircle size={24} />
            <span class="text-xs">{error()}</span>
          </div>
        </div>
      </Show>

      <Show when={!loading() && !error()}>
        <div class="flex-1 min-h-0 overflow-hidden">
          <Suspense>
            <Switch>
              <Match when={mode() === 'edit'}>
                <MarkdownEditor
                  taskId={props.taskId}
                  docKey={props.relativePath}
                  displayPath={props.relativePath}
                  fileDir={fileDir()}
                  content={content()}
                  onChange={handleChange}
                  onSave={(markdown) => void saveEditorFile(props.taskId, props.relativePath, markdown)}
                />
              </Match>
              <Match when={mode() === 'preview'}>
                <div
                  class="h-full overflow-auto px-6 py-4 text-sm text-text-primary leading-relaxed prose-verun select-text"
                  onClick={(e) => handleMarkdownLinkClick(e, props.taskId)}
                  innerHTML={renderedHtml()}
                />
              </Match>
              <Match when={mode() === 'source'}>
                <CodeEditor taskId={props.taskId} relativePath={props.relativePath} />
              </Match>
            </Switch>
          </Suspense>
        </div>
      </Show>
    </div>
  )
}

// ── SvgViewer — preview/edit toggle ────────────────────────────────────

const SvgViewer: Component<Props> = (props) => {
  const [mode, setMode] = createSignal<'preview' | 'edit'>('preview')
  const { content, setContent, loading, error } = createPreviewContent(() => props.taskId, () => props.relativePath)
  const filename = () => props.relativePath.split('/').pop() ?? props.relativePath

  let previewScrollFraction = 0
  let previewEl: HTMLDivElement | undefined
  let editorWrapperEl: HTMLDivElement | undefined


  // Opening from workspace search (or any pending go-to-line) for this file
  // jumps straight to edit mode so the target line is visible and editable.
  createEffect(() => {
    const req = pendingGoToLine(props.taskId)
    if (req && req.relativePath === props.relativePath) setMode('edit')
  })

  const saveScroll = () => {
    if (previewEl) {
      const max = previewEl.scrollHeight - previewEl.clientHeight
      previewScrollFraction = max > 0 ? previewEl.scrollTop / max : 0
    }
  }

  const restoreScroll = () => {
    if (previewEl) {
      requestAnimationFrame(() => {
        if (!previewEl) return
        const max = previewEl.scrollHeight - previewEl.clientHeight
        previewEl.scrollTop = max * previewScrollFraction
      })
    }
  }

  const focusEditor = () => {
    requestAnimationFrame(() => {
      const cm = editorWrapperEl?.querySelector('.cm-content') as HTMLElement | null
      cm?.focus()
    })
  }

  const switchToPreview = () => {
    const cached = getCachedContent(props.taskId, props.relativePath)
    if (cached !== undefined) setContent(cached)
    setMode('preview')
    restoreScroll()
  }

  const switchToEdit = () => {
    saveScroll()
    setMode('edit')
    focusEditor()
  }

  const svgDataUrl = () => {
    const svg = content()
    if (!svg) return ''
    return `data:image/svg+xml,${encodeURIComponent(svg)}`
  }

  return (
    <div class="flex flex-col h-full">
      <ViewerToolbar taskId={props.taskId} relativePath={props.relativePath} icon={Image}>
        <div class="flex items-center bg-surface-2 rounded-md p-0.5 gap-0.5">
          <button
            class={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] transition-colors ${
              mode() === 'preview' ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-muted'
            }`}
            onClick={switchToPreview}
          >
            <Eye size={12} />
            Preview
          </button>
          <button
            class={`flex items-center gap-1 px-2 py-0.5 rounded text-[11px] transition-colors ${
              mode() === 'edit' ? 'bg-surface-3 text-text-secondary' : 'text-text-dim hover:text-text-muted'
            }`}
            onClick={switchToEdit}
          >
            <Code2 size={12} />
            Edit
          </button>
        </div>
      </ViewerToolbar>

      <Show when={loading()}>
        <div class="flex-1 flex items-center justify-center">
          <Loader2 size={24} class="animate-spin text-text-dim" />
        </div>
      </Show>

      <Show when={error()}>
        <div class="flex-1 flex items-center justify-center">
          <div class="flex flex-col items-center gap-2 text-text-dim">
            <AlertCircle size={24} />
            <span class="text-xs">{error()}</span>
          </div>
        </div>
      </Show>

      <Show when={!loading() && !error()}>
        <div
          ref={previewEl}
          class="flex-1 overflow-auto flex items-center justify-center bg-[#0a0a0a]"
          style={`background-image: url('data:image/svg+xml,<svg xmlns=%22http://www.w3.org/2000/svg%22 width=%2216%22 height=%2216%22><rect width=%228%22 height=%228%22 fill=%22%23111%22/><rect x=%228%22 y=%228%22 width=%228%22 height=%228%22 fill=%22%23111%22/></svg>'); background-size: 16px 16px; display: ${mode() === 'preview' ? '' : 'none'}`}
        >
          <Show when={svgDataUrl()}>
            <img
              src={svgDataUrl()}
              alt={filename()}
              class="max-w-full max-h-full object-contain p-4"
            />
          </Show>
        </div>
        <div ref={editorWrapperEl} class="flex-1 overflow-hidden" style={{ display: mode() === 'edit' ? '' : 'none' }}>
          <CodeEditor taskId={props.taskId} relativePath={props.relativePath} />
        </div>
      </Show>
    </div>
  )
}
