import type { Extensions } from '@tiptap/core'
import StarterKit from '@tiptap/starter-kit'
import { TaskList } from '@tiptap/extension-task-list'
import { TaskItem } from '@tiptap/extension-task-item'
import { TableKit } from '@tiptap/extension-table'
import { Markdown } from '@tiptap/markdown'
import { RawMarkdown } from './markdownBlocks'

/** What the markdown editor can edit. `render` shows the blocks it can't. */
export function markdownExtensions(render: (source: string) => string): Extensions {
  return [
    StarterKit.configure({
      link: { openOnClick: false, autolink: true, linkOnPaste: true },
    }),
    TaskList,
    TaskItem.configure({ nested: true }),
    TableKit.configure({ table: { resizable: false } }),
    RawMarkdown.configure({ render }),
    // It starts from the options of the app's own marked, where a line break in
    // the source is one on screen. Here it is just a line break in the source.
    Markdown.configure({ markedOptions: { gfm: true, breaks: false } }),
  ]
}
