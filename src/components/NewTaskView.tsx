import { For, Show, createSignal, createEffect, on, onMount, onCleanup } from 'solid-js'
import { open } from '@tauri-apps/plugin-dialog'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { ArrowUp, X, Loader2, Cloud, SquarePen, FolderOpen, FolderSearch, GitBranch, TriangleAlert, MessageSquare, Terminal, Hash, Paperclip } from 'lucide-solid'
import { projectById } from '../store/projects'
import { isQuickProject } from '../store/quickTasks'
import { claudeDefaultViewMode, type SessionViewMode } from '../store/sessionViewMode'
import { agents } from '../store/agents'
import { startDraftTask } from '../store/draftTask'
import { selectedTaskId, showArchived, showSettings, showTaskBoard } from '../store/ui'
import { registerDismissable } from '../lib/dismissable'
import { registerDictationTarget, voiceState, voiceAutoSend, showVoiceFloatingPill, stopDictation } from '../store/voice'
import { clearDraft, loadDraftAttachments, loadDraftMessage, newTaskDraftId, onDraftAppended, saveDraftAttachments, saveDraftMessage } from '../store/sessionDrafts'
import { dictationInsertText, insertDictation } from '../lib/dictationInsert'
import { typeText } from '../lib/typeText'
import { uploadAttachments } from '../lib/binary'
import { isImagePath, mentionPathForFile } from '../lib/composerFiles'
import { extractDroppedText, hasDraggedFiles, readDroppedTextFiles } from '../lib/composerDrop'
import { formatMention } from '../lib/mentions'
import { fileDrag, onFileDrop } from '../store/fileDrag'
import * as ipc from '../lib/ipc'
import { failureText } from '../lib/accountErrors'
import { PROJECT_DEFAULT } from '../lib/accounts'
import type { AccountSelection, AgentType, AttachmentRef } from '../types'
import { HarnessModelPicker } from './HarnessModelPicker'
import { Select } from './Select'
import { CloudSessionPicker } from './CloudSessionPicker'
import { ImportByIdPanel } from './ImportByIdPanel'
import { DictationControl } from './DictationControl'
import { BlobImage } from './BlobImage'
import { ImageViewer } from './ImageViewer'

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

export function NewTaskView(props: {
  projectId: string
  onClose: () => void
  /** Dismisses the palette without discarding the saved draft (backdrop click or Escape). */
  onDismiss?: () => void
  /** `palette`: centered command-palette modal floating above the active task. `page`: full-pane view (detached window). */
  variant?: 'page' | 'palette'
  /** With onProjectChange, the header picks the draft's project; the prompt carries over. */
  projectOptions?: { value: string; label: string }[]
  onProjectChange?: (projectId: string) => void
}) {
  const isPalette = () => props.variant === 'palette'
  const project = () => projectById(props.projectId)
  // The prompt is the project's new-task draft, so it survives this box being
  // hidden or unmounted, and a dictated take for it lands there in any case.
  const draftId = () => newTaskDraftId(props.projectId)
  const [message, setMessage] = createSignal(loadDraftMessage(draftId()) ?? '')
  const [attachments, setAttachments] = createSignal<AttachmentRef[]>(loadDraftAttachments(draftId()))
  const [dragOver, setDragOver] = createSignal(false)
  const [previewImage, setPreviewImage] = createSignal<AttachmentRef | null>(null)
  const updateMessage = (text: string) => {
    setMessage(text)
    saveDraftMessage(draftId(), text)
  }
  const updateAttachments = (next: AttachmentRef[]) => {
    setAttachments(next)
    saveDraftAttachments(draftId(), next)
  }
  createEffect(on(() => props.projectId, () => {
    setMessage(loadDraftMessage(draftId()) ?? '')
    setAttachments(loadDraftAttachments(draftId()))
    setPendingDictationSend(false)
  }, { defer: true }))
  const [agent, setAgent] = createSignal<AgentType>('claude')
  const [model, setModel] = createSignal<string>()
  const selectedModel = () => model() ?? agents.find(a => a.id === agent())?.models?.[0]?.id
  const [account, setAccount] = createSignal<AccountSelection>(PROJECT_DEFAULT)
  const [baseBranch, setBaseBranch] = createSignal('main')
  const [branches, setBranches] = createSignal<string[]>([])
  const [currentBranch, setCurrentBranch] = createSignal('')
  const [workspace, setWorkspace] = createSignal('project')
  const [folder, setFolder] = createSignal<ipc.DirectoryInfo | null>(null)
  const [source, setSource] = createSignal('local')
  const [cloud, setCloud] = createSignal(false)
  const [sending, setSending] = createSignal(false)
  const [choosing, setChoosing] = createSignal(false)
  const [error, setError] = createSignal('')
  const quick = () => isQuickProject(props.projectId)
  const [viewMode, setViewMode] = createSignal<SessionViewMode>(claudeDefaultViewMode())
  const directory = () => workspace() === 'project' ? project()?.repoPath : workspace() === 'folder' ? folder()?.path : undefined
  const mentionBasePath = () => directory() ?? project()?.repoPath
  const unavailable = () => agents.find(a => a.id === agent())?.installed === false
  let textarea!: HTMLTextAreaElement
  let draggingInternalText = false
  let fileInput: HTMLInputElement | undefined
  let dropZoneEl: HTMLElement | undefined

  const appendAttachmentsToDraft = (originDraftId: string, added: AttachmentRef[]) => {
    if (added.length === 0) return
    if (draftId() === originDraftId) {
      updateAttachments([...attachments(), ...added])
    } else {
      saveDraftAttachments(originDraftId, [...loadDraftAttachments(originDraftId), ...added])
    }
  }

  const insertDroppedText = (raw: string) => {
    if (!raw) return
    const text = raw.replace(/\r\n?/g, '\n')
    const cur = message()
    const focused = !!textarea && document.activeElement === textarea
    const start = focused ? textarea.selectionStart : cur.length
    const end = focused ? textarea.selectionEnd : cur.length
    updateMessage(cur.slice(0, start) + text + cur.slice(end))
    if (textarea) {
      const nextPos = start + text.length
      textarea.focus()
      textarea.setSelectionRange(nextPos, nextPos)
    }
  }

  const addFiles = async (files: FileList | File[]) => {
    const originDraftId = draftId()
    const list = Array.from(files)
    const imageFiles = list.filter(f => SUPPORTED_IMAGE_TYPES.has(f.type))
    const otherFiles = list.filter(f => !SUPPORTED_IMAGE_TYPES.has(f.type))
    const [results, droppedText] = await Promise.all([
      Promise.all(imageFiles.map(fileToAttachmentRef)),
      readDroppedTextFiles(otherFiles),
    ])
    const valid = results.filter((a): a is AttachmentRef => a !== null)
    appendAttachmentsToDraft(originDraftId, valid)
    if (droppedText && draftId() === originDraftId) insertDroppedText(droppedText)
  }

  /** Insert @-mention tokens at the textarea caret (or at the end if unfocused). */
  const insertMentions = (filePaths: string[]) => {
    if (filePaths.length === 0) return
    const tokens = filePaths.map(p => `${formatMention(p)} `).join('')
    const cur = message()
    const focused = !!textarea && document.activeElement === textarea
    const start = focused ? textarea.selectionStart : cur.length
    const end = focused ? textarea.selectionEnd : cur.length
    const needsLeadSpace = start > 0 && !/\s$/.test(cur.slice(0, start))
    const insert = `${needsLeadSpace ? ' ' : ''}${tokens}`
    updateMessage(cur.slice(0, start) + insert + cur.slice(end))
    if (textarea) {
      const nextPos = start + insert.length
      textarea.focus()
      textarea.setSelectionRange(nextPos, nextPos)
    }
  }

  /** Native file paths (drop / Finder paste): images attach, everything else becomes an @-mention. */
  const addFilePaths = async (paths: string[]) => {
    if (paths.length === 0) return
    const originDraftId = draftId()
    const images = paths.filter(isImagePath)
    const others = paths.filter(p => !isImagePath(p))
    const base = mentionBasePath()
    insertMentions(others.map(p => mentionPathForFile(p, base)))
    if (images.length === 0) return
    const refs = await Promise.all(images.map(async (p): Promise<AttachmentRef | null> => {
      try {
        const ref = await ipc.uploadAttachmentFromPath(p)
        return { hash: ref.hash, mimeType: ref.mime, name: p.split('/').pop() ?? p, size: ref.size }
      } catch {
        return null
      }
    }))
    const valid = refs.filter((a): a is AttachmentRef => a !== null)
    appendAttachmentsToDraft(originDraftId, valid)
  }

  const removeAttachment = (index: number) => {
    updateAttachments(attachments().filter((_, i) => i !== index))
  }

  const handlePaste = async (e: ClipboardEvent) => {
    if (source() !== 'local' || sending()) return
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
    }
  }

  const isOverDropZone = (x?: number, y?: number) => {
    if (source() !== 'local' || sending()) return false
    if (!dropZoneEl?.getClientRects().length) return false
    if (x === undefined || y === undefined) return true
    const rect = dropZoneEl.getBoundingClientRect()
    return x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
  }
  const isNativeOverDropZone = (position?: { x: number; y: number }) => {
    const scale = window.devicePixelRatio || 1
    return position ? isOverDropZone(position.x / scale, position.y / scale) : isOverDropZone()
  }
  const fileTreeDragOver = () => {
    const d = fileDrag()
    return !!d && isOverDropZone(d.x, d.y)
  }
  const showDropTarget = () => dragOver() || fileTreeDragOver()

  onMount(() => {
    let target: { target: { kind: 'Webview'; label: string } } | undefined
    try {
      const label = getCurrentWebview().label
      if (label) target = { target: { kind: 'Webview', label } }
    } catch { /* non-Tauri test environment */ }

    const unlisteners: Promise<UnlistenFn>[] = target
      ? [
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
      : []

    onCleanup(onFileDrop((paths, x, y) => {
      if (!isOverDropZone(x, y)) return false
      void addFilePaths(paths)
      return true
    }))
    onCleanup(() => { for (const u of unlisteners) u.then(fn => fn()).catch(() => {}) })
  })

  const handleDragOver = (e: DragEvent) => {
    if (source() !== 'local' || sending()) return
    if (draggingInternalText) return
    e.preventDefault()
    if (hasDraggedFiles(e.dataTransfer)) setDragOver(true)
  }
  const handleDragLeave = (e: DragEvent) => {
    if (!e.currentTarget || (e.relatedTarget instanceof Node && (e.currentTarget as HTMLElement).contains(e.relatedTarget))) return
    setDragOver(false)
  }
  const handleDrop = async (e: DragEvent) => {
    if (source() !== 'local' || sending()) return
    setDragOver(false)
    if (draggingInternalText) {
      draggingInternalText = false
      return
    }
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

  createEffect(on(() => [props.projectId, project()?.id], (_, previous) => {
    let cancelled = false
    onCleanup(() => { cancelled = true })
    const p = project()
    setAgent(p?.defaultAgentType ?? 'claude')
    setModel(undefined)
    // Accounts belong to a project's harnesses: the previous project's pick is not this one's.
    setAccount(PROJECT_DEFAULT)
    setBaseBranch(p?.baseBranch ?? 'main')
    setBranches([])
    setCurrentBranch('')
    // Each project runs on its own Claude account, so the previous project's cloud access is not this one's.
    setCloud(false)
    setSource('local')
    setViewMode(claudeDefaultViewMode())
    if (isQuickProject(props.projectId) && p) {
      setWorkspace('folder')
      ipc.inspectTaskDirectory(p.repoPath).then(info => { if (!cancelled) setFolder(info) }).catch(() => {})
    } else if (previous && isQuickProject(previous[0])) {
      // The quick task's folder was its default, not a choice for this project.
      setFolder(null)
      setWorkspace('project')
    } else if (workspace() === 'folder' && !folder()) {
      setWorkspace('project')
    }
    ipc.refreshAgents().catch(() => {})
    if (p && !isQuickProject(props.projectId)) ipc.getRepoInfo(p.repoPath).then(info => { if (!cancelled) { setBranches(info.branches); setCurrentBranch(info.currentBranch ?? '') } }).catch(() => {})
    ipc.claudeCloudAvailability(props.projectId).then(result => { if (!cancelled) setCloud(result.available) }).catch(() => {})
    queueMicrotask(() => textarea?.focus())
  }))

  // Dictation target while this box is on screen. In palette mode the box
  // floats over the active task, so selectedTaskId stays set behind it.
  const dictationTarget = () => source() === 'local' && !sending() && !showTaskBoard() && (
    isPalette() ? (!showSettings() && !showArchived()) : !selectedTaskId()
  )
  const [pendingDictationSend, setPendingDictationSend] = createSignal(false)
  const isDictatingHere = () => dictationTarget() && voiceState() !== 'idle' && !showVoiceFloatingPill()
  const willAutoSend = () => isDictatingHere() && (pendingDictationSend() || voiceAutoSend())

  createEffect(on(voiceState, (state) => {
    if (state === 'idle' && pendingDictationSend()) {
      queueMicrotask(() => {
        if (voiceState() === 'idle' && pendingDictationSend()) {
          setPendingDictationSend(false)
        }
      })
    }
  }))

  createEffect(() => {
    if (!isPalette()) return
    const unregister = registerDismissable(() => {
      if (previewImage()) { setPreviewImage(null); return }
      if (!sending()) (props.onDismiss ?? props.onClose)()
    })
    onCleanup(unregister)
  })
  createEffect(() => {
    if (!dictationTarget()) return
    const id = draftId()
    onCleanup(registerDictationTarget({ draftId: id, insert: insertDictated }))
  })
  /** Focused: typed in at the caret, so Cmd+Z undoes it. Else appended without taking focus. */
  function insertDictated(take: string, opts?: { autoSend?: boolean }) {
    const focused = !!textarea && document.activeElement === textarea
    const sel = focused ? { start: textarea.selectionStart, end: textarea.selectionEnd } : null
    const { text, cursor } = insertDictation(message(), take, sel)
    // typeText fires `input`, which saves the draft.
    if (!(sel && typeText(dictationInsertText(message(), take, sel)))) updateMessage(text)
    // The caret goes right after the take, before any space added after it.
    if (focused) textarea.setSelectionRange(cursor, cursor)
    if (opts?.autoSend || pendingDictationSend()) {
      setPendingDictationSend(false)
      if (hasContent()) void send()
    }
  }
  // A take saved to this draft while the box was hidden: show it. While sending,
  // the draft is consumed and the take stays in storage (see `send`).
  onCleanup(onDraftAppended((id) => {
    if (id === draftId() && !sending()) setMessage(loadDraftMessage(id) ?? '')
  }))

  const chooseWorkspace = async (value: string) => {
    if (value !== 'choose') { setWorkspace(value); return }
    setChoosing(true)
    setError('')
    try {
      const path = await open({ directory: true, multiple: false, title: 'Choose task folder' })
      if (typeof path === 'string') {
        setFolder(await ipc.inspectTaskDirectory(path))
        setWorkspace('folder')
      }
    } catch (e) { setError(String(e)) }
    finally { setChoosing(false) }
  }
  const hasContent = () => message().trim().length > 0 || attachments().length > 0
  /**
   * Starts the task with the prompt. The draft is consumed as the send starts: a
   * take that lands meanwhile is kept as the project's next draft, and rejoins
   * the prompt if the send fails.
   */
  const send = async () => {
    if (!hasContent() || sending() || choosing() || unavailable()) return
    const sent = message()
    const sentAttachments = attachments()
    const projectId = props.projectId
    const sentDraft = newTaskDraftId(projectId)
    setSending(true)
    setError('')
    setAttachments([])
    clearDraft(sentDraft)
    try {
      await startDraftTask({
        projectId,
        baseBranch: baseBranch(),
        agentType: agent(),
        model: selectedModel(),
        directory: directory(),
        account: account(),
        message: sent.trim(),
        ...(sentAttachments.length > 0 ? { attachments: sentAttachments } : {}),
        viewMode: agent() === 'claude' ? viewMode() : undefined,
      })
      // Moved to another project while sending: that box stays open on its own draft.
      if (props.projectId === projectId) {
        setMessage(loadDraftMessage(sentDraft) ?? '')
        setAttachments(loadDraftAttachments(sentDraft))
        props.onClose()
      }
    } catch (e) {
      const landed = loadDraftMessage(sentDraft)
      const back = landed ? insertDictation(sent, landed, null).text : sent
      if (props.projectId === projectId) {
        updateMessage(back)
        if (sentAttachments.length > 0) updateAttachments(sentAttachments)
      } else {
        saveDraftMessage(sentDraft, back)
        if (sentAttachments.length > 0) saveDraftAttachments(sentDraft, sentAttachments)
      }
      // The account the task would run on can be unusable: that gets the account
      // toast, and the draft says what is wrong instead of printing the raw error.
      setError(failureText(e))
    }
    finally { setSending(false) }
  }
  /** The header's project picker: the prompt moves with the draft to that project. */
  const changeProject = (id: string) => {
    if (id === props.projectId) return
    if (message() || attachments().length > 0) {
      if (message()) saveDraftMessage(newTaskDraftId(id), message())
      if (attachments().length > 0) saveDraftAttachments(newTaskDraftId(id), attachments())
      clearDraft(draftId())
    }
    props.onProjectChange?.(id)
  }
  /** Close (X): the user is done with this draft. */
  const discard = () => {
    setAttachments([])
    clearDraft(draftId())
    props.onClose()
  }

  const dismiss = () => {
    if (sending()) return
    ;(props.onDismiss ?? props.onClose)()
  }

  const sendBlocker = () => (!hasContent() && !isDictatingHere()) ? 'Write what the agent should do' : unavailable() ? `${agents.find(a => a.id === agent())?.name} is not installed` : choosing() ? 'Choosing a folder…' : ''

  const handleSendClick = () => {
    if (isDictatingHere()) {
      if (sending() || choosing() || unavailable()) return
      setPendingDictationSend(true)
      stopDictation()
      return
    }
    void send()
  }

  const footerHint = () => (
    <p class="flex items-center gap-1.5 text-[11px] min-w-0">
      <Show when={workspace() === 'worktree'}>
        <GitBranch size={12} class="shrink-0 text-text-dim" />
        <span class="text-text-muted truncate">New branch from <span class="text-text-secondary">{baseBranch()}</span> in its own worktree. Changes stay isolated until you merge.</span>
      </Show>
      <Show when={workspace() === 'project'}>
        <TriangleAlert size={12} class="shrink-0 text-status-waiting" />
        <span class="text-text-muted truncate">Edits {project()?.name} directly on <Show when={currentBranch()} fallback={<span>its checked-out branch</span>}><span class="font-mono text-text-secondary">{currentBranch()}</span></Show>. <span class="text-status-waiting font-medium">No isolation</span>: shared with other tasks in that folder.</span>
      </Show>
      <Show when={workspace() === 'folder' && folder()}>
        <FolderOpen size={12} class="shrink-0 text-text-dim" />
        <span class="truncate text-text-secondary" title={folder()!.path}>{folder()!.path}</span>
        <span class="shrink-0 text-text-dim">· {folder()!.isGit ? `git, on ${folder()!.branch || 'a detached HEAD'}` : 'not a git repo'} · edits in place</span>
      </Show>
    </p>
  )

  const attachmentStrip = () => (
    <Show when={attachments().length > 0}>
      <div class="flex flex-wrap items-center gap-1.5 px-3.5 pb-2">
        <For each={attachments()}>
          {(att, idx) => (
            <div class="group relative inline-flex items-center gap-1.5 pl-1 pr-1.5 py-1 rounded-md bg-surface-2 ring-1 ring-outline/10 max-w-48">
              <button
                type="button"
                class="flex items-center gap-1.5 min-w-0 text-left"
                title={att.name}
                onClick={() => setPreviewImage(att)}
              >
                <BlobImage hash={att.hash} mimeType={att.mimeType} alt={att.name} class="w-6 h-6 rounded object-cover shrink-0 bg-surface-3" />
                <span class="text-[11px] text-text-secondary truncate">{att.name}</span>
              </button>
              <button
                type="button"
                aria-label={`Remove ${att.name}`}
                disabled={sending()}
                onClick={() => removeAttachment(idx())}
                class="p-0.5 rounded text-text-dim hover:text-text-primary hover:bg-surface-3 transition-colors shrink-0"
              >
                <X size={11} />
              </button>
            </div>
          )}
        </For>
      </div>
    </Show>
  )

  const composerControls = () => (
    <div class="flex items-end gap-2 px-3 pb-3">
      <input
        ref={fileInput}
        type="file"
        multiple
        accept="image/png,image/jpeg,image/gif,image/webp"
        class="hidden"
        onChange={e => {
          const files = e.currentTarget.files
          if (files && files.length > 0) void addFiles(files)
          e.currentTarget.value = ''
        }}
      />
      <div class="flex-1 min-w-0 flex flex-wrap items-center gap-1.5">
        <HarnessModelPicker agent={agent()} model={selectedModel()} account={account()} projectId={props.projectId} disabled={sending()}
          onPick={(nextAgent, nextModel, nextAccount) => { setAgent(nextAgent); setModel(nextModel); setAccount(nextAccount ?? PROJECT_DEFAULT) }} />
        <span class="w-px h-4 bg-outline/10" aria-hidden="true" />
        <Show
          when={!quick()}
          fallback={
            <button
              type="button"
              aria-label="Choose folder"
              title={folder()?.path ?? 'Choose folder'}
              disabled={sending() || choosing()}
              onClick={() => void chooseWorkspace('choose')}
              class="h-6 px-2 flex items-center gap-1.5 rounded-md bg-surface-2 ring-1 ring-outline/8 text-[11px] text-text-secondary hover:text-text-primary transition-colors disabled:opacity-50"
            >
              <FolderOpen size={11} class="shrink-0 text-text-dim" />
              <span class="truncate max-w-36">{folder()?.path.split('/').pop() || 'Choose folder…'}</span>
            </button>
          }
        >
          <div role="group" aria-label="Run in" class="flex items-center rounded-md bg-surface-2 ring-1 ring-outline/8 p-0.5">
            <button
              type="button"
              aria-label="Run in project folder"
              aria-pressed={workspace() === 'project'}
              title="Run directly in the project folder"
              disabled={sending() || choosing()}
              onClick={() => setWorkspace('project')}
              class="h-5 px-1.5 flex items-center gap-1 rounded text-[11px] transition-colors disabled:opacity-50"
              classList={{
                'bg-surface-0 text-text-primary ring-1 ring-outline/10': workspace() === 'project',
                'text-text-muted hover:text-text-secondary': workspace() !== 'project',
              }}
            >
              <FolderOpen size={11} />
              Folder
            </button>
            <button
              type="button"
              aria-label="Run in new worktree"
              aria-pressed={workspace() === 'worktree'}
              title="Run in an isolated git worktree"
              disabled={sending() || choosing()}
              onClick={() => setWorkspace('worktree')}
              class="h-5 px-1.5 flex items-center gap-1 rounded text-[11px] transition-colors disabled:opacity-50"
              classList={{
                'bg-surface-0 text-text-primary ring-1 ring-outline/10': workspace() === 'worktree',
                'text-text-muted hover:text-text-secondary': workspace() !== 'worktree',
              }}
            >
              <GitBranch size={11} />
              Worktree
            </button>
            <button
              type="button"
              aria-label="Choose custom folder"
              aria-pressed={workspace() === 'folder'}
              title={workspace() === 'folder' && folder() ? `Custom folder: ${folder()!.path}` : 'Choose custom folder…'}
              disabled={sending() || choosing()}
              onClick={() => void chooseWorkspace('choose')}
              class="h-5 px-1.5 flex items-center gap-1 rounded text-[11px] transition-colors disabled:opacity-50"
              classList={{
                'bg-surface-0 text-text-primary ring-1 ring-outline/10': workspace() === 'folder',
                'text-text-muted hover:text-text-secondary': workspace() !== 'folder',
              }}
            >
              <FolderSearch size={11} />
              <Show when={workspace() === 'folder' && folder()}>
                <span class="max-w-20 truncate">{folder()!.path.split('/').pop()}</span>
              </Show>
            </button>
          </div>
        </Show>
        <Show when={workspace() === 'worktree'}>
          <div class="min-w-0 flex items-center gap-1 pl-2 rounded-md bg-surface-2 ring-1 ring-outline/8" title="Base branch">
            <span class="text-[11px] text-text-dim shrink-0">from</span>
            <Select size="compact" label="Base branch" value={baseBranch()} disabled={sending()} onChange={setBaseBranch}
              options={[...new Set([baseBranch(), ...branches()])].map(value => ({ value, label: value }))} />
          </div>
        </Show>
        <Show when={agent() === 'claude'}>
          <span class="w-px h-4 bg-outline/10" aria-hidden="true" />
          <div role="group" aria-label="Open the task in" class="flex items-center rounded-md bg-surface-2 ring-1 ring-outline/8 p-0.5">
            <button type="button" aria-label="Open in chat" aria-pressed={viewMode() === 'ui'} title="Open in chat view" onClick={() => setViewMode('ui')}
              class="h-5 px-1.5 flex items-center gap-1 rounded text-[11px] transition-colors" classList={{ 'bg-surface-0 text-text-primary ring-1 ring-outline/10': viewMode() === 'ui', 'text-text-muted hover:text-text-secondary': viewMode() !== 'ui' }}><MessageSquare size={11} />Chat</button>
            <button type="button" aria-label="Open in terminal" aria-pressed={viewMode() === 'terminal'} title="Open in the Claude terminal" onClick={() => setViewMode('terminal')}
              class="h-5 px-1.5 flex items-center gap-1 rounded text-[11px] transition-colors" classList={{ 'bg-surface-0 text-text-primary ring-1 ring-outline/10': viewMode() === 'terminal', 'text-text-muted hover:text-text-secondary': viewMode() !== 'terminal' }}><Terminal size={11} />Terminal</button>
          </div>
        </Show>
      </div>
      <button
        type="button"
        aria-label="Attach image"
        title="Attach image"
        disabled={sending()}
        onClick={() => fileInput?.click()}
        class="w-7 h-7 shrink-0 rounded-md flex items-center justify-center text-text-muted hover:text-text-primary hover:bg-surface-2 disabled:opacity-40 transition-colors"
      >
        <Paperclip size={14} />
      </button>
      <DictationControl available={dictationTarget()} />
      <button aria-label="Send" title={sendBlocker() || (willAutoSend() ? 'Will start task when dictation finishes' : isDictatingHere() ? 'Finish dictating and start task' : 'Start the task (Enter) · Shift+Enter for a new line')} disabled={!!sendBlocker() || sending()} onClick={handleSendClick}
        class="w-8 h-8 shrink-0 rounded-lg flex items-center justify-center bg-accent text-accent-foreground disabled:bg-transparent disabled:ring-1 disabled:ring-outline/15 disabled:text-text-dim transition-colors">
        <Show when={sending()} fallback={<ArrowUp size={16} />}><Loader2 size={16} class="animate-spin" /></Show>
      </button>
    </div>
  )

  return (
    <>
    <Show
      when={isPalette()}
      fallback={
        <section
          ref={el => { dropZoneEl = el }}
          class="flex flex-col h-full min-h-0 bg-surface-0"
          aria-label="New task"
          onPaste={handlePaste}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          <header class="flex items-center justify-between pt-10 px-5 pb-3 drag-region" data-tauri-drag-region>
            <div class="min-w-0 flex items-center gap-2 text-xs text-text-muted"><span class="shrink-0">New task</span><span class="text-text-dim">/</span>
              <Show when={props.onProjectChange && props.projectOptions} fallback={<span class="text-text-secondary truncate">{project()?.name}</span>}>
                <div class="min-w-0 no-drag"><Select size="compact" label="Project" value={props.projectId} options={props.projectOptions!} disabled={sending()} onChange={changeProject} /></div>
              </Show>
            </div>
            <button class="btn-ghost no-drag" aria-label="Close draft" disabled={sending()} onClick={discard}><X size={14} /></button>
          </header>
          <div class="flex-1 min-h-0 overflow-auto flex flex-col px-6 pt-4 sm:pt-8 pb-10">
            <div class="w-full max-w-160 mx-auto">
              <h1 class="sr-only">{quick() ? 'What should the agent look into?' : 'What should the agent do?'}</h1>
              <Show when={!quick()}>
                <div role="group" aria-label="Task source" class="flex items-center gap-1 mb-4 border-b-1 border-b-solid border-b-outline/10 pb-2">
                  <button aria-pressed={source() === 'local'} disabled={sending()} onClick={() => { setSource('local'); queueMicrotask(() => textarea?.focus()) }}
                    class="flex items-center gap-2 px-3 py-2 rounded-md text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-accent"
                    classList={{ 'bg-surface-2 text-text-primary': source() === 'local', 'text-text-muted hover:bg-surface-1': source() !== 'local' }}><SquarePen size={14} />Write a prompt</button>
                  <button aria-pressed={source() === 'import'} disabled={sending()} onClick={() => setSource('import')}
                    class="flex items-center gap-2 px-3 py-2 rounded-md text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-accent"
                    classList={{ 'bg-surface-2 text-text-primary': source() === 'import', 'text-text-muted hover:bg-surface-1': source() !== 'import' }}><Hash size={14} />Import by ID</button>
                  <Show when={cloud()}>
                    <button aria-pressed={source() === 'cloud'} disabled={sending()} onClick={() => setSource('cloud')}
                      class="flex items-center gap-2 px-3 py-2 rounded-md text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-accent"
                      classList={{ 'bg-surface-2 text-text-primary': source() === 'cloud', 'text-text-muted hover:bg-surface-1': source() !== 'cloud' }}><Cloud size={14} />Continue from cloud</button>
                  </Show>
                </div>
              </Show>
              <Show when={source() === 'local'}>
                <div
                  class="rounded-xl ring-1 focus-within:ring-accent/40 transition-colors"
                  classList={{ 'ring-accent/60 bg-accent/5': showDropTarget(), 'ring-outline/10 bg-surface-1': !showDropTarget() }}
                >
                  <textarea ref={textarea} data-dictation-target="true" aria-label="Task prompt" placeholder={showDropTarget() ? 'Drop files here...' : quick() ? 'What should the agent look into? e.g. find every repo under ~/code with uncommitted changes' : `What should the agent do in ${project()?.name ?? 'this project'}?`} value={message()} disabled={sending()}
                    class="w-full min-h-20 max-h-64 resize-none bg-transparent text-sm text-text-primary p-4 outline-none leading-relaxed"
                    onInput={e => updateMessage(e.currentTarget.value)}
                    onKeyDown={e => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); handleSendClick() } }} />
                  {attachmentStrip()}
                  {composerControls()}
                </div>
                <div class="mt-2.5">{footerHint()}</div>
                <Show when={unavailable()}><p class="text-xs text-text-muted mt-2">{agents.find(a => a.id === agent())?.name} is not installed. Choose an installed agent.</p></Show>
                <Show when={sending()}><p role="status" class="text-xs text-text-muted mt-2">{workspace() === 'worktree' ? 'Preparing worktree…' : 'Starting task…'}</p></Show>
              </Show>
              <Show when={source() === 'import'}>
                <div class="rounded-xl bg-surface-1 ring-1 ring-outline/10">
                  <ImportByIdPanel
                    projectId={props.projectId}
                    baseBranch={baseBranch()}
                    directory={directory()}
                    defaultAgent={agent()}
                    onSuggestProject={(pid) => { if (props.projectOptions?.some(o => o.value === pid)) changeProject(pid) }}
                    onDone={props.onClose}
                  />
                </div>
              </Show>
              <Show when={cloud()}><div style={{ display: source() === 'cloud' ? undefined : 'none' }}>
                <Show when={props.projectId} keyed>{projectId => <CloudSessionPicker projectId={projectId} onStarted={props.onClose} />}</Show>
              </div></Show>
              <Show when={error()}><p role="alert" class="text-sm text-red-400 mt-3">{error()}</p></Show>
            </div>
          </div>
        </section>
      }
    >
      <div
        data-new-task-palette
        class="fixed inset-0 z-60 bg-black/50 backdrop-blur-[2px] flex items-start justify-center pt-[14vh] px-4"
        onMouseDown={(e) => { if (e.target === e.currentTarget) dismiss() }}
      >
        <section
          ref={el => { dropZoneEl = el }}
          role="dialog"
          aria-modal="true"
          aria-label="New task"
          class="w-full max-w-[640px] max-h-[76vh] bg-surface-2 ring-1 rounded-xl shadow-2xl overflow-hidden flex flex-col transition-colors"
          classList={{ 'ring-accent/60': showDropTarget(), 'ring-outline/12': !showDropTarget() }}
          onPaste={handlePaste}
          onDragOver={handleDragOver}
          onDragLeave={handleDragLeave}
          onDrop={handleDrop}
        >
          <header class="flex items-center justify-between gap-2 px-3.5 py-2.5 border-b-1 border-b-solid border-b-outline/8 bg-surface-2 shrink-0">
            <div class="min-w-0 flex items-center gap-2 text-xs text-text-muted">
              <SquarePen size={13} class="text-accent shrink-0" />
              <span class="font-medium text-text-primary shrink-0">New task</span>
              <span class="text-text-dim shrink-0">/</span>
              <Show when={props.onProjectChange && props.projectOptions} fallback={<span class="text-text-secondary truncate">{project()?.name}</span>}>
                <div class="min-w-0 rounded-md ring-1 ring-outline/8">
                  <Select size="compact" label="Project" value={props.projectId} options={props.projectOptions!} disabled={sending()} onChange={changeProject} />
                </div>
              </Show>
              <Show when={!quick()}>
                <div role="group" aria-label="Task source" class="flex items-center rounded-md bg-surface-1 ring-1 ring-outline/8 p-0.5 ml-1">
                  <button type="button" aria-pressed={source() === 'local'} disabled={sending()} onClick={() => { setSource('local'); queueMicrotask(() => textarea?.focus()) }}
                    class="h-5 px-2 flex items-center gap-1 rounded text-[11px] font-medium transition-colors"
                    classList={{ 'bg-surface-3 text-text-primary': source() === 'local', 'text-text-muted hover:text-text-secondary': source() !== 'local' }}>
                    <SquarePen size={11} />Prompt
                  </button>
                  <button type="button" aria-pressed={source() === 'import'} disabled={sending()} onClick={() => setSource('import')}
                    class="h-5 px-2 flex items-center gap-1 rounded text-[11px] font-medium transition-colors"
                    classList={{ 'bg-surface-3 text-text-primary': source() === 'import', 'text-text-muted hover:text-text-secondary': source() !== 'import' }}>
                    <Hash size={11} />Import ID
                  </button>
                  <Show when={cloud()}>
                    <button type="button" aria-pressed={source() === 'cloud'} disabled={sending()} onClick={() => setSource('cloud')}
                      class="h-5 px-2 flex items-center gap-1 rounded text-[11px] font-medium transition-colors"
                      classList={{ 'bg-surface-3 text-text-primary': source() === 'cloud', 'text-text-muted hover:text-text-secondary': source() !== 'cloud' }}>
                      <Cloud size={11} />Cloud
                    </button>
                  </Show>
                </div>
              </Show>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <kbd class="px-1.5 py-0.5 rounded bg-surface-1 ring-1 ring-outline/8 text-[10px] font-mono text-text-dim">Esc</kbd>
              <button type="button" class="p-1 rounded-md text-text-dim hover:text-text-primary hover:bg-surface-3 transition-colors" aria-label="Close draft" title="Discard draft" disabled={sending()} onClick={discard}>
                <X size={13} />
              </button>
            </div>
          </header>

          <div class="flex-1 min-h-0 overflow-y-auto transition-colors" classList={{ 'bg-accent/5': showDropTarget(), 'bg-surface-1': !showDropTarget() }}>
            <h1 class="sr-only">{quick() ? 'What should the agent look into?' : 'What should the agent do?'}</h1>
            <Show when={source() === 'local'}>
              <textarea
                ref={textarea}
                data-dictation-target="true"
                aria-label="Task prompt"
                placeholder={showDropTarget() ? 'Drop files here...' : quick() ? 'What should the agent look into? e.g. find every repo under ~/code with uncommitted changes' : `What should the agent do in ${project()?.name ?? 'this project'}?`}
                value={message()}
                disabled={sending()}
                class="w-full min-h-24 max-h-60 resize-none bg-transparent text-sm text-text-primary px-4 pt-3.5 pb-2 outline-none leading-relaxed placeholder:text-text-dim"
                onInput={e => updateMessage(e.currentTarget.value)}
                onDragStart={() => { draggingInternalText = true }}
                onDragEnd={() => { draggingInternalText = false }}
                onKeyDown={e => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); handleSendClick() } }}
              />
              {attachmentStrip()}
              {composerControls()}
              <Show when={unavailable()}>
                <p class="px-4 pb-2.5 text-xs text-status-error">{agents.find(a => a.id === agent())?.name} is not installed. Choose an installed agent.</p>
              </Show>
              <Show when={sending()}>
                <p role="status" class="px-4 pb-2.5 text-xs text-text-muted">{workspace() === 'worktree' ? 'Preparing worktree…' : 'Starting task…'}</p>
              </Show>
            </Show>
            <Show when={source() === 'import'}>
              <ImportByIdPanel
                projectId={props.projectId}
                baseBranch={baseBranch()}
                directory={directory()}
                defaultAgent={agent()}
                onSuggestProject={(pid) => { if (props.projectOptions?.some(o => o.value === pid)) changeProject(pid) }}
                onDone={props.onClose}
              />
            </Show>
            <Show when={cloud()}>
              <div class="p-3" style={{ display: source() === 'cloud' ? undefined : 'none' }}>
                <Show when={props.projectId} keyed>{projectId => <CloudSessionPicker projectId={projectId} onStarted={props.onClose} />}</Show>
              </div>
            </Show>
            <Show when={error()}>
              <p role="alert" class="px-4 pb-3 text-xs text-status-error">{error()}</p>
            </Show>
          </div>

          <Show when={source() === 'local'}>
            <footer class="px-3.5 py-2 border-t-1 border-t-solid border-t-outline/8 bg-surface-2/80 flex items-center justify-between gap-3 shrink-0">
              <div class="min-w-0 flex-1">{footerHint()}</div>
              <span class="text-[10px] text-text-dim shrink-0 hidden sm:inline">↵ Start · ⇧↵ New line</span>
            </footer>
          </Show>
        </section>
      </div>
    </Show>
    <Show when={previewImage()}>
      {(img) => (
        <ImageViewer
          open={true}
          hash={img().hash}
          mimeType={img().mimeType}
          name={img().name}
          onClose={() => setPreviewImage(null)}
        />
      )}
    </Show>
    </>
  )
}
