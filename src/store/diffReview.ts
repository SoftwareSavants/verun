import { createSignal } from 'solid-js'
import { formatMention } from '../lib/mentions'

export type DiffSide = 'old' | 'new'

export interface DiffReviewComment {
  id: string
  taskId: string
  relativePath: string
  side: DiffSide
  startLine: number
  endLine: number
  lineText: string
  body: string
  createdAt: number
}

export interface AddReviewCommentInput {
  taskId: string
  relativePath: string
  side: DiffSide
  startLine: number
  endLine: number
  lineText: string
  body: string
}

const [comments, setComments] = createSignal<DiffReviewComment[]>([])
let nextId = 1

export function addReviewComment(input: AddReviewCommentInput): DiffReviewComment {
  const start = Math.min(input.startLine, input.endLine)
  const end = Math.max(input.startLine, input.endLine)
  const item: DiffReviewComment = {
    id: `rc-${Date.now()}-${nextId++}`,
    taskId: input.taskId,
    relativePath: input.relativePath,
    side: input.side,
    startLine: start,
    endLine: end,
    lineText: input.lineText,
    body: input.body.trim(),
    createdAt: Date.now(),
  }
  setComments(prev => [...prev, item])
  return item
}

export function updateReviewComment(id: string, body: string) {
  const trimmed = body.trim()
  if (!trimmed) {
    removeReviewComment(id)
    return
  }
  setComments(prev => prev.map(c => (c.id === id ? { ...c, body: trimmed } : c)))
}

export function removeReviewComment(id: string) {
  setComments(prev => prev.filter(c => c.id !== id))
}

export function clearReviewComments(taskId: string) {
  setComments(prev => prev.filter(c => c.taskId !== taskId))
}

export function reviewCommentsForTask(taskId: string): DiffReviewComment[] {
  return comments().filter(c => c.taskId === taskId)
}

export function reviewCommentsForFile(taskId: string, relativePath: string): DiffReviewComment[] {
  return comments().filter(c => c.taskId === taskId && c.relativePath === relativePath)
}

export function formatReviewCommentsForChat(items: DiffReviewComment[]): string {
  if (items.length === 0) return ''
  const header = items.length === 1
    ? 'Please address this code review comment:'
    : `Please address these ${items.length} code review comments:`

  const blocks = items.map((c, idx) => {
    const loc = c.startLine === c.endLine ? `L${c.startLine}` : `L${c.startLine}-L${c.endLine}`
    const sideNote = c.side === 'old' ? ' (removed code)' : ''
    const mention = formatMention(c.relativePath)
    const snippet = c.lineText.trim()
    const quote = snippet
      ? `\n\`\`\`\n${snippet.length > 300 ? `${snippet.slice(0, 300)}...` : snippet}\n\`\`\``
      : ''
    return `${idx + 1}. ${mention} (${loc}${sideNote}):${quote}\n${c.body}`
  })

  return `${header}\n\n${blocks.join('\n\n')}`
}
