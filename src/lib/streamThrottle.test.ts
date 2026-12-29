import { describe, expect, test } from 'vitest'
import { streamRenderInterval } from './streamThrottle'

describe('streamRenderInterval', () => {
  test('short replies re-render every frame', () => {
    expect(streamRenderInterval(0)).toBe(0)
    expect(streamRenderInterval(7_999)).toBe(0)
  })

  test('long replies re-render less often as they grow', () => {
    expect(streamRenderInterval(8_000)).toBe(100)
    expect(streamRenderInterval(31_999)).toBe(100)
    expect(streamRenderInterval(32_000)).toBe(250)
    expect(streamRenderInterval(1_000_000)).toBe(250)
  })
})
