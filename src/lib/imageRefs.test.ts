import { describe, test, expect } from 'vitest'
import {
  formatImageRef,
  findImageRefRanges,
  referencedImageIndices,
  removeImageRefAndRenumber,
  syncRemovedImageRefs,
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

  test('preserves code indentation and multi-space alignment when removing an image ref', () => {
    const code = 'Fix [Image #1] in:\n```ts\n  function foo() {\n    return  42\n  }\n```'
    expect(removeImageRefAndRenumber(code, 1)).toBe(
      'Fix in:\n```ts\n  function foo() {\n    return  42\n  }\n```'
    )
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

  test('syncRemovedImageRefs removes images whose inline markers were deleted and renumbers remaining markers', () => {
    const img1 = { hash: 'h1', mimeType: 'image/png', name: 'a.png', size: 10 }
    const img2 = { hash: 'h2', mimeType: 'image/png', name: 'b.png', size: 20 }
    const pdf = { hash: 'h3', mimeType: 'application/pdf', name: 'doc.pdf', size: 30 }

    const res = syncRemovedImageRefs(
      'Check [Image #1] and [Image #2] please',
      'Check  and [Image #2] please',
      [img1, pdf, img2],
    )
    expect(res.changed).toBe(true)
    expect(res.attachments).toEqual([pdf, img2])
    expect(res.text).toBe('Check  and [Image #1] please')

    // Deleting the last image removes it cleanly
    const res2 = syncRemovedImageRefs('Look [Image #1] ', 'Look  ', [img2])
    expect(res2.changed).toBe(true)
    expect(res2.attachments).toEqual([])
    expect(res2.text).toBe('Look  ')

    // Unreferenced image attachments that were never in prevText are left alone
    const res3 = syncRemovedImageRefs('hello', 'hello world', [img1])
    expect(res3.changed).toBe(false)
    expect(res3.attachments).toEqual([img1])
    expect(res3.text).toBe('hello world')
  })
})
