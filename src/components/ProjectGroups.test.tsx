import { createSignal } from 'solid-js'
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { GroupToolbar, GroupHeading } from './ProjectGroups'
import { addGroup, groupState, resetGroupState, setGroupScope } from '../store/projectGroups'
beforeEach(() => { localStorage.clear(); resetGroupState() })
afterEach(cleanup)
test('does not render an inline New group button in the toolbar and creates a named group when addingGroup is opened', () => {
  const [adding, setAdding] = createSignal(false)
  render(() => <GroupToolbar attention={[]} onAttention={() => {}} addingGroup={adding()} onCloseAddingGroup={() => setAdding(false)} />)
  expect(screen.queryByRole('button', { name: 'New group' })).toBeNull()
  setAdding(true)
  fireEvent.input(screen.getByRole('textbox', { name: 'Group name' }), { target: { value: 'Products' } })
  fireEvent.click(screen.getByRole('button', { name: 'Save group' }))
  expect(groupState().groups[0].name).toBe('Products')
  expect(adding()).toBe(false)
  setAdding(true)
  fireEvent.input(screen.getByRole('textbox', { name: 'Group name' }), { target: { value: 'Products' } })
  fireEvent.click(screen.getByRole('button', { name: 'Save group' }))
  expect(screen.getByRole('alert').textContent).toContain('unique')
})
test('flat headings support collapse, inline rename and deleting only the group', () => {
  const id = addGroup('Products')
  render(() => <GroupHeading id={id} name={groupState().groups[0]?.name ?? "Products"} count={2} attention={1} />)
  fireEvent.click(screen.getByRole('button', { name: /Collapse Products/ }))
  expect(groupState().collapsed).toContain(id)
  fireEvent.click(screen.getByRole('button', { name: 'Rename Products' }))
  fireEvent.input(screen.getByRole('textbox', { name: 'Group name' }), { target: { value: 'Work' } })
  fireEvent.click(screen.getByRole('button', { name: 'Save group' }))
  expect(groupState().groups[0].name).toBe('Work')
  fireEvent.click(screen.getByRole('button', { name: 'Delete Work group; keep projects' }))
  expect(groupState().groups).toHaveLength(0)
})
test('attention outside the current group remains actionable', () => {
  const group = addGroup('Products'); setGroupScope(group)
  const jump = vi.fn()
  render(() => <GroupToolbar attention={[{ id: 'clients', name: 'Clients', count: 2 }]} onAttention={jump} />)
  fireEvent.click(screen.getByRole('button', { name: /Clients.*2 need attention/ }))
  expect(jump).toHaveBeenCalledWith('clients')
})
