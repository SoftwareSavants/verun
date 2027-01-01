import { beforeEach, describe, expect, test } from 'vitest'
import { editPlan, planApproved, planChangesFrom, planEditsNote, planIsEdited, planReview, planSentBack, receivePlan } from './planReview'

describe('plan review', () => {
  beforeEach(() => planApproved('s1'))

  test('the same plan shown again keeps the edits, and another one drops them', () => {
    receivePlan('s1', 'a')
    expect(planIsEdited('s1')).toBe(false)
    editPlan('s1', 'a!')
    receivePlan('s1', 'a')
    expect(planReview('s1')!.edited).toBe('a!')
    expect(planChangesFrom(planReview('s1')!)).toBe('a')
    receivePlan('s1', 'b')
    expect(planIsEdited('s1')).toBe(false)
    expect(planChangesFrom(planReview('s1')!)).toBeUndefined()
  })

  test('a revised plan is compared with the one that was sent back, edits included', () => {
    receivePlan('s1', 'a')
    editPlan('s1', 'a!')
    planSentBack('s1')
    receivePlan('s1', 'b')
    expect(planChangesFrom(planReview('s1')!)).toBe('a!')
    planApproved('s1')
    receivePlan('s1', 'c')
    expect(planChangesFrom(planReview('s1')!)).toBeUndefined()
  })

  test('the agent is told about edits only when there are some', () => {
    receivePlan('s1', 'a')
    expect(planEditsNote(planReview('s1'), '/p.md')).toBe('')
    editPlan('s1', 'a!')
    expect(planEditsNote(planReview('s1'), '/p.md')).toContain('/p.md')
    expect(planEditsNote(planReview('s1'), null)).toContain('a!')
  })
})
