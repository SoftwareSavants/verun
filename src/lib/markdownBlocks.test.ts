import { afterEach, describe, expect, test } from 'vitest'
import changelog from '../../CHANGELOG.md?raw'
import readme from '../../README.md?raw'
import notes from '../../CLAUDE.md?raw'
import { Editor } from '@tiptap/core'
import { openMarkdownBlocks } from './markdownBlocks'
import { markdownExtensions } from './markdownExtensions'
// Sets up the marked that everything shares, which must not reach the editor.
import './markdown'

let editor: Editor | undefined
afterEach(() => editor?.destroy())

function open(source: string) {
  const ed = new Editor({ extensions: markdownExtensions(() => '') })
  editor = ed
  const blocks = openMarkdownBlocks(source, ed.markdown!)
  ed.commands.setContent(blocks.content)
  blocks.track(ed.state.doc)
  return {
    editor: ed,
    types: () => ed.getJSON().content!.map(n => n.type),
    typeAfter: (found: string, text: string) => {
      let at = -1
      ed.state.doc.descendants((node, pos) => {
        const i = node.isText ? node.text!.indexOf(found) : -1
        if (at < 0 && i >= 0) at = pos + i + found.length
      })
      expect(at).toBeGreaterThan(0)
      ed.view.dispatch(ed.state.tr.insertText(text, at))
    },
    source: () => blocks.serialize(ed.state.doc),
  }
}

const TRICKY = `---
title: "Plan"
tags: [a, b]
---

Setext heading
==============
Straight after, with snake_case and a*b.
Soft line break, and a hard one
here. ![logo](./logo.png)

* star list
* with **bold** and __also bold__
    * four spaces deep

1) one
2) two

| a | b |
|---|:-:|
| 1 | 2 |

<details>
<summary>More</summary>

Hidden *text*

</details>

<!-- a comment -->

See [the docs][docs] and a note[^1].

[docs]: https://example.com "Docs"
[^1]: The note.

~~~ts title="x.ts"
const a = '\`\`\`'
~~~

- [ ] todo
- [x] done


***

Last paragraph`

describe('markdown blocks', () => {
  test.each([
    ['everything at once', TRICKY],
    ['windows line endings', '# A\r\n\r\ntext\r\nmore\r\n'],
    ['mixed line endings', '# A\r\n\ntext\r\nmore\n'],
    ['blank lines around it', '\n\n# A\n\n\n\ntext\n\n\n'],
    ['tabs', '# A\n\n\tcode\n\n-\ttabbed item\n'],
    ['nothing', ''],
    ['the changelog', changelog],
    ['the readme', readme],
    ['the project notes', notes],
  ])('opening changes nothing: %s', (_, source) => {
    expect(open(source).source()).toBe(source)
  })

  test('an edit changes its own block only', () => {
    const doc = open(TRICKY)
    doc.typeAfter('Last paragraph', ' edited')
    expect(doc.source()).toBe(TRICKY.replace('Last paragraph', 'Last paragraph edited'))
  })

  test('an edited heading stays attached to the text below it', () => {
    const doc = open('intro\n\n## A\ntext\n')
    doc.typeAfter('A', '!')
    expect(doc.source()).toBe('intro\n\n## A!\ntext\n')
  })

  test('blocks right under each other do not merge when one changes kind', () => {
    const doc = open('## A\ntext\n')
    doc.editor.chain().setTextSelection(1).setParagraph().run()
    expect(doc.source()).toBe('A\n\ntext\n')
  })

  test('new and removed blocks leave the others alone', () => {
    const doc = open('* a\n* b\n\n***\n\n__x__\n')
    doc.editor.commands.insertContentAt(0, {
      type: 'heading',
      attrs: { level: 1 },
      content: [{ type: 'text', text: 'New' }],
    })
    expect(doc.source()).toBe('# New\n\n* a\n* b\n\n***\n\n__x__\n')
    doc.editor.state.doc.forEach((node, pos) => {
      if (node.type.name === 'horizontalRule') {
        doc.editor.commands.deleteRange({ from: pos, to: pos + node.nodeSize })
      }
    })
    expect(doc.source()).toBe('# New\n\n* a\n* b\n\n__x__\n')
  })

  test('what it has no node for is kept as it is', () => {
    expect(open('![a](b.png)\n\n<b>x</b>\n\ntext\n').types()).toContain('rawMarkdown')
    expect(open('---\na: 1\n---\n\ntext\n').types()).toEqual(['rawMarkdown', 'paragraph'])
  })

  test('ordinary markdown is editable', () => {
    const source = '# A\n\ntext with **bold**, `code` and [link](https://a.b)\nnext line\n\n- a\n  - b\n\n1. x\n\n> q\n\n```ts\nx\n```\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n- [ ] t\n'
    expect(open(source).types()).not.toContain('rawMarkdown')
  })

  test('loose lists, and plain and checkbox items in one list, are editable', () => {
    const source = '- a\n\n- b\n\ntext\n\n- [x] done\n- [ ] open\n- plain\n  - [ ] nested\n'
    const doc = open(source)
    expect(doc.types()).toEqual(['bulletList', 'paragraph', 'taskList', 'bulletList', 'paragraph'])
    expect(doc.source()).toBe(source)
    doc.typeAfter('open', '!')
    expect(doc.source()).toBe(source.replace('open', 'open!'))
  })

  test('a file that was empty gets a final newline', () => {
    const doc = open('')
    doc.editor.commands.insertContent('hello')
    expect(doc.source()).toBe('hello\n')
  })
})
