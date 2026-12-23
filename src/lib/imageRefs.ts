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
  const ranges = findImageRefRanges(text)
  if (ranges.length === 0) return text
  let out = ''
  let cursor = 0
  for (const r of ranges) {
    if (r.index === removedIndex) {
      let before = text.slice(cursor, r.from)
      let nextCursor = r.to
      const charBefore = before.length > 0 ? before[before.length - 1] : (out.length > 0 ? out[out.length - 1] : '')
      const charAfter = text[nextCursor] ?? ''
      if (charBefore === ' ' && charAfter === ' ') {
        nextCursor += 1
      } else if ((charBefore === '' || charBefore === '\n') && charAfter === ' ') {
        nextCursor += 1
      } else if (charBefore === ' ' && (charAfter === '' || charAfter === '\n')) {
        if (before.length > 0) before = before.slice(0, -1)
        else if (out.endsWith(' ')) out = out.slice(0, -1)
      }
      out += before
      cursor = nextCursor
    } else if (r.index > removedIndex) {
      out += text.slice(cursor, r.from) + formatImageRef(r.index - 1)
      cursor = r.to
    } else {
      out += text.slice(cursor, r.to)
      cursor = r.to
    }
  }
  out += text.slice(cursor)
  return out
}

/**
 * Compare `prevText` and `nextText` for deleted `[Image #N]` inline markers.
 * Any image index present in `prevText` and absent in `nextText` is removed
 * from `attachments` (leaving non-image attachments and any unreferenced
 * images intact), and surviving `[Image #M]` markers in `nextText` are
 * renumbered to stay contiguous with the remaining image list.
 */
export function syncRemovedImageRefs<T extends { mimeType: string }>(
  prevText: string,
  nextText: string,
  attachments: T[],
): { text: string; attachments: T[]; changed: boolean } {
  const prevRefs = referencedImageIndices(prevText)
  if (prevRefs.size === 0) return { text: nextText, attachments, changed: false }
  const nextRefs = referencedImageIndices(nextText)
  const removed = new Set<number>()
  for (const idx of prevRefs) {
    if (!nextRefs.has(idx)) removed.add(idx)
  }
  if (removed.size === 0) return { text: nextText, attachments, changed: false }

  let oldImgNum = 0
  let newImgNum = 0
  const renumberMap = new Map<number, number>()
  const nextAttachments: T[] = []
  let removedAny = false

  for (const att of attachments) {
    if (!att.mimeType.startsWith('image/')) {
      nextAttachments.push(att)
      continue
    }
    oldImgNum++
    if (removed.has(oldImgNum)) {
      removedAny = true
      continue
    }
    newImgNum++
    renumberMap.set(oldImgNum, newImgNum)
    nextAttachments.push(att)
  }

  if (!removedAny) return { text: nextText, attachments, changed: false }

  const renumbered = nextText.replace(IMAGE_REF_RE, (full, numStr: string) => {
    const n = Number.parseInt(numStr, 10)
    const mapped = renumberMap.get(n)
    return mapped !== undefined && mapped !== n ? formatImageRef(mapped) : full
  })
  return { text: renumbered, attachments: nextAttachments, changed: true }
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
