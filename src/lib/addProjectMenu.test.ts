import { describe, it, expect, vi } from 'vitest'
import { buildAddProjectMenuItems } from './addProjectMenu'

describe('buildAddProjectMenuItems', () => {
  it('returns project actions, new group, and quick task with stable labels', () => {
    const items = buildAddProjectMenuItems({
      onAddExisting: () => {},
      onCreateNew: () => {},
      onCloneRepo: () => {},
      onNewGroup: () => {},
      onQuickTask: () => {},
    })
    const labels = items
      .filter((it): it is Extract<typeof it, { label: string }> => 'label' in it)
      .map((it) => it.label)
    expect(labels).toEqual([
      'Add existing project...',
      'Clone repo',
      'Bootstrap a new project...',
      'New group...',
      'Quick task in any folder...',
    ])
  })

  it('items fire their respective handlers', () => {
    const onAddExisting = vi.fn()
    const onCreateNew = vi.fn()
    const onCloneRepo = vi.fn()
    const onNewGroup = vi.fn()
    const onQuickTask = vi.fn()
    const items = buildAddProjectMenuItems({ onAddExisting, onCreateNew, onCloneRepo, onNewGroup, onQuickTask })
    const [existing, clone, bootstrap, group, quick] = items.filter(
      (it): it is Extract<typeof it, { label: string }> => 'label' in it,
    )
    existing.action()
    expect(onAddExisting).toHaveBeenCalledTimes(1)
    expect(onCreateNew).not.toHaveBeenCalled()
    expect(onCloneRepo).not.toHaveBeenCalled()
    expect(onNewGroup).not.toHaveBeenCalled()
    clone.action()
    expect(onCloneRepo).toHaveBeenCalledTimes(1)
    bootstrap.action()
    expect(onCreateNew).toHaveBeenCalledTimes(1)
    group.action()
    expect(onNewGroup).toHaveBeenCalledTimes(1)
    quick.action()
    expect(onQuickTask).toHaveBeenCalledTimes(1)
  })
})
