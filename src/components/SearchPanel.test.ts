import { describe, test, expect } from 'vitest'
import { EditorState } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { search, openSearchPanel } from '@codemirror/search'
import { createSearchPanel } from './SearchPanel'

describe('SearchPanel', () => {
  test('updates match count immediately while typing and handles invalid regex without throwing', () => {
    const parent = document.createElement('div')
    document.body.appendChild(parent)
    const view = new EditorView({
      state: EditorState.create({
        doc: 'alpha beta alpha gamma',
        extensions: [search({ createPanel: createSearchPanel })],
      }),
      parent,
    })

    openSearchPanel(view)
    const searchInput = parent.querySelector<HTMLInputElement>('.vsc-input')!
    const matchInfo = parent.querySelector<HTMLElement>('.vsc-match-info')!
    const regexBtn = parent.querySelector<HTMLButtonElement>('button[title*="Regular Expression"]')!

    searchInput.value = 'alpha'
    searchInput.dispatchEvent(new Event('input', { bubbles: true }))
    expect(matchInfo.textContent).toMatch(/2/)

    // Enable regex mode and enter an incomplete regex
    regexBtn.click()
    searchInput.value = 'foo('
    expect(() => {
      searchInput.dispatchEvent(new Event('input', { bubbles: true }))
    }).not.toThrow()
    expect(matchInfo.textContent).toBe('Invalid regex')

    view.destroy()
    parent.remove()
  })
})
