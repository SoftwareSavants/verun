import { describe, test, expect, beforeEach } from 'vitest'
import {
  addReviewComment,
  updateReviewComment,
  removeReviewComment,
  clearReviewComments,
  reviewCommentsForTask,
  reviewCommentsForFile,
  formatReviewCommentsForChat,
} from './diffReview'

beforeEach(() => {
  clearReviewComments('t-1')
  clearReviewComments('t-2')
})

describe('diffReview store', () => {
  test('adds, updates, filters, and removes review comments per task and file', () => {
    const c1 = addReviewComment({
      taskId: 't-1',
      relativePath: 'src/app.ts',
      side: 'new',
      startLine: 10,
      endLine: 12,
      lineText: 'const x = 1',
      body: 'Rename this variable',
    })
    addReviewComment({
      taskId: 't-1',
      relativePath: 'src/other.ts',
      side: 'old',
      startLine: 4,
      endLine: 4,
      lineText: 'oldCall()',
      body: 'Do not drop this guard',
    })
    addReviewComment({
      taskId: 't-2',
      relativePath: 'src/app.ts',
      side: 'new',
      startLine: 1,
      endLine: 1,
      lineText: 'import x',
      body: 'Other task comment',
    })

    expect(reviewCommentsForTask('t-1')).toHaveLength(2)
    expect(reviewCommentsForFile('t-1', 'src/app.ts')).toHaveLength(1)
    expect(reviewCommentsForTask('t-2')).toHaveLength(1)

    updateReviewComment(c1.id, 'Use a clearer name')
    expect(reviewCommentsForFile('t-1', 'src/app.ts')[0].body).toBe('Use a clearer name')

    removeReviewComment(c1.id)
    expect(reviewCommentsForFile('t-1', 'src/app.ts')).toHaveLength(0)
    expect(reviewCommentsForTask('t-1')).toHaveLength(1)
  })

  test('formats comments for chat with @mentions, line numbers, side markers, and code context', () => {
    const c1 = addReviewComment({
      taskId: 't-1',
      relativePath: 'src/lib/auth.ts',
      side: 'new',
      startLine: 42,
      endLine: 42,
      lineText: '  return token',
      body: 'Validate expiry before returning',
    })
    const c2 = addReviewComment({
      taskId: 't-1',
      relativePath: 'src/my file.ts',
      side: 'old',
      startLine: 10,
      endLine: 14,
      lineText: 'if (!ok) throw err',
      body: 'Keep this error check',
    })

    const formatted = formatReviewCommentsForChat([c1, c2])
    expect(formatted).toContain('@src/lib/auth.ts')
    expect(formatted).toContain('L42')
    expect(formatted).toContain('Validate expiry before returning')
    expect(formatted).toContain('@"src/my file.ts"')
    expect(formatted).toContain('L10-L14')
    expect(formatted).toContain('removed')
    expect(formatted).toContain('Keep this error check')
  })
})
