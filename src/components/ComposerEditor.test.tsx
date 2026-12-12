import { describe, test, expect, vi, afterEach } from 'vitest'
import { render, cleanup, fireEvent } from '@solidjs/testing-library'
import { undo, redo } from '@codemirror/commands'
import { ComposerEditor, findMentionRanges, type ComposerEditorHandle } from './ComposerEditor'

afterEach(() => cleanup())

describe('findMentionRanges', () => {
  test('matches quoted and path-like mentions at word boundaries, ignores emails and plain @words', () => {
    const doc = 'check @src/App.tsx and @"My Doc.pdf" email me@x.com ask @john also @.env end'
    expect(findMentionRanges(doc)).toEqual([
      { from: 6, to: 18, path: 'src/App.tsx' },
      { from: 23, to: 36, path: 'My Doc.pdf' },
      { from: 67, to: 72, path: '.env' },
    ])
  })

  test('does not decorate an unquoted mention while the cursor is actively editing it', () => {
    const doc = 'open @src/App.tsx'
    // Cursor at end of token (typing): stays editable plain text
    expect(findMentionRanges(doc, doc.length)).toEqual([])
    // Cursor after trailing space: becomes a chip
    const withSpace = 'open @src/App.tsx '
    expect(findMentionRanges(withSpace, withSpace.length)).toEqual([
      { from: 5, to: 17, path: 'src/App.tsx' },
    ])
  })
})

describe('<ComposerEditor />', () => {
  test('pasting in the middle of multi-line text keeps cursor after pasted text and does not slam scrollTop to bottom', () => {
    let handle!: ComposerEditorHandle
    const onChange = vi.fn()
    const { container } = render(() => (
      <ComposerEditor
        sessionId="s1"
        value={'line 1\nline 2\nline 3\nline 4\nline 5'}
        onChange={onChange}
        ref={h => { handle = h }}
      />
    ))

    const scroller = container.querySelector('.cm-scroller') as HTMLElement
    expect(scroller).toBeTruthy()
    Object.defineProperty(scroller, 'scrollHeight', { value: 800, configurable: true })
    scroller.scrollTop = 10

    // Place caret right after "line 1" (offset 6)
    handle.setSelection(6)
    handle.insertText(' INSERTED\r\nNEXT')

    expect(handle.getValue()).toBe('line 1 INSERTED\nNEXT\nline 2\nline 3\nline 4\nline 5')
    expect(handle.getSelection()).toEqual({ from: 20, to: 20 })
    // Must never unconditionally slam scrollTop to scrollHeight (800)
    expect(scroller.scrollTop).not.toBe(800)
  })

  test('supports full undo and redo across inserts, mention replacements, and preserves per-session history', () => {
    let handle!: ComposerEditorHandle
    const onChange = vi.fn()
    render(() => (
      <ComposerEditor
        sessionId="s1"
        value=""
        onChange={onChange}
        ref={h => { handle = h }}
      />
    ))

    handle.insertText('fix ')
    handle.replaceRange(4, 4, '@src/App.tsx ')
    expect(handle.getValue()).toBe('fix @src/App.tsx ')

    // Switch to another session and back
    handle.switchSession('s2', 'other draft')
    expect(handle.getValue()).toBe('other draft')
    handle.switchSession('s1', 'fix @src/App.tsx ')
    expect(handle.getValue()).toBe('fix @src/App.tsx ')

    // Undo in s1 still restores before the mention insert!
    expect(handle.runCommand(undo)).toBe(true)
    expect(handle.getValue()).toBe('fix ')
    expect(handle.runCommand(redo)).toBe(true)
    expect(handle.getValue()).toBe('fix @src/App.tsx ')
  })

  test('renders inline [data-mention] chips while keeping canonical plain text without ZWS', () => {
    let handle!: ComposerEditorHandle
    const { container } = render(() => (
      <ComposerEditor
        sessionId="s1"
        value='see @src/App.tsx and @"My Doc.pdf" '
        onChange={() => {}}
        ref={h => { handle = h }}
      />
    ))

    const chips = [...container.querySelectorAll<HTMLElement>('[data-mention]')]
    expect(chips.map(c => c.dataset.mention)).toEqual(['src/App.tsx', 'My Doc.pdf'])
    expect(chips.map(c => c.textContent)).toEqual(['App.tsx', 'My Doc.pdf'])
    expect(handle.getValue()).toBe('see @src/App.tsx and @"My Doc.pdf" ')
    expect(handle.getValue()).not.toContain('\u200B')
  })

  test('ignores Enter during IME composition', () => {
    const onKeyDown = vi.fn()
    const { container } = render(() => (
      <ComposerEditor
        sessionId="s1"
        value="nihongo"
        onChange={() => {}}
        onKeyDown={onKeyDown}
      />
    ))
    const cmContent = container.querySelector('.cm-content') as HTMLElement
    fireEvent.keyDown(cmContent, { key: 'Enter', isComposing: true })
    expect(onKeyDown).not.toHaveBeenCalled()
  })
})
