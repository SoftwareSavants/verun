import { Component, Show, For, createSignal, createEffect, on, onMount, onCleanup, untrack } from 'solid-js'
import { Editor } from '@tiptap/core'
import Placeholder from '@tiptap/extension-placeholder'
import { Node as ProseMirrorNode, Slice } from '@tiptap/pm/model'
import { Selection } from '@tiptap/pm/state'
import {
  Bold,
  Italic,
  Strikethrough,
  Code,
  Heading1,
  Heading2,
  Heading3,
  List,
  ListOrdered,
  ListTodo,
  Quote,
  SquareCode,
  Table as TableIcon,
  Minus,
  Undo2,
  Redo2,
  MessageSquarePlus,
  MessageSquare,
  Send,
  Trash2,
  Pencil,
  Check,
  X,
  Link as LinkIcon,
} from 'lucide-solid'
import { renderMarkdown, handleMarkdownLinkClick, getWorktreePath } from '../lib/markdown'
import { openMarkdownBlocks, type MarkdownBlocks } from '../lib/markdownBlocks'
import { markdownExtensions } from '../lib/markdownExtensions'
import { setMainView } from '../store/editorView'
import { setChatPrefillRequest } from '../store/ui'
import { findHeadingAboveNode } from '../lib/markdownOutline'
import { useDismissable } from '../lib/dismissable'
import {
  addMarkdownComment,
  updateMarkdownComment,
  removeMarkdownComment,
  clearMarkdownCommentsForDoc,
  markdownCommentsForDoc,
  formatMarkdownCommentsForChat,
  type MarkdownComment,
} from '../store/markdownComments'

interface Props {
  taskId: string
  /** What comments hang on: the file's path, or `__plan__:<session>`. */
  docKey: string
  displayPath: string
  /** Follow `onChange`, so that anything else counts as a change from outside. */
  content: string
  editable?: boolean
  /** Folder of the file, which its images are relative to. */
  fileDir?: string
  compact?: boolean
  /** Off where the comments are sent along with something else. */
  showSendButton?: boolean
  onChange?: (markdown: string) => void
  onSave?: (markdown: string) => void
}

interface CommentDraft {
  quote: string
  section?: string
  body: string
}

interface BubblePos {
  top: number
  left: number
}

/**
 * Edits markdown as it looks, and collects comments on it for the agent. Saving
 * only touches the blocks that were edited, see markdownBlocks.ts.
 */
export const MarkdownEditor: Component<Props> = (props) => (
  // Undo and comments in progress belong to one document.
  <Show when={`${props.taskId}:${props.docKey}`} keyed>
    <DocumentEditor {...props} />
  </Show>
)

const DocumentEditor: Component<Props> = (props) => {
  let rootEl: HTMLDivElement | undefined
  let editorMountEl: HTMLDivElement | undefined
  let scrollEl: HTMLDivElement | undefined
  let draftInputEl: HTMLTextAreaElement | undefined
  let linkInputEl: HTMLInputElement | undefined
  let editor: Editor | null = null
  let blocks: MarkdownBlocks | null = null
  let shown = untrack(() => props.content)

  // Reactive trigger for toolbar active states (TipTap mutates in place).
  const [editorTick, setEditorTick] = createSignal(0)
  const [bubblePos, setBubblePos] = createSignal<BubblePos | null>(null)
  const [selectedQuote, setSelectedQuote] = createSignal('')
  const [linkUrl, setLinkUrl] = createSignal<string | null>(null)
  const [commentDraft, setCommentDraft] = createSignal<CommentDraft | null>(null)
  const [commentsOpen, setCommentsOpen] = createSignal(false)
  const [editingCommentId, setEditingCommentId] = createSignal<string | null>(null)
  const [editingCommentBody, setEditingCommentBody] = createSignal('')
  const [hoveredHeading, setHoveredHeading] = createSignal<{ el: HTMLElement; top: number; text: string } | null>(null)

  const isEditable = () => props.editable !== false
  const docComments = () => markdownCommentsForDoc(props.taskId, props.docKey)

  // Open comments rail automatically when the first comment is added.
  createEffect(on(() => docComments().length, (len, prev) => {
    if (len > 0 && !prev) setCommentsOpen(true)
  }))

  const hideBubble = () => {
    setLinkUrl(null)
    setBubblePos(null)
    setSelectedQuote('')
  }

  const updateBubble = () => {
    // Typing a link's address takes the selection away from the text.
    if (linkUrl() !== null) return
    if (!editor || !rootEl) {
      hideBubble()
      return
    }
    const sel = window.getSelection()
    if (!sel || sel.isCollapsed || !editorMountEl?.contains(sel.anchorNode)) {
      hideBubble()
      return
    }
    const text = sel.toString().trim()
    if (!text) {
      hideBubble()
      return
    }
    const range = sel.rangeCount > 0 ? sel.getRangeAt(0) : null
    if (!range) {
      hideBubble()
      return
    }
    const rect = range.getBoundingClientRect()
    const rootRect = rootEl.getBoundingClientRect()
    if (rect.width === 0 && rect.height === 0) {
      hideBubble()
      return
    }
    const approxWidth = isEditable() ? 330 : 96
    const rawLeft = rect.left - rootRect.left + rect.width / 2 - approxWidth / 2
    const maxLeft = Math.max(8, rootRect.width - approxWidth - 8)
    const left = Math.max(8, Math.min(maxLeft, rawLeft))
    const above = rect.top - rootRect.top - 40
    const top = above < 8 ? rect.bottom - rootRect.top + 8 : above
    setSelectedQuote(text)
    setBubblePos({ top, left })
  }

  const openCommentDraftFromSelection = () => {
    const sel = window.getSelection()
    const quote = selectedQuote().trim() || sel?.toString().trim() || ''
    if (!quote) return
    const section = findHeadingAboveNode(editorMountEl ?? null, sel?.anchorNode ?? null)
    hideBubble()
    setCommentDraft({ quote, section, body: '' })
    requestAnimationFrame(() => draftInputEl?.focus())
  }

  const openCommentDraftForHeading = (headingText: string) => {
    setHoveredHeading(null)
    setCommentDraft({ quote: headingText, section: headingText, body: '' })
    requestAnimationFrame(() => draftInputEl?.focus())
  }

  const saveCommentDraft = () => {
    const draft = commentDraft()
    if (!draft) return
    const body = draft.body.trim()
    if (!body) return
    addMarkdownComment({
      taskId: props.taskId,
      docKey: props.docKey,
      displayPath: props.displayPath,
      section: draft.section,
      quote: draft.quote,
      body,
    })
    setCommentDraft(null)
    setCommentsOpen(true)
  }

  const handleSendCommentsToChat = () => {
    const items = docComments()
    if (items.length === 0) return
    const formatted = formatMarkdownCommentsForChat(items)
    clearMarkdownCommentsForDoc(props.taskId, props.docKey)
    setMainView(props.taskId, 'session')
    setChatPrefillRequest({ text: formatted, mode: 'append' })
  }

  const scrollToComment = (comment: MarkdownComment) => {
    if (!editorMountEl) return
    const needle = comment.quote.split('\n')[0]?.trim().toLowerCase()
    if (!needle) return
    const blocks = editorMountEl.querySelectorAll('h1, h2, h3, h4, p, li, blockquote, pre, td, th')
    for (const block of Array.from(blocks)) {
      if ((block.textContent ?? '').toLowerCase().includes(needle)) {
        block.scrollIntoView({ behavior: 'smooth', block: 'center' })
        block.classList.add('md-comment-flash')
        setTimeout(() => block.classList.remove('md-comment-flash'), 1200)
        return
      }
    }
  }

  useDismissable(() => commentDraft() !== null, () => setCommentDraft(null))
  useDismissable(() => editingCommentId() !== null, () => setEditingCommentId(null))
  useDismissable(() => linkUrl() !== null, () => { hideBubble(); editor?.commands.focus() })

  const handleSurfaceMouseMove = (e: MouseEvent) => {
    if (!scrollEl || !editorMountEl) return
    const target = e.target as HTMLElement | null
    const heading = target?.closest('h1, h2, h3, h4') as HTMLElement | null
    if (!heading || !editorMountEl.contains(heading)) {
      if (hoveredHeading()) setHoveredHeading(null)
      return
    }
    const text = heading.textContent?.trim() ?? ''
    if (!text) {
      setHoveredHeading(null)
      return
    }
    const scrollerRect = scrollEl.getBoundingClientRect()
    const headingRect = heading.getBoundingClientRect()
    const top = headingRect.top - scrollerRect.top + scrollEl.scrollTop + Math.max(0, (headingRect.height - 22) / 2)
    const prev = hoveredHeading()
    if (!prev || prev.el !== heading || Math.abs(prev.top - top) > 2) {
      setHoveredHeading({ el: heading, top, text })
    }
  }

  // Keyboard shortcuts: Cmd/Ctrl+S saves immediately.
  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || e.keyCode === 229) return
    if (e.defaultPrevented || e.altKey) return
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's' && !e.shiftKey) {
      e.preventDefault()
      if (isEditable()) props.onSave?.(shown)
    }
  }

  const load = (ed: Editor, markdown: string) => {
    shown = markdown
    blocks = openMarkdownBlocks(markdown, ed.markdown!)
    const caret = ed.state.selection.from
    // Undo must not bring back what was there before.
    ed.chain()
      .setMeta('addToHistory', false)
      .setContent(blocks.content, { emitUpdate: false })
      // It would go to the end otherwise.
      .command(({ tr }) => {
        tr.setSelection(Selection.near(tr.doc.resolve(Math.min(caret, tr.doc.content.size))))
        return true
      })
      .run()
    blocks.track(ed.state.doc)
  }

  const renderRaw = (source: string) =>
    renderMarkdown(source, { worktreePath: getWorktreePath(props.taskId), fileDir: props.fileDir })

  onMount(() => {
    if (!editorMountEl) return
    const ed: Editor = new Editor({
      element: editorMountEl,
      extensions: [
        ...markdownExtensions(renderRaw),
        Placeholder.configure({ placeholder: 'Start writing...' }),
      ],
      editable: isEditable(),
      editorProps: {
        attributes: { class: 'tiptap-verun prose-verun outline-none select-text' },
        // Pasted markdown comes out formatted, as it does when a file is opened.
        clipboardTextParser: (text, _context, plain) => {
          const content = plain
            ? text.split(/\n+/).map(line => ({ type: 'paragraph', content: line ? [{ type: 'text', text: line }] : [] }))
            : openMarkdownBlocks(text, ed.markdown!).content.content
          return Slice.maxOpen(ProseMirrorNode.fromJSON(ed.schema, { type: 'doc', content }).content)
        },
      },
      onTransaction: () => setEditorTick(t => t + 1),
      onSelectionUpdate: () => requestAnimationFrame(updateBubble),
      onUpdate: ({ transaction }) => {
        if (!transaction.docChanged || !blocks) return
        const markdown = blocks.serialize(ed.state.doc)
        if (markdown === shown) return
        shown = markdown
        props.onChange?.(markdown)
      },
      // Later, so a click in the bubble gets there first.
      onBlur: () => setTimeout(() => {
        const sel = window.getSelection()
        if (!sel || sel.isCollapsed || !editorMountEl?.contains(sel.anchorNode)) {
          if (linkUrl() === null) hideBubble()
        }
      }, 120),
    })
    editor = ed
    load(ed, untrack(() => props.content))

    const onScroll = () => {
      if (bubblePos()) updateBubble()
      if (hoveredHeading()) setHoveredHeading(null)
    }
    scrollEl?.addEventListener('scroll', onScroll, { passive: true })

    onCleanup(() => {
      scrollEl?.removeEventListener('scroll', onScroll)
      ed.destroy()
      editor = null
    })
  })

  // Keep editable prop in sync (e.g. streaming -> finished in Plan Review).
  createEffect(() => {
    const editable = isEditable()
    if (editor && editor.isEditable !== editable) {
      editor.setEditable(editable)
    }
  })

  // The agent or another editor changed the document.
  createEffect(on(() => props.content, (incoming) => {
    if (editor && incoming !== shown) load(editor, incoming)
  }))

  const active = (name: string, attrs?: Record<string, unknown>) => {
    void editorTick()
    return editor?.isActive(name, attrs) ?? false
  }

  const runCmd = (fn: (ed: Editor) => void) => (e: MouseEvent) => {
    e.preventDefault()
    if (!editor) return
    fn(editor)
    editor.view.focus()
    setEditorTick(t => t + 1)
  }

  const openLinkInput = (e: MouseEvent) => {
    e.preventDefault()
    setLinkUrl((editor?.getAttributes('link').href as string | undefined) ?? '')
    requestAnimationFrame(() => linkInputEl?.focus())
  }

  const applyLink = () => {
    const href = linkUrl()?.trim()
    const chain = editor?.chain().focus().extendMarkRange('link')
    if (href) chain?.setLink({ href }).run()
    else chain?.unsetLink().run()
    hideBubble()
  }

  const toolbarBtnClass = (onState: boolean) =>
    `p-1 rounded transition-colors ${
      onState
        ? 'bg-accent/15 text-accent'
        : 'text-text-muted hover:text-text-primary hover:bg-surface-3'
    }`

  return (
    <div
      ref={rootEl}
      class="relative flex flex-col min-h-0 min-w-0 h-full"
      data-markdown-editor=""
      onKeyDown={handleKeyDown}
    >
      {/* Formatting toolbar */}
      <Show when={isEditable()}>
        <div class="flex items-center gap-0.5 px-3 py-1 border-b-1 border-b-solid border-b-border bg-surface-1/60 shrink-0 overflow-x-auto">
          <button type="button" class={toolbarBtnClass(false)} title="Undo (⌘Z)" onMouseDown={runCmd(ed => ed.chain().focus().undo().run())}>
            <Undo2 size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(false)} title="Redo (⌘⇧Z)" onMouseDown={runCmd(ed => ed.chain().focus().redo().run())}>
            <Redo2 size={13} />
          </button>
          <div class="w-px h-3.5 bg-border mx-1 shrink-0" />
          <button type="button" class={toolbarBtnClass(active('heading', { level: 1 }))} title="Heading 1" onMouseDown={runCmd(ed => ed.chain().focus().toggleHeading({ level: 1 }).run())}>
            <Heading1 size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('heading', { level: 2 }))} title="Heading 2" onMouseDown={runCmd(ed => ed.chain().focus().toggleHeading({ level: 2 }).run())}>
            <Heading2 size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('heading', { level: 3 }))} title="Heading 3" onMouseDown={runCmd(ed => ed.chain().focus().toggleHeading({ level: 3 }).run())}>
            <Heading3 size={13} />
          </button>
          <div class="w-px h-3.5 bg-border mx-1 shrink-0" />
          <button type="button" class={toolbarBtnClass(active('bold'))} title="Bold (⌘B)" onMouseDown={runCmd(ed => ed.chain().focus().toggleBold().run())}>
            <Bold size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('italic'))} title="Italic (⌘I)" onMouseDown={runCmd(ed => ed.chain().focus().toggleItalic().run())}>
            <Italic size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('strike'))} title="Strikethrough" onMouseDown={runCmd(ed => ed.chain().focus().toggleStrike().run())}>
            <Strikethrough size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('code'))} title="Inline code" onMouseDown={runCmd(ed => ed.chain().focus().toggleCode().run())}>
            <Code size={13} />
          </button>
          <div class="w-px h-3.5 bg-border mx-1 shrink-0" />
          <button type="button" class={toolbarBtnClass(active('bulletList'))} title="Bullet list" onMouseDown={runCmd(ed => ed.chain().focus().toggleBulletList().run())}>
            <List size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('orderedList'))} title="Numbered list" onMouseDown={runCmd(ed => ed.chain().focus().toggleOrderedList().run())}>
            <ListOrdered size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('taskList'))} title="Checklist" onMouseDown={runCmd(ed => ed.chain().focus().toggleTaskList().run())}>
            <ListTodo size={13} />
          </button>
          <div class="w-px h-3.5 bg-border mx-1 shrink-0" />
          <button type="button" class={toolbarBtnClass(active('blockquote'))} title="Quote" onMouseDown={runCmd(ed => ed.chain().focus().toggleBlockquote().run())}>
            <Quote size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(active('codeBlock'))} title="Code block" onMouseDown={runCmd(ed => ed.chain().focus().toggleCodeBlock().run())}>
            <SquareCode size={13} />
          </button>
          <button
            type="button"
            class={toolbarBtnClass(active('table'))}
            title="Insert table"
            onMouseDown={runCmd(ed => ed.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run())}
          >
            <TableIcon size={13} />
          </button>
          <button type="button" class={toolbarBtnClass(false)} title="Horizontal rule" onMouseDown={runCmd(ed => ed.chain().focus().setHorizontalRule().run())}>
            <Minus size={13} />
          </button>
          <div class="flex-1" />
          <button
            type="button"
            class={`flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] transition-colors shrink-0 ${
              commentsOpen() || docComments().length > 0
                ? 'bg-accent/15 text-accent'
                : 'text-text-dim hover:text-text-secondary hover:bg-surface-2'
            }`}
            title="Toggle comments"
            onClick={() => setCommentsOpen(o => !o)}
          >
            <MessageSquare size={12} />
            <Show when={docComments().length > 0}>
              <span class="tabular-nums">{docComments().length}</span>
            </Show>
          </button>
        </div>
      </Show>

      {/* Main split: WYSIWYG surface + optional comments rail */}
      <div class="flex-1 flex min-h-0 min-w-0 overflow-hidden">
        <div
          ref={scrollEl}
          class={`relative flex-1 overflow-auto min-w-0 ${props.compact ? 'px-5 py-3' : 'px-8 py-6'}`}
          onClick={(e) => handleMarkdownLinkClick(e, props.taskId)}
          onMouseMove={handleSurfaceMouseMove}
          onMouseLeave={() => setHoveredHeading(null)}
          onMouseUp={() => requestAnimationFrame(updateBubble)}
        >
          {/* Heading hover comment button */}
          <Show when={hoveredHeading()}>
            {(hh) => (
              <button
                type="button"
                class="absolute right-3 flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] text-accent bg-surface-2 ring-1 ring-accent/25 hover:bg-accent/15 transition-colors z-10"
                style={{ top: `${hh().top}px` }}
                title={`Comment on "${hh().text}"`}
                onMouseDown={(e) => {
                  e.preventDefault()
                  openCommentDraftForHeading(hh().text)
                }}
              >
                <MessageSquarePlus size={11} />
                Comment
              </button>
            )}
          </Show>

          <div
            ref={editorMountEl}
            class="max-w-3xl mx-auto text-sm text-text-primary leading-relaxed"
          />
        </div>

        {/* Comments rail */}
        <Show when={commentsOpen()}>
          <div class="w-72 shrink-0 border-l-1 border-l-solid border-l-border bg-surface-1/50 flex flex-col min-h-0">
            <div class="flex items-center justify-between px-3 py-2 border-b-1 border-b-solid border-b-border shrink-0">
              <div class="flex items-center gap-1.5 text-xs font-medium text-text-secondary">
                <MessageSquare size={12} class="text-accent" />
                <span>Comments</span>
                <Show when={docComments().length > 0}>
                  <span class="text-[10px] px-1.5 py-0.2 rounded-full bg-accent/15 text-accent tabular-nums">
                    {docComments().length}
                  </span>
                </Show>
              </div>
              <div class="flex items-center gap-1">
                <Show when={docComments().length > 0}>
                  <button
                    type="button"
                    class="p-1 rounded text-text-dim hover:text-status-error hover:bg-surface-2 transition-colors"
                    title="Clear all comments"
                    onClick={() => clearMarkdownCommentsForDoc(props.taskId, props.docKey)}
                  >
                    <Trash2 size={11} />
                  </button>
                </Show>
                <button
                  type="button"
                  class="p-1 rounded text-text-dim hover:text-text-secondary hover:bg-surface-2 transition-colors"
                  title="Close comments"
                  onClick={() => setCommentsOpen(false)}
                >
                  <X size={12} />
                </button>
              </div>
            </div>

            <div class="flex-1 overflow-auto p-2.5 flex flex-col gap-2">
              <Show
                when={docComments().length > 0}
                fallback={
                  <div class="text-[11px] text-text-dim px-1 py-4 text-center leading-relaxed">
                    Select any text or hover a heading to add a comment, then send them all to the agent.
                  </div>
                }
              >
                <For each={docComments()}>
                  {(c) => (
                    <div
                      class="rounded-lg bg-surface-0 ring-1 ring-outline/8 p-2.5 flex flex-col gap-1.5 cursor-pointer hover:ring-accent/30 transition-colors"
                      onClick={() => scrollToComment(c)}
                    >
                      <div class="flex items-start justify-between gap-1.5">
                        <Show when={c.section} fallback={<span class="text-[10px] text-text-dim">Excerpt</span>}>
                          <span class="text-[10px] font-medium text-accent truncate">{c.section}</span>
                        </Show>
                        <div class="flex items-center gap-0.5 shrink-0" onClick={(e) => e.stopPropagation()}>
                          <button
                            type="button"
                            class="p-0.5 rounded text-text-dim hover:text-text-primary hover:bg-surface-2"
                            title="Edit comment"
                            onClick={() => {
                              setEditingCommentId(c.id)
                              setEditingCommentBody(c.body)
                            }}
                          >
                            <Pencil size={10} />
                          </button>
                          <button
                            type="button"
                            class="p-0.5 rounded text-text-dim hover:text-status-error hover:bg-surface-2"
                            title="Delete comment"
                            onClick={() => removeMarkdownComment(c.id)}
                          >
                            <Trash2 size={10} />
                          </button>
                        </div>
                      </div>
                      <blockquote class="m-0 text-[11px] text-text-muted border-l-2 border-l-solid border-l-accent/35 pl-2 line-clamp-2 break-words">
                        {c.quote}
                      </blockquote>
                      <Show
                        when={editingCommentId() === c.id}
                        fallback={
                          <p class="text-xs text-text-primary whitespace-pre-wrap break-words">{c.body}</p>
                        }
                      >
                        <div class="flex flex-col gap-1.5" onClick={(e) => e.stopPropagation()}>
                          <textarea
                            class="w-full bg-surface-1 border border-border rounded px-2 py-1 text-xs text-text-primary outline-none focus:border-accent resize-none"
                            rows={2}
                            value={editingCommentBody()}
                            onInput={(e) => setEditingCommentBody(e.currentTarget.value)}
                            onKeyDown={(e) => {
                              if (e.isComposing || e.keyCode === 229) return
                              if (e.key === 'Enter' && !e.shiftKey) {
                                e.preventDefault()
                                updateMarkdownComment(c.id, editingCommentBody())
                                setEditingCommentId(null)
                              }
                            }}
                          />
                          <div class="flex justify-end gap-1">
                            <button
                              type="button"
                              class="px-2 py-0.5 rounded text-[10px] text-text-dim hover:text-text-secondary hover:bg-surface-2"
                              onClick={() => setEditingCommentId(null)}
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              class="flex items-center gap-0.5 px-2 py-0.5 rounded text-[10px] bg-accent/15 text-accent hover:bg-accent/25"
                              onClick={() => {
                                updateMarkdownComment(c.id, editingCommentBody())
                                setEditingCommentId(null)
                              }}
                            >
                              <Check size={10} />
                              Save
                            </button>
                          </div>
                        </div>
                      </Show>
                    </div>
                  )}
                </For>
              </Show>
            </div>

            <Show when={props.showSendButton !== false && docComments().length > 0}>
              <div class="p-2.5 border-t-1 border-t-solid border-t-border shrink-0">
                <button
                  type="button"
                  class="w-full flex items-center justify-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[11px] font-medium bg-accent text-accent-foreground hover:bg-accent-hover transition-colors"
                  onClick={handleSendCommentsToChat}
                >
                  <Send size={11} />
                  Send {docComments().length} {docComments().length === 1 ? 'comment' : 'comments'} to chat
                </button>
              </div>
            </Show>
          </div>
        </Show>
      </div>

      {/* Floating selection bubble toolbar */}
      <Show when={!commentDraft() && bubblePos()}>
        {(pos) => (
          <div
            class="absolute z-30 flex items-center gap-0.5 px-1.5 py-1 rounded-lg bg-surface-2 ring-1 ring-outline/15 shadow-lg"
            style={{ top: `${pos().top}px`, left: `${pos().left}px` }}
            onMouseDown={(e) => { if (!(e.target instanceof HTMLInputElement)) e.preventDefault() }}
          >
            <Show
              when={linkUrl() === null}
              fallback={
                <input
                  ref={linkInputEl}
                  class="w-64 bg-surface-1 border border-border rounded px-2 py-0.5 text-[11px] text-text-primary outline-none placeholder-text-dim focus:border-accent"
                  placeholder="Link address, empty to remove"
                  value={linkUrl() ?? ''}
                  onInput={(e) => setLinkUrl(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    if (e.isComposing || e.keyCode === 229 || e.key !== 'Enter') return
                    e.preventDefault()
                    applyLink()
                  }}
                />
              }
            >
            <button
              type="button"
              class="flex items-center gap-1 px-2 py-0.5 rounded text-[11px] font-medium text-accent hover:bg-accent/15 transition-colors"
              onMouseDown={(e) => {
                e.preventDefault()
                openCommentDraftFromSelection()
              }}
            >
              <MessageSquarePlus size={12} />
              Comment
            </button>
            <Show when={isEditable()}>
              <div class="w-px h-3.5 bg-border mx-0.5" />
              <button type="button" class={toolbarBtnClass(active('bold'))} title="Bold" onMouseDown={runCmd(ed => ed.chain().focus().toggleBold().run())}>
                <Bold size={12} />
              </button>
              <button type="button" class={toolbarBtnClass(active('italic'))} title="Italic" onMouseDown={runCmd(ed => ed.chain().focus().toggleItalic().run())}>
                <Italic size={12} />
              </button>
              <button type="button" class={toolbarBtnClass(active('strike'))} title="Strikethrough" onMouseDown={runCmd(ed => ed.chain().focus().toggleStrike().run())}>
                <Strikethrough size={12} />
              </button>
              <button type="button" class={toolbarBtnClass(active('code'))} title="Inline code" onMouseDown={runCmd(ed => ed.chain().focus().toggleCode().run())}>
                <Code size={12} />
              </button>
              <button type="button" class={toolbarBtnClass(active('link'))} title="Link" onMouseDown={openLinkInput}>
                <LinkIcon size={12} />
              </button>
              <button type="button" class={toolbarBtnClass(active('heading', { level: 2 }))} title="Heading 2" onMouseDown={runCmd(ed => ed.chain().focus().toggleHeading({ level: 2 }).run())}>
                <Heading2 size={12} />
              </button>
            </Show>
            </Show>
          </div>
        )}
      </Show>

      {/* Inline comment composer card */}
      <Show when={commentDraft()}>
        {(draft) => (
          <div class="absolute bottom-3 left-1/2 -translate-x-1/2 w-[min(460px,calc(100%-24px))] z-40 rounded-xl bg-surface-1 ring-1 ring-accent/35 shadow-xl p-3 flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5 min-w-0">
                <MessageSquarePlus size={12} class="text-accent shrink-0" />
                <span class="text-[11px] font-medium text-text-secondary truncate">
                  {draft().section ? `Comment on "${draft().section}"` : 'Add comment'}
                </span>
              </div>
              <button
                type="button"
                class="p-0.5 rounded text-text-dim hover:text-text-secondary hover:bg-surface-2"
                onClick={() => setCommentDraft(null)}
              >
                <X size={12} />
              </button>
            </div>
            <blockquote class="m-0 text-[11px] text-text-muted border-l-2 border-l-solid border-l-accent/40 pl-2 line-clamp-2 break-words">
              {draft().quote}
            </blockquote>
            <textarea
              ref={draftInputEl}
              class="w-full bg-surface-0 border border-border rounded-lg px-2.5 py-2 text-xs text-text-primary outline-none placeholder-text-dim focus:border-accent resize-none"
              rows={2}
              placeholder="Write your feedback... (Enter to add, Shift+Enter for newline)"
              value={draft().body}
              onInput={(e) => setCommentDraft(d => d ? { ...d, body: e.currentTarget.value } : null)}
              onKeyDown={(e) => {
                if (e.isComposing || e.keyCode === 229) return
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault()
                  saveCommentDraft()
                }
              }}
            />
            <div class="flex items-center justify-end gap-1.5">
              <button
                type="button"
                class="px-2.5 py-1 rounded-md text-[11px] text-text-muted hover:text-text-primary hover:bg-surface-2 transition-colors"
                onClick={() => setCommentDraft(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                class="px-3 py-1 rounded-md text-[11px] font-medium bg-accent text-accent-foreground hover:bg-accent-hover disabled:opacity-40 transition-colors"
                disabled={!draft().body.trim()}
                onClick={saveCommentDraft}
              >
                Add comment
              </button>
            </div>
          </div>
        )}
      </Show>
    </div>
  )
}
