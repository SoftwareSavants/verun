import { parseMentions } from './mentions'

export interface ImageRefRange {
  from: number
  to: number
  /** 1-based image number (matches `[Image #1]`, `[Image #2]`, ...). */
  index: number
}

export type RichMessageSegment =
  | { type: 'text'; value: string }
  | { type: 'mention'; value: string }
  | { type: 'image'; index: number }

const IMAGE_REF_RE = /\[Image #([1-9]\d*)\]/g

export function formatImageRef(index: number): string {
  return `[Image #${index}]`
}

export function findImageRefRanges(text: string): ImageRefRange[] {
  const ranges: ImageRefRange[] = []
  for (const m of text.matchAll(IMAGE_REF_RE)) {
    const from = m.index!
    const to = from + m[0].length
    const index = Number.parseInt(m[1], 10)
    if (Number.isFinite(index) && index >= 1) {
      ranges.push({ from, to, index })
    }
  }
  return ranges
}

export function referencedImageIndices(text: string): Set<number> {
  const set = new Set<number>()
  for (const r of findImageRefRanges(text)) set.add(r.index)
  return set
}

/**
 * Remove all occurrences of `[Image #removedIndex]` (cleaning up redundant
 * adjacent spaces) and decrement any `[Image #M]` with `M > removedIndex` so
 * inline references stay contiguous with the remaining image attachments.
 */
export function removeImageRefAndRenumber(text: string, removedIndex: number): string {
  const stripped = text.replace(IMAGE_REF_RE, (full, numStr: string) => {
    const n = Number.parseInt(numStr, 10)
    if (n === removedIndex) return ''
    if (n > removedIndex) return formatImageRef(n - 1)
    return full
  })
  return stripped
    .replace(/[ \t]{2,}/g, ' ')
    .replace(/^ +/, '')
    .replace(/ +\n/g, '\n')
    .replace(/\n +/g, '\n')
}

/**
 * Split a user message into plain text, `@file` mentions, and `[Image #N]`
 * inline image tokens in order.
 */
export function parseRichMessageSegments(text: string): RichMessageSegment[] {
  const out: RichMessageSegment[] = []
  for (const seg of parseMentions(text)) {
    if (seg.type === 'mention') {
      out.push(seg)
      continue
    }
    let last = 0
    for (const r of findImageRefRanges(seg.value)) {
      if (r.from > last) {
        out.push({ type: 'text', value: seg.value.slice(last, r.from) })
      }
      out.push({ type: 'image', index: r.index })
      last = r.to
    }
    if (last < seg.value.length) {
      out.push({ type: 'text', value: seg.value.slice(last) })
    }
  }
  return out
}
