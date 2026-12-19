import type { OutputItem } from '../types'

/** Safety buffer added after a reported reset boundary so the window has rolled over. */
export const RESET_BUFFER_MS = 60_000

const MONTH_INDEX: Record<string, number> = {
  jan: 1, january: 1,
  feb: 2, february: 2,
  mar: 3, march: 3,
  apr: 4, april: 4,
  may: 5,
  jun: 6, june: 6,
  jul: 7, july: 7,
  aug: 8, august: 8,
  sep: 9, sept: 9, september: 9,
  oct: 10, october: 10,
  nov: 11, november: 11,
  dec: 12, december: 12,
}

const RESET_TIME_RE =
  /\bresets\s+(?:([A-Za-z]{3,9})\s+(\d{1,2})(?:,\s*(\d{4}))?(?:\s+at|\s*,)?\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b(?:\s*\(([^)]+)\))?/i

/**
 * Claude ran out of usage on its account: the CLI reports it as a synthetic
 * assistant message tagged `"error":"rate_limit"` ("You've hit your weekly
 * limit · resets ..."). The text is the fallback when the raw line is gone.
 */
export function isUsageLimit(message: string, raw?: string): boolean {
  if (raw) {
    try {
      if ((JSON.parse(raw) as { error?: unknown }).error === 'rate_limit') return true
    } catch { /* not JSON: fall back to the text */ }
  }
  return /\byou've hit your (\w+ )?limit\b/i.test(message)
}

/** The usage-limit error a session is stuck on, until the user sends something again. */
export function pendingUsageLimit(items: readonly OutputItem[]): string | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i]
    if (item.kind === 'userMessage' || item.kind === 'transcriptUserMessage') return null
    if (item.kind === 'errorMessage') return isUsageLimit(item.message, item.raw) ? item.message : null
  }
  return null
}

function makeFormatter(timeZone?: string): Intl.DateTimeFormat | null {
  try {
    return new Intl.DateTimeFormat('en-US', {
      ...(timeZone ? { timeZone } : {}),
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    })
  } catch {
    return null
  }
}

function zonedParts(fmt: Intl.DateTimeFormat, ms: number) {
  const parts = fmt.formatToParts(new Date(ms))
  const get = (t: string) => Number(parts.find(p => p.type === t)?.value ?? 0)
  const h = get('hour')
  return {
    year: get('year'),
    month: get('month'),
    day: get('day'),
    hour: h === 24 ? 0 : h,
    minute: get('minute'),
  }
}

function wallClockToUtcMs(
  fmt: Intl.DateTimeFormat,
  year: number,
  month: number,
  day: number,
  hour: number,
  minute: number,
): number {
  const targetAsUtc = Date.UTC(year, month - 1, day, hour, minute, 0, 0)
  let guess = targetAsUtc
  for (let i = 0; i < 3; i++) {
    const seen = zonedParts(fmt, guess)
    const seenAsUtc = Date.UTC(seen.year, seen.month - 1, seen.day, seen.hour, seen.minute, 0, 0)
    const diff = targetAsUtc - seenAsUtc
    if (diff === 0) break
    guess += diff
  }
  return guess
}

/**
 * Parse a reset timestamp out of Claude's usage-limit message, e.g.
 * `"You've hit your 5-hour limit · resets 9:20pm (Africa/Nouakchott)"` or
 * `"You've hit your weekly limit · resets Oct 18 at 5pm (UTC)"`.
 * Returns epoch milliseconds (without safety buffer), or `null` if unparseable.
 */
export function parseUsageLimitResetMs(message: string, nowMs = Date.now()): number | null {
  const m = RESET_TIME_RE.exec(message)
  if (!m) return null
  const [, monthStr, dayStr, yearStr, hourStr, minStr, ampm, tzRaw] = m
  const hour12 = Number(hourStr)
  const minute = minStr ? Number(minStr) : 0
  if (hour12 < 1 || hour12 > 12 || minute < 0 || minute > 59) return null
  const hour24 = (hour12 % 12) + (ampm.toLowerCase() === 'pm' ? 12 : 0)

  const tz = tzRaw?.trim()
  const fmt = makeFormatter(tz) ?? makeFormatter()
  if (!fmt) return null
  const nowParts = zonedParts(fmt, nowMs)

  if (monthStr && dayStr) {
    const month = MONTH_INDEX[monthStr.toLowerCase()]
    const day = Number(dayStr)
    if (!month || day < 1 || day > 31) return null
    const explicitYear = yearStr ? Number(yearStr) : null
    const year = explicitYear ?? nowParts.year
    let candidate = wallClockToUtcMs(fmt, year, month, day, hour24, minute)
    if (explicitYear == null && candidate <= nowMs) {
      candidate = wallClockToUtcMs(fmt, year + 1, month, day, hour24, minute)
    }
    return candidate
  }

  let candidate = wallClockToUtcMs(fmt, nowParts.year, nowParts.month, nowParts.day, hour24, minute)
  if (candidate <= nowMs) {
    const next = new Date(Date.UTC(nowParts.year, nowParts.month - 1, nowParts.day + 1))
    candidate = wallClockToUtcMs(
      fmt,
      next.getUTCFullYear(),
      next.getUTCMonth() + 1,
      next.getUTCDate(),
      hour24,
      minute,
    )
  }
  return candidate
}

/**
 * Resolve when a session should wake up after hitting a usage limit (epoch ms,
 * including `RESET_BUFFER_MS`). Prefers the reset timestamp embedded in the
 * error text itself because the account's latest `rate_limit_event` can belong
 * to a different window (e.g. a 7-day limit when the user hit the 5-hour cap).
 */
export function usageLimitResetAtMs(
  message: string,
  rateLimitResetsAtSec?: number | null,
  nowMs = Date.now(),
): number | null {
  const parsed = parseUsageLimitResetMs(message, nowMs)
  if (parsed != null && parsed > nowMs) return parsed + RESET_BUFFER_MS
  if (rateLimitResetsAtSec != null && rateLimitResetsAtSec * 1000 > nowMs) {
    return rateLimitResetsAtSec * 1000 + RESET_BUFFER_MS
  }
  return null
}
