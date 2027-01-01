/** Walk backward in the DOM from `node` inside `root` to find the nearest heading text. */
export function findHeadingAboveNode(root: HTMLElement | null, node: Node | null): string | undefined {
  if (!root || !node) return undefined
  let current: Element | null = node.nodeType === Node.ELEMENT_NODE
    ? (node as Element)
    : node.parentElement

  // If the selection itself is inside a heading, return that heading directly.
  const directHeading = current?.closest('h1, h2, h3, h4')
  if (directHeading && root.contains(directHeading)) {
    return directHeading.textContent?.trim() || undefined
  }

  while (current && current !== root) {
    let sibling = current.previousElementSibling
    while (sibling) {
      if (/^H[1-4]$/.test(sibling.tagName)) {
        const text = sibling.textContent?.trim()
        if (text) return text
      }
      const nested = sibling.querySelectorAll('h1, h2, h3, h4')
      if (nested.length > 0) {
        const text = nested[nested.length - 1].textContent?.trim()
        if (text) return text
      }
      sibling = sibling.previousElementSibling
    }
    current = current.parentElement
  }
  return undefined
}
