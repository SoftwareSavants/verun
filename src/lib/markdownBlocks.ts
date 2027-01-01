import { Marked, type Token, type Tokens } from 'marked'
import { Node as TipTapNode, type JSONContent } from '@tiptap/core'
import type { MarkdownManager } from '@tiptap/markdown'
import type { Node as ProseMirrorNode } from '@tiptap/pm/model'

// Editing markdown without rewriting it.
//
// A rich text editor only knows its own document, and turning that back into
// markdown reformats everything and drops what it has no node for: front
// matter, HTML, images, footnotes. So the source is cut into its top-level
// blocks, each of which is one node in the editor. On the way out a block that
// was not touched is its source, byte for byte, and only the others are written
// anew. A block that would not survive being written anew is a `rawMarkdown`
// node, which shows it and keeps it as it is.

const RAW = 'rawMarkdown'
const FRONT_MATTER = /^(---|\+\+\+)[ \t]*\n(?:[\s\S]*?\n)?\1[ \t]*(?:\n|$)/

interface Block {
  text: string
  /** The blank lines after it. */
  gap: string
}

export interface MarkdownBlocks {
  content: JSONContent
  /** Call with the editor's document right after `content` was put in it. */
  track: (doc: ProseMirrorNode) => void
  serialize: (doc: ProseMirrorNode) => string
}

const plain = new Marked({ gfm: true })

export const RawMarkdown = TipTapNode.create<{ render: (source: string) => string }>({
  name: RAW,
  group: 'block',
  atom: true,
  selectable: true,
  addOptions: () => ({ render: () => '' }),
  addAttributes: () => ({ source: { default: '', rendered: false } }),
  parseHTML: () => [{
    tag: 'div[data-raw-markdown]',
    getAttrs: el => ({ source: el.getAttribute('data-raw-markdown') ?? '' }),
  }],
  renderHTML: ({ node }) => ['div', { 'data-raw-markdown': node.attrs.source }],
  renderMarkdown: node => node.attrs?.source ?? '',
  addNodeView() {
    return ({ node }) => {
      const source: string = node.attrs.source
      const dom = document.createElement('div')
      dom.className = 'md-raw-block'
      dom.title = 'Kept as it is. Switch to Source to edit it.'
      const html = FRONT_MATTER.test(source) ? '' : this.options.render(source)
      dom.innerHTML = html
      if (!dom.textContent?.trim() && !dom.querySelector('img, video, audio, hr, input')) {
        const pre = document.createElement('pre')
        pre.textContent = source
        dom.replaceChildren(pre)
      }
      return { dom }
    }
  },
})

export function openMarkdownBlocks(source: string, manager: MarkdownManager): MarkdownBlocks {
  const crlf = source.includes('\r\n') && !/(^|[^\r])\n/.test(source)
  const text = crlf ? source.replace(/\r\n/g, '\n') : source
  const { lead, blocks, definitions } = split(text)
  const nodes = blocks.map(block => toNode(block.text, definitions, manager))
  let originals: ProseMirrorNode[] = []

  return {
    content: { type: 'doc', content: nodes.length > 0 ? nodes : [{ type: 'paragraph' }] },
    track: (doc) => {
      originals = childrenOf(doc).slice(0, blocks.length)
    },
    serialize: (doc) => {
      const out = lead + write(childrenOf(doc), originals, blocks, manager)
      return crlf ? out.replace(/\n/g, '\r\n') : out
    },
  }
}

function childrenOf(doc: ProseMirrorNode): ProseMirrorNode[] {
  return Array.from({ length: doc.childCount }, (_, i) => doc.child(i))
}

function split(text: string): { lead: string; blocks: Block[]; definitions: string } {
  const blocks: Block[] = []
  let lead = ''
  let definitions = ''
  const add = (raw: string) => {
    const body = raw.replace(/\n+$/, '')
    if (body.trim()) blocks.push({ text: body, gap: raw.slice(body.length) })
    else if (blocks.length > 0) blocks[blocks.length - 1].gap += raw
    else lead += raw
  }

  const frontMatter = FRONT_MATTER.exec(text)?.[0] ?? ''
  add(frontMatter)
  const body = text.slice(frontMatter.length)
  const tokens: Token[] = plain.lexer(body)
  // marked tidies up some whitespace. Rather than lose it, keep the lot as it is.
  if (tokens.map(token => token.raw).join('') !== body) {
    add(body)
    return { lead, blocks, definitions }
  }
  for (const token of tokens) {
    if (token.type === 'def') definitions += `\n\n${token.raw.trim()}`
    for (const raw of isList(token) ? splitByKind(token) : [token.raw]) add(raw)
  }
  return { lead, blocks, definitions }
}

function isList(token: Token): token is Tokens.List {
  return token.type === 'list'
}

/** Checkboxes and plain items are lists of their own in the editor. */
function splitByKind(list: Tokens.List): string[] {
  const parts: string[] = []
  list.items.forEach((item, i) => {
    if (i > 0 && !!item.task === !!list.items[i - 1].task) parts[parts.length - 1] += item.raw
    else parts.push(item.raw)
  })
  const joined = parts.join('')
  if (!list.raw.startsWith(joined)) return [list.raw]
  // The last item comes without the newline after it.
  parts[parts.length - 1] += list.raw.slice(joined.length)
  return parts
}

function toNode(text: string, definitions: string, manager: MarkdownManager): JSONContent {
  const raw: JSONContent = { type: RAW, attrs: { source: text } }
  if (FRONT_MATTER.test(text)) return raw
  const html = plain.parse(text + definitions, { async: false })
  // Nothing to show: a link definition or a comment.
  if (!html.replace(/<!--[\s\S]*?-->/g, '').trim()) return raw
  try {
    const nodes = manager.parse(text).content ?? []
    if (nodes.length !== 1) return raw
    const rewritten = plain.parse(writeNode(nodes[0], manager) + definitions, { async: false })
    return sameHtml(html, rewritten) ? nodes[0] : raw
  } catch {
    return raw
  }
}

/** The blank lines between list items may go, which only changes the spacing. */
function sameHtml(a: string, b: string): boolean {
  const tidy = (html: string) => html
    .replace(/>\s+</g, '><')
    .replace(/(<li>(?:<input[^>]*>)?)\s*<p>(<input[^>]*>)?\s*/g, '$1$2')
    .replace(/<\/p>(?=<\/li>|<[uo]l)/g, '')
    .replace(/(<input[^>]*>)\s+/g, '$1')
    .trim()
  return tidy(a) === tidy(b)
}

function writeNode(node: JSONContent, manager: MarkdownManager): string {
  if (node.type === RAW) return node.attrs?.source ?? ''
  // What an empty paragraph is written as means nothing outside the editor.
  if (node.type === 'paragraph' && !node.content?.length) return ''
  return manager.serialize({ type: 'doc', content: [node] }).replace(/^\n+|\s+$/g, '')
}

function write(
  nodes: ProseMirrorNode[],
  originals: ProseMirrorNode[],
  blocks: Block[],
  manager: MarkdownManager,
): string {
  const from = match(nodes, originals)
  const written = nodes
    .map((node, i) => {
      const at = from[i]
      const original = at === undefined ? undefined : originals[at]
      return {
        at,
        sameKind: node.type === original?.type,
        text: at !== undefined && original && node.eq(original)
          ? blocks[at].text
          : writeNode(node.toJSON() as JSONContent, manager),
      }
    })
    .filter(block => block.text !== '')

  let out = ''
  written.forEach((block, i) => {
    out += block.text
    const next = written[i + 1]
    if (!next) return
    const gap = block.at !== undefined && next.at === block.at + 1 ? blocks[block.at].gap : ''
    // Blocks right under each other may become one when either changes kind.
    const safe = gap.length > 1 || (gap !== '' && block.sameKind && next.sameKind)
    out += safe ? gap : '\n\n'
  })
  if (!out) return ''
  return out + (blocks.length > 0 ? blocks[blocks.length - 1].gap : '\n')
}

/**
 * Which original each node comes from: the same one where there is one, and
 * between those, the one it was most likely edited from.
 */
function match(nodes: ProseMirrorNode[], originals: ProseMirrorNode[]): (number | undefined)[] {
  const from = new Array<number | undefined>(nodes.length).fill(undefined)
  let start = 0
  while (start < nodes.length && start < originals.length && nodes[start].eq(originals[start])) {
    from[start] = start
    start++
  }
  let end = nodes.length
  let originalEnd = originals.length
  while (end > start && originalEnd > start && nodes[end - 1].eq(originals[originalEnd - 1])) {
    from[--end] = --originalEnd
  }

  // What is left is around the edits. Take every original that turns up again.
  let next = start
  for (let i = start; i < end; i++) {
    for (let j = next; j < originalEnd; j++) {
      if (!nodes[i].eq(originals[j])) continue
      from[i] = j
      next = j + 1
      break
    }
  }

  // As many nodes as originals between two matches: they were edited in place.
  for (let runStart = start; runStart < end; runStart++) {
    if (from[runStart] !== undefined) continue
    let runEnd = runStart
    while (runEnd < end && from[runEnd] === undefined) runEnd++
    const before = runStart === 0 ? -1 : from[runStart - 1]!
    const after = runEnd === nodes.length ? originals.length : from[runEnd]!
    if (after - before - 1 === runEnd - runStart) {
      for (let i = runStart; i < runEnd; i++) from[i] = before + 1 + i - runStart
    }
    runStart = runEnd
  }
  return from
}
