import { createSignal } from 'solid-js'
import { projects } from './projects'

export type SettingsSection = 'general' | 'appearance' | 'accounts' | 'dictation' | string

/**
 * The built-in sections with a Cmd+digit, in nav order: Cmd+1 opens the first.
 * Dictation is in the nav (where supported) but has no digit, so the project
 * numbers are the same on every Mac and do not move once the voice status loads.
 */
const SHORTCUT_SECTIONS = ['general', 'appearance', 'accounts']

/**
 * The section Cmd+`digit` opens in Settings: the built-in ones first, then the
 * projects in nav order. `null` when there is no such section.
 */
export function settingsSectionForShortcut(digit: number, projectIds: string[]): string | null {
  return [...SHORTCUT_SECTIONS, ...projectIds][digit - 1] ?? null
}

// Module-level signals so Layout can drive section switching and save via keyboard shortcuts
// without eagerly bundling SettingsPage (or its CodeMirror/xterm subviews).
export const [activeSection, setActiveSection] = createSignal<SettingsSection>('general')
export const [editSetupHook, setEditSetupHook] = createSignal('')
export const [editDestroyHook, setEditDestroyHook] = createSignal('')
export const [editStartCommand, setEditStartCommand] = createSignal('')
export const [editAutoStart, setEditAutoStart] = createSignal(false)
export const [settingsSaveRequested, setSettingsSaveRequested] = createSignal(0)

export function selectSettingsSection(section: SettingsSection) {
  setActiveSection(section)
  if (section === 'general') return
  const p = projects.find(pr => pr.id === section)
  if (p) {
    setEditSetupHook(p.setupHook)
    setEditDestroyHook(p.destroyHook)
    setEditStartCommand(p.startCommand)
    setEditAutoStart(p.autoStart)
  }
}
