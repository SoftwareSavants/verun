import { createSignal } from 'solid-js'
import { isExternalFile } from '../lib/editorFilePath'
import { formatMention } from '../lib/mentions'

export interface MarkdownComment {
  id: string
  taskId: string
  docKey: string
  displayPath: string
  section?: string
  quote: string
  body: string
  createdAt: number
}

export interface AddMarkdownCommentInput {
  taskId: string
  docKey: string
  displayPath: string
  section?: string
  quote: string
  body: string
}

const [comments, setComments] = createSignal<MarkdownComment[]>([])
let nextId = 1

export function addMarkdownComment(input: AddMarkdownCommentInput): MarkdownComment {
  const item: MarkdownComment = {
    id: `mc-${Date.now()}-${nextId++}`,
    taskId: input.taskId,
    docKey: input.docKey,
    displayPath: input.displayPath,
    section: input.section?.trim() || undefined,
    quote: input.quote.trim(),
    body: input.body.trim(),
    createdAt: Date.now(),
  }
  setComments(prev => [...prev, item])
  return item
}

export function updateMarkdownComment(id: string, body: string) {
  const trimmed = body.trim()
  if (!trimmed) {
    removeMarkdownComment(id)
    return
  }
  setComments(prev => prev.map(c => (c.id === id ? { ...c, body: trimmed } : c)))
}

export function removeMarkdownComment(id: string) {
  setComments(prev => prev.filter(c => c.id !== id))
}

export function clearMarkdownCommentsForDoc(taskId: string, docKey: string) {
  setComments(prev => prev.filter(c => !(c.taskId === taskId && c.docKey === docKey)))
}

export function clearMarkdownComments(taskId: string) {
  setComments(prev => prev.filter(c => c.taskId !== taskId))
}

export function markdownCommentsForTask(taskId: string): MarkdownComment[] {
  return comments().filter(c => c.taskId === taskId)
}

export function markdownCommentsForDoc(taskId: string, docKey: string): MarkdownComment[] {
  return comments().filter(c => c.taskId === taskId && c.docKey === docKey)
}

function formatBlockquote(text: string): string {
  const clipped = text.length > 400 ? `${text.slice(0, 400)}...` : text
  return clipped
    .split('\n')
    .map(line => `> ${line}`)
    .join('\n')
}

export function formatMarkdownCommentsForChat(
  items: MarkdownComment[],
  opts?: { intro?: string; extraNote?: string },
): string {
  const extra = opts?.extraNote?.trim() ?? ''
  if (items.length === 0) return extra

  const header = opts?.intro ?? (
    items.length === 1
      ? 'Please address this comment:'
      : `Please address these ${items.length} comments:`
  )

  const blocks = items.map((c, idx) => {
    const isSyntheticPlan = c.docKey.startsWith('__plan__:')
    const ref = isSyntheticPlan
      ? c.displayPath
      : isExternalFile(c.docKey)
        ? c.displayPath
        : formatMention(c.docKey)
    const sectionNote = c.section ? ` (section: "${c.section}")` : ''
    const quote = c.quote ? `\n${formatBlockquote(c.quote)}` : ''
    return `${idx + 1}. ${ref}${sectionNote}:${quote}\n${c.body}`
  })

  const parts = [header, blocks.join('\n\n')]
  if (extra) parts.push(`Additional notes:\n${extra}`)
  return parts.join('\n\n')
}
