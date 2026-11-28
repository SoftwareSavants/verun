import { describe, test, expect } from 'vitest'
import { canUseTerminalView, formatDroppedPathsForTerminal, firstPromptTarget, setPendingTerminalPrompt, takePendingTerminalPrompt } from './terminalMode'
import type { Session } from '../types'

function session(overrides: Partial<Session> = {}): Session {
  return {
    id: 's1',
    taskId: 't1',
    name: null,
    resumeSessionId: 'resume-uuid',
    status: 'idle',
    startedAt: 0,
    endedAt: null,
    totalCost: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    parentSessionId: null,
    forkedAtMessageUuid: null,
    agentType: 'claude',
    model: null,
    closedAt: null,
    accountId: null,
    ...overrides,
  }
}

describe('canUseTerminalView', () => {
  test('true for a claude session with a resume id', () => {
    expect(canUseTerminalView(session())).toBe(true)
  })

  test('true even when resumeSessionId is missing (fresh session: backend pre-generates a UUID and spawns with --session-id)', () => {
    expect(canUseTerminalView(session({ resumeSessionId: null }))).toBe(true)
  })

  test('false for non-claude agents', () => {
    expect(canUseTerminalView(session({ agentType: 'codex' }))).toBe(false)
    expect(canUseTerminalView(session({ agentType: 'antigravity' }))).toBe(false)
  })

  test('false for null / undefined session', () => {
    expect(canUseTerminalView(null)).toBe(false)
    expect(canUseTerminalView(undefined)).toBe(false)
  })
})

describe('formatDroppedPathsForTerminal', () => {
  test('single path with no special chars', () => {
    expect(formatDroppedPathsForTerminal(['/tmp/img.png'])).toBe("'/tmp/img.png' ")
  })

  test('path with spaces is single-quoted', () => {
    expect(formatDroppedPathsForTerminal(['/tmp/My Pictures/a b.png'])).toBe(
      "'/tmp/My Pictures/a b.png' ",
    )
  })

  test("embedded single quote escapes via '\\''", () => {
    expect(formatDroppedPathsForTerminal(["/tmp/it's mine.png"])).toBe(
      "'/tmp/it'\\''s mine.png' ",
    )
  })

  test('multiple paths join with spaces', () => {
    expect(formatDroppedPathsForTerminal(['/a/b.png', '/c d/e.png'])).toBe(
      "'/a/b.png' '/c d/e.png' ",
    )
  })

  test('empty list returns empty string', () => {
    expect(formatDroppedPathsForTerminal([])).toBe('')
  })
})

describe('where a new task sends its first prompt', () => {
  test('a Claude task in terminal view starts the conversation in the terminal', () => {
    expect(firstPromptTarget('claude', 'terminal')).toBe('terminal')
  })
  test('chat view, and every other harness, send it through the chat', () => {
    expect(firstPromptTarget('claude', 'ui')).toBe('chat')
    expect(firstPromptTarget('codex', 'terminal')).toBe('chat')
  })
  test('a pending terminal prompt is handed over exactly once', () => {
    setPendingTerminalPrompt('s1', 'Fix the login bug')
    expect(takePendingTerminalPrompt('s1')).toBe('Fix the login bug')
    expect(takePendingTerminalPrompt('s1')).toBeUndefined()
  })
})
