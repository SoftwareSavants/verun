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
    expect(chips.map(c => c.querySelector('.cm-verun-chip-name')?.textContent)).toEqual(['App.tsx', 'My Doc.pdf'])
    expect(chips[0].querySelector('.cm-verun-chip-dir')?.textContent).toBe('src/')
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

  test('after unmount and remount with cached session state, typing still fires the new onChange (prevents stuck placeholder)', () => {
    const onChange1 = vi.fn()
    const first = render(() => (
      <ComposerEditor
        sessionId="s-remount-a"
        value=""
        onChange={onChange1}
      />
    ))
    // Unmounting saves "s-remount-a" (empty doc) into the module-level sessionStateCache
    first.unmount()

    let handle2!: ComposerEditorHandle
    const onChange2 = vi.fn()
    render(() => (
      <ComposerEditor
        sessionId="s-remount-b"
        value="other"
        onChange={onChange2}
        ref={h => { handle2 = h }}
      />
    ))
    // Switching from another session into the cached "s-remount-a" restores from sessionStateCache;
    // the restored EditorState must bind updateListener to onChange2, NOT stale onChange1.
    handle2.switchSession('s-remount-a', '')
    handle2.insertText('dkaiwdka')
    expect(onChange2).toHaveBeenCalledWith('dkaiwdka')
    expect(onChange1).not.toHaveBeenCalled()
  })

  test('renders inline [data-image-ref] badges with thumbnails and remove button while keeping canonical [Image #N] text', () => {
    let handle!: ComposerEditorHandle
    const onRemoveImage = vi.fn()
    const { container } = render(() => (
      <ComposerEditor
        sessionId="s-img"
        value="Look at [Image #1] and [Image #2]"
        images={[
          { hash: 'h1', mimeType: 'image/png', name: 'before.png', size: 100 },
          { hash: 'h2', mimeType: 'image/png', name: 'after.png', size: 200 },
        ]}
        onChange={() => {}}
        onRemoveImage={onRemoveImage}
        ref={h => { handle = h }}
      />
    ))

    const badges = [...container.querySelectorAll<HTMLElement>('[data-image-ref]')]
    expect(badges.map(b => b.dataset.imageRef)).toEqual(['1', '2'])
    expect(badges[0].textContent).toContain('Image #1')
    expect(badges[1].textContent).toContain('Image #2')
    expect(handle.getValue()).toBe('Look at [Image #1] and [Image #2]')

    const removeBtn = badges[0].querySelector('.cm-verun-chip-remove') as HTMLButtonElement
    expect(removeBtn).toBeTruthy()
    fireEvent.click(removeBtn)
    expect(onRemoveImage).toHaveBeenCalledWith(1)
  })

  test('uses drawSelection() cursor layer and resets caret & scroll to 0 when cleared on send', () => {
    let handle!: ComposerEditorHandle
    const { container } = render(() => (
      <ComposerEditor
        sessionId="s-caret"
        value="Okay great he said done he thinks let's see"
        onChange={() => {}}
        ref={h => { handle = h }}
      />
    ))

    // drawSelection() mounts a dedicated .cm-cursorLayer and hides WebKit's native
    // contenteditable caret (which otherwise leaves a ghost caret at the old X offset on clear).
    expect(container.querySelector('.cm-cursorLayer')).toBeTruthy()

    const scroller = container.querySelector('.cm-scroller') as HTMLElement
    scroller.scrollTop = 40
    handle.setSelection(43)
    handle.setValue('', { moveCursorToEnd: false })

    expect(handle.getValue()).toBe('')
    expect(handle.getSelection()).toEqual({ from: 0, to: 0 })
    expect(scroller.scrollTop).toBe(0)
  })
})
