import type { McpServerStatus, ModelOption, OutputItem } from '../types'
import { formatCost, formatTokens } from './format'

export const APP_SLASH_COMMAND_NAMES = new Set([
  'context',
  'cost',
  'fork',
  'model',
  'plan',
  'think',
  'fast',
  'rename',
  'mcp',
  'copy',
  'clear',
  'new-session',
  'btw',
])

export function isAppSlashCommand(name: string): boolean {
  return APP_SLASH_COMMAND_NAMES.has(name.toLowerCase())
}

interface TokenTotals {
  input: number
  output: number
  cacheRead: number
  cacheWrite: number
}

interface ContextCategory {
  name?: string
  tokens?: number
}

interface ContextUsagePayload {
  model?: string
  totalTokens?: number
  maxTokens?: number
  percentage?: number
  categories?: ContextCategory[]
  isAutoCompactEnabled?: boolean
  autoCompactThreshold?: number
}

export function formatContextUsageSummary(raw: unknown): string {
  if (!raw || typeof raw !== 'object') {
    return 'Context usage\nNo context data returned.'
  }
  const data = raw as ContextUsagePayload
  const total = typeof data.totalTokens === 'number' ? data.totalTokens : undefined
  const max = typeof data.maxTokens === 'number' ? data.maxTokens : undefined
  const pct =
    typeof data.percentage === 'number'
      ? Math.round(data.percentage)
      : total !== undefined && max && max > 0
        ? Math.round((total / max) * 100)
        : undefined

  const headerParts = ['Context usage']
  if (data.model) headerParts.push(`(${data.model})`)
  const lines: string[] = [headerParts.join(' ')]

  if (total !== undefined && max !== undefined) {
    lines.push(
      `Total: ${formatTokens(total)} / ${formatTokens(max)} tokens${pct !== undefined ? ` (${pct}%)` : ''}`,
    )
  } else if (total !== undefined) {
    lines.push(`Total: ${formatTokens(total)} tokens`)
  }

  if (Array.isArray(data.categories) && data.categories.length > 0) {
    for (const cat of data.categories) {
      if (!cat?.name || typeof cat.tokens !== 'number' || cat.tokens <= 0) continue
      const catPct = max && max > 0 ? ` (${((cat.tokens / max) * 100).toFixed(1)}%)` : ''
      lines.push(`  ${cat.name}: ${formatTokens(cat.tokens)}${catPct}`)
    }
  }

  if (lines.length === 1) {
    lines.push(JSON.stringify(raw, null, 2))
  }
  return lines.join('\n')
}

export function formatCostSummary(cost: number, tokens?: TokenTotals): string {
  const lines: string[] = [`Session cost: ${formatCost(cost)}`]
  if (tokens) {
    const parts: string[] = []
    if (tokens.input > 0) parts.push(`${formatTokens(tokens.input)} input`)
    if (tokens.output > 0) parts.push(`${formatTokens(tokens.output)} output`)
    if (tokens.cacheRead > 0) parts.push(`${formatTokens(tokens.cacheRead)} cache read`)
    if (tokens.cacheWrite > 0) parts.push(`${formatTokens(tokens.cacheWrite)} cache write`)
    if (parts.length > 0) {
      lines.push(`Tokens: ${parts.join(' · ')}`)
    }
  } else if (cost === 0) {
    lines.push('No usage recorded yet in this session.')
  }
  return lines.join('\n')
}

export function formatMcpSummary(servers: McpServerStatus[]): string {
  if (servers.length === 0) {
    return 'MCP servers\nNo MCP servers configured for this session.'
  }
  const lines = [`MCP servers (${servers.length})`]
  for (const s of servers) {
    const detail = s.error ? ` — ${s.error}` : ''
    lines.push(`  ${s.name}: ${s.status}${detail}`)
  }
  return lines.join('\n')
}

export function findMatchingModel(models: ModelOption[], query: string): ModelOption | null {
  const q = query.trim().toLowerCase()
  if (!q) return null
  return (
    models.find(m => m.id.toLowerCase() === q || m.label.toLowerCase() === q) ??
    models.find(m => m.id.toLowerCase().includes(q) || m.label.toLowerCase().includes(q)) ??
    null
  )
}

export function extractLastAssistantReply(items: readonly OutputItem[]): string | null {
  const parts: string[] = []
  let collecting = false
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]
    if (item.kind === 'text') {
      collecting = true
      parts.push(item.text)
    } else if (collecting && (item.kind === 'userMessage' || item.kind === 'transcriptUserMessage' || item.kind === 'turnEnd')) {
      break
    }
  }
  if (parts.length === 0) return null
  const joined = parts.reverse().join('').trim()
  return joined.length > 0 ? joined : null
}
