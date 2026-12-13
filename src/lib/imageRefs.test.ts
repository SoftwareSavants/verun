import { describe, test, expect } from 'vitest'
import {
  formatImageRef,
  findImageRefRanges,
  referencedImageIndices,
  removeImageRefAndRenumber,
  parseRichMessageSegments,
} from './imageRefs'

describe('imageRefs', () => {
  test('formats and finds [Image #N] ranges (1-based)', () => {
    expect(formatImageRef(1)).toBe('[Image #1]')
    const text = 'Compare [Image #1] with [Image #2] please'
    expect(findImageRefRanges(text)).toEqual([
      { from: 8, to: 18, index: 1 },
      { from: 24, to: 34, index: 2 },
    ])
    expect([...referencedImageIndices(text)]).toEqual([1, 2])
  })

  test('removes a deleted image reference and renumbers higher references cleanly', () => {
    const text = 'See [Image #1] then [Image #2] and [Image #3]'
    expect(removeImageRefAndRenumber(text, 2)).toBe('See [Image #1] then and [Image #2]')
    expect(removeImageRefAndRenumber('[Image #1] hello', 1)).toBe('hello')
  })

  test('parses both @file mentions and [Image #N] tokens in order', () => {
    const segs = parseRichMessageSegments('Check @src/App.tsx and [Image #1] vs [Image #2]')
    expect(segs).toEqual([
      { type: 'text', value: 'Check ' },
      { type: 'mention', value: 'src/App.tsx' },
      { type: 'text', value: ' and ' },
      { type: 'image', index: 1 },
      { type: 'text', value: ' vs ' },
      { type: 'image', index: 2 },
    ])
  })
})
