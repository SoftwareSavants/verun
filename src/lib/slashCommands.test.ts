import { describe, test, expect } from 'vitest'
import {
  formatContextUsageSummary,
  formatCostSummary,
  formatMcpSummary,
  findMatchingModel,
  extractLastAssistantReply,
} from './slashCommands'
import type { ModelOption, OutputItem, McpServerStatus } from '../types'

describe('slashCommands helpers', () => {
  test('formatContextUsageSummary formats Claude get_context_usage payload cleanly', () => {
    const summary = formatContextUsageSummary({
      model: 'claude-opus-5-5',
      totalTokens: 64_200,
      maxTokens: 200_000,
      percentage: 32.1,
      categories: [
        { name: 'System prompt', tokens: 12_000 },
        { name: 'Messages', tokens: 52_200 },
      ],
    })
    expect(summary).toContain('Context usage')
    expect(summary).toContain('claude-opus-5-5')
    expect(summary).toContain('32%')
    expect(summary).toContain('System prompt')
    expect(summary).toContain('Messages')
  })

  test('formatCostSummary renders cost and token breakdown', () => {
    const summary = formatCostSummary(4.25, {
      input: 1200,
      output: 3400,
      cacheRead: 85_000,
      cacheWrite: 12_000,
    })
    expect(summary).toContain('$4.25')
    expect(summary).toContain('1.2k')
    expect(summary).toContain('3.4k')
    expect(summary).toContain('85.0k')
  })

  test('formatMcpSummary lists connected and failed servers', () => {
    const servers: McpServerStatus[] = [
      { name: 'verun', status: 'connected' },
      { name: 'linear', status: 'needs-auth' },
      { name: 'sentry', status: 'failed', error: 'timeout' },
    ]
    const summary = formatMcpSummary(servers)
    expect(summary).toContain('verun')
    expect(summary).toContain('connected')
    expect(summary).toContain('linear')
    expect(summary).toContain('sentry')
    expect(summary).toContain('timeout')
  })

  test('findMatchingModel matches exact id, substring id, or label case-insensitively', () => {
    const models: ModelOption[] = [
      { id: 'claude-opus-5-5', label: 'Claude Opus 5.5', description: '' },
      { id: 'claude-sonnet-5', label: 'Claude Sonnet 5', description: '' },
      { id: 'claude-haiku-4-5', label: 'Claude Haiku 4.5', description: '' },
    ]
    expect(findMatchingModel(models, 'sonnet')?.id).toBe('claude-sonnet-5')
    expect(findMatchingModel(models, 'claude-opus-5-5')?.id).toBe('claude-opus-5-5')
    expect(findMatchingModel(models, 'Haiku 4.5')?.id).toBe('claude-haiku-4-5')
    expect(findMatchingModel(models, 'nonexistent')).toBeNull()
  })

  test('extractLastAssistantReply returns concatenated text of the last assistant turn', () => {
    const items: OutputItem[] = [
      { kind: 'userMessage', text: 'q1' },
      { kind: 'text', text: 'first reply' },
      { kind: 'turnEnd', status: 'completed' },
      { kind: 'userMessage', text: 'q2' },
      { kind: 'text', text: 'part 1 ' },
      { kind: 'text', text: 'part 2' },
      { kind: 'turnEnd', status: 'completed' },
    ]
    expect(extractLastAssistantReply(items)).toBe('part 1 part 2')
    expect(extractLastAssistantReply([{ kind: 'userMessage', text: 'only user' }])).toBeNull()
  })
})
