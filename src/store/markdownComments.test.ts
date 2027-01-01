import { describe, expect, test, beforeEach } from 'vitest'
import {
  addMarkdownComment,
  updateMarkdownComment,
  removeMarkdownComment,
  clearMarkdownCommentsForDoc,
  clearMarkdownComments,
  markdownCommentsForDoc,
  markdownCommentsForTask,
  formatMarkdownCommentsForChat,
} from './markdownComments'

beforeEach(() => {
  clearMarkdownComments('t-1')
  clearMarkdownComments('t-2')
})

describe('markdownComments store', () => {
  test('adds, updates, filters, and removes comments by task and document', () => {
    const c1 = addMarkdownComment({
      taskId: 't-1',
      docKey: 'docs/spec.md',
      displayPath: 'docs/spec.md',
      section: 'Architecture',
      quote: 'Use a single SQLite file',
      body: 'Consider WAL mode here',
    })
    addMarkdownComment({
      taskId: 't-1',
      docKey: 'README.md',
      displayPath: 'README.md',
      quote: 'Run npm start',
      body: 'Should be pnpm dev',
    })
    addMarkdownComment({
      taskId: 't-2',
      docKey: 'docs/spec.md',
      displayPath: 'docs/spec.md',
      quote: 'Other task note',
      body: 'Ignore in t-1',
    })

    expect(markdownCommentsForTask('t-1')).toHaveLength(2)
    expect(markdownCommentsForDoc('t-1', 'docs/spec.md')).toHaveLength(1)
    expect(markdownCommentsForDoc('t-2', 'docs/spec.md')).toHaveLength(1)

    updateMarkdownComment(c1.id, 'Use WAL mode for concurrency')
    expect(markdownCommentsForDoc('t-1', 'docs/spec.md')[0].body).toBe('Use WAL mode for concurrency')

    updateMarkdownComment(c1.id, '   ')
    expect(markdownCommentsForDoc('t-1', 'docs/spec.md')).toHaveLength(0)
    expect(markdownCommentsForTask('t-1')).toHaveLength(1)

    removeMarkdownComment(markdownCommentsForDoc('t-1', 'README.md')[0].id)
    expect(markdownCommentsForTask('t-1')).toHaveLength(0)
  })

  test('clearMarkdownCommentsForDoc only removes comments for that doc', () => {
    addMarkdownComment({
      taskId: 't-1',
      docKey: 'a.md',
      displayPath: 'a.md',
      quote: 'one',
      body: 'comment one',
    })
    addMarkdownComment({
      taskId: 't-1',
      docKey: 'b.md',
      displayPath: 'b.md',
      quote: 'two',
      body: 'comment two',
    })

    clearMarkdownCommentsForDoc('t-1', 'a.md')
    expect(markdownCommentsForDoc('t-1', 'a.md')).toHaveLength(0)
    expect(markdownCommentsForDoc('t-1', 'b.md')).toHaveLength(1)
  })

  test('formats comments cleanly with @mention for relative files, section heading, and quote', () => {
    const c1 = addMarkdownComment({
      taskId: 't-1',
      docKey: 'docs/plan.md',
      displayPath: 'docs/plan.md',
      section: 'Database Migration',
      quote: 'Drop legacy_users table immediately',
      body: 'Archive it first before dropping',
    })
    const c2 = addMarkdownComment({
      taskId: 't-1',
      docKey: '/Users/dev/.claude/plans/foo.md',
      displayPath: 'foo.md',
      section: 'Rollout',
      quote: 'Ship directly to 100%',
      body: 'Start with a canary rollout',
    })

    const formatted = formatMarkdownCommentsForChat([c1, c2])
    expect(formatted).toContain('Please address these 2 comments:')
    expect(formatted).toContain('@docs/plan.md')
    expect(formatted).toContain('Database Migration')
    expect(formatted).toContain('> Drop legacy_users table immediately')
    expect(formatted).toContain('Archive it first before dropping')
    expect(formatted).toContain('foo.md')
    expect(formatted).not.toContain('@foo.md')
    expect(formatted).toContain('> Ship directly to 100%')
  })

  test('formats empty list as empty string and includes optional trailing note', () => {
    expect(formatMarkdownCommentsForChat([])).toBe('')
    const c = addMarkdownComment({
      taskId: 't-1',
      docKey: '__plan__:s1',
      displayPath: 'Plan',
      quote: 'Step 2: rewrite parser',
      body: 'Keep the existing parser',
    })
    const formatted = formatMarkdownCommentsForChat([c], {
      intro: 'Please revise the plan based on these comments:',
      extraNote: 'Also add unit tests for empty input.',
    })
    expect(formatted).toContain('Please revise the plan based on these comments:')
    expect(formatted).toContain('> Step 2: rewrite parser')
    expect(formatted).toContain('Also add unit tests for empty input.')
  })
})
