/** Minimum delay, in ms, between two markdown re-renders of a reply that is
 *  still streaming and is `length` characters long. 0 means every frame.
 *
 *  Each re-render parses and sanitises the whole text and swaps the whole
 *  `innerHTML`, so per-frame rendering is quadratic over a long reply. Short
 *  replies keep the per-frame cadence; long ones trade a little smoothness for
 *  a bounded cost. The finished message always renders immediately. */
export function streamRenderInterval(length: number): number {
  if (length >= 32_000) return 250
  if (length >= 8_000) return 100
  return 0
}
