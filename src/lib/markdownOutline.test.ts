import { describe, expect, test } from 'vitest'
import { findHeadingAboveNode } from './markdownOutline'

describe('findHeadingAboveNode', () => {
  const root = document.createElement('div')
  root.innerHTML = '<p id="a">x</p><h1>Plan</h1><p>x</p><h2>Rollout</h2><ul><li id="b">x</li></ul>'
  const at = (id: string) => findHeadingAboveNode(root, root.querySelector(`#${id}`)!.firstChild)

  test('finds the section a selection is in', () => {
    expect(at('b')).toBe('Rollout')
    expect(findHeadingAboveNode(root, root.querySelector('h1')!.firstChild)).toBe('Plan')
  })

  test('has none for text above the first heading', () => {
    expect(at('a')).toBeUndefined()
  })
})
