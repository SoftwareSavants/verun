import { Component, createEffect, onCleanup } from 'solid-js'
import { MergeView } from '@codemirror/merge'
import { EditorState } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { syntaxHighlighting } from '@codemirror/language'
import { langFromExt, verunTheme } from './CodeEditor'
import { MERGE_OVERRIDE_SPEC } from './DiffEditor'
import { verunHighlightStyle } from './verunHighlightStyle'

/** Two versions of a plan next to each other. */
export const PlanChanges: Component<{ before: string; after: string }> = (props) => {
  let parent: HTMLDivElement | undefined
  const extensions = () => [
    verunTheme,
    EditorView.theme(MERGE_OVERRIDE_SPEC),
    syntaxHighlighting(verunHighlightStyle),
    EditorView.lineWrapping,
    EditorState.readOnly.of(true),
    langFromExt('plan.md') ?? [],
  ]
  createEffect(() => {
    const view = new MergeView({
      a: { doc: props.before, extensions: extensions() },
      b: { doc: props.after, extensions: extensions() },
      parent,
      highlightChanges: true,
      collapseUnchanged: { margin: 3, minSize: 4 },
    })
    onCleanup(() => view.destroy())
  })
  return <div ref={parent} class="h-full overflow-auto" />
}
