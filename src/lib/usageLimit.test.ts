import { describe, expect, test } from 'vitest'
import { isUsageLimit, pendingUsageLimit, parseUsageLimitResetMs, usageLimitResetAtMs, RESET_BUFFER_MS } from './usageLimit'
import type { OutputItem } from '../types'

const limitRaw = JSON.stringify({ type: 'assistant', error: 'rate_limit', isApiErrorMessage: true })
const limit: OutputItem = { kind: 'errorMessage', message: "You've hit your weekly limit · resets Oct 18 at 5pm (UTC)", raw: limitRaw }

describe('usage limit', () => {
  test('a rate_limit API error is a usage limit, other errors are not', () => {
    expect(isUsageLimit(limit.kind === 'errorMessage' ? limit.message : '', limitRaw)).toBe(true)
    expect(isUsageLimit("You've hit your limit · resets 3pm")).toBe(true)
    expect(isUsageLimit('Prompt is too long', JSON.stringify({ error: 'invalid_request' }))).toBe(false)
    expect(isUsageLimit('API Error: 529 overloaded')).toBe(false)
  })

  test('the limit stands until the user sends something again', () => {
    const user: OutputItem = { kind: 'transcriptUserMessage', text: 'go on' } as OutputItem
    expect(pendingUsageLimit([user, limit])).toBe(limit.kind === 'errorMessage' && limit.message)
    expect(pendingUsageLimit([user, limit, { kind: 'system', text: 'x' }])).toBeTruthy()
    expect(pendingUsageLimit([limit, user])).toBeNull()
    expect(pendingUsageLimit([user, { kind: 'errorMessage', message: 'Prompt is too long' }])).toBeNull()
    expect(pendingUsageLimit([])).toBeNull()
  })

  test('parses reset timestamps from Claude usage-limit error messages with timezone and rollover', () => {
    // 2026-12-17T17:40:00Z — Africa/Nouakchott is UTC+0
    const now = Date.UTC(2026, 11, 17, 17, 40, 0)
    expect(parseUsageLimitResetMs("You've hit your 5-hour limit · resets 9:20pm (Africa/Nouakchott)", now))
      .toBe(Date.UTC(2026, 11, 17, 21, 20, 0))

    // Time earlier today rolls forward to tomorrow
    const late = Date.UTC(2026, 11, 17, 22, 30, 0)
    expect(parseUsageLimitResetMs("You've hit your 5-hour limit · resets 2:15am (UTC)", late))
      .toBe(Date.UTC(2026, 11, 18, 2, 15, 0))

    // Explicit month & day
    const octNow = Date.UTC(2026, 9, 15, 10, 0, 0)
    expect(parseUsageLimitResetMs("You've hit your weekly limit · resets Oct 18 at 5pm (UTC)", octNow))
      .toBe(Date.UTC(2026, 9, 18, 17, 0, 0))
  })

  test('usageLimitResetAtMs prefers parsed error reset time over weekly rate-limit info and adds safety buffer', () => {
    const now = Date.UTC(2026, 11, 17, 17, 40, 0)
    const fourDaysOutSec = Math.floor(Date.UTC(2026, 11, 21, 18, 0, 0) / 1000)
    // Prefers the 5-hour error text (9:20pm) over a 4-day weekly resetsAt
    expect(usageLimitResetAtMs("You've hit your 5-hour limit · resets 9:20pm (Africa/Nouakchott)", fourDaysOutSec, now))
      .toBe(Date.UTC(2026, 11, 17, 21, 20, 0) + RESET_BUFFER_MS)
    // Falls back to rateLimitResetsAtSec when error text has no time
    expect(usageLimitResetAtMs("You've hit your limit", fourDaysOutSec, now))
      .toBe(fourDaysOutSec * 1000 + RESET_BUFFER_MS)
    // Returns null if neither yields a future timestamp
    expect(usageLimitResetAtMs("You've hit your limit", null, now)).toBeNull()
  })
})
