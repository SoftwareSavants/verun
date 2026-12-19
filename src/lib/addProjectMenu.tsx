import { FolderOpen, FolderPlus, Plus, Zap } from 'lucide-solid'
import type { ContextMenuItem } from '../components/ContextMenu'
import { GithubIcon } from '../components/icons/GithubIcon'

export interface AddProjectMenuHandlers {
  onAddExisting: () => void
  onCreateNew: () => void
  onCloneRepo: () => void
  onNewGroup: () => void
  /** Run an agent in any folder without adding a project. */
  onQuickTask: () => void
}

export function buildAddProjectMenuItems(h: AddProjectMenuHandlers): ContextMenuItem[] {
  return [
    { label: 'Add existing project...', icon: FolderOpen, shortcut: '⌘O', action: h.onAddExisting },
    { label: 'Clone repo', icon: GithubIcon, action: h.onCloneRepo },
    { label: 'Bootstrap a new project...', icon: Plus, action: h.onCreateNew },
    { separator: true },
    { label: 'New group...', icon: FolderPlus, action: h.onNewGroup },
    { separator: true },
    { label: 'Quick task in any folder...', icon: Zap, shortcut: '⌘⌥N', action: h.onQuickTask },
  ]
}
