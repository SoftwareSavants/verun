import { describe, test, expect, beforeEach, afterEach, vi } from 'vitest'
import { render, cleanup } from '@solidjs/testing-library'
import { onMount } from 'solid-js'

const mountCounts = vi.hoisted(() => ({ sidebar: 0, taskPanel: 0 }))

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})), emit: vi.fn() }))
vi.mock('../lib/ipc', () => ({}))
vi.mock('../lib/useTaskShortcuts', () => ({ useTaskShortcuts: vi.fn() }))
vi.mock('../store/terminals', () => ({ hydrateTerminalsForTask: vi.fn() }))
vi.mock('../store/tasks', () => ({ activeTasksForProject: () => [] }))
vi.mock('./TaskBoardPage', () => ({ TaskBoardPage: () => <div data-testid="task-board" /> }))
vi.mock('./Sidebar', () => ({
  Sidebar: () => {
    onMount(() => { mountCounts.sidebar++ })
    return <div data-testid="sidebar" />
  },
}))
vi.mock('./TaskPanel', () => ({
  TaskPanel: () => {
    onMount(() => { mountCounts.taskPanel++ })
    return <div data-testid="task-panel" />
  },
}))
vi.mock('./ArchivedPage', () => ({ ArchivedPage: () => <div data-testid="archived" /> }))
vi.mock('./NewTaskView', () => ({ NewTaskView: () => null }))
vi.mock('./AddProjectDialog', () => ({ AddProjectDialog: () => null }))
vi.mock('./CloneRepoDialog', () => ({ CloneRepoDialog: () => null }))
vi.mock('./BtsBuilderDialog', () => ({ BtsBuilderDialog: () => null }))
vi.mock('./TaskModelPickerHost', () => ({ TaskModelPickerHost: () => null }))
vi.mock('./GlobalCommandPalette', () => ({ GlobalCommandPalette: () => null, setShowGlobalPalette: vi.fn() }))
vi.mock('./SettingsPage', () => ({
  SettingsPage: () => <div data-testid="settings" />,
  setSettingsSaveRequested: vi.fn(),
  selectSettingsSection: vi.fn(),
  settingsSectionForShortcut: vi.fn(),
}))

import { Layout } from './Layout'
import { TurnFoldRow } from './Steps'
import { setProjects } from '../store/projects'
import { setShowSettings, setShowArchived } from '../store/ui'
import type { Project } from '../types'

const project = (id: string): Project => ({
  id,
  name: id,
  repoPath: `/tmp/${id}`,
  baseBranch: 'main',
  setupHook: '',
  destroyHook: '',
  startCommand: '',
  autoStart: false,
  createdAt: 1000,
  defaultAgentType: 'claude',
})

beforeEach(() => {
  mountCounts.sidebar = 0
  mountCounts.taskPanel = 0
  setProjects([project('p1')])
  setShowSettings(false)
  setShowArchived(false)
})

afterEach(() => {
  cleanup()
  setShowSettings(false)
  setShowArchived(false)
})

describe('Layout horizontal overflow & persistence invariants', () => {
  test('every flex ancestor of TaskPanel enforces min-w-0 and overflow-hidden', () => {
    const { getByTestId } = render(() => <Layout />)
    const panel = getByTestId('task-panel')
    let el = panel.parentElement
    let checked = 0
    while (el && el !== document.body) {
      const classes = el.className.split(/\s+/)
      if (classes.includes('flex') && classes.includes('flex-1')) {
        expect(classes, `ancestor <div class="${el.className}"> must have min-w-0`).toContain('min-w-0')
        expect(classes, `ancestor <div class="${el.className}"> must have overflow-hidden`).toContain('overflow-hidden')
        checked++
      }
      el = el.parentElement
    }
    expect(checked).toBeGreaterThanOrEqual(2)
  })

  test('toggling Settings or Archived keeps Sidebar and TaskPanel mounted instead of remounting', () => {
    render(() => <Layout />)
    expect(mountCounts.sidebar).toBe(1)
    expect(mountCounts.taskPanel).toBe(1)

    setShowSettings(true)
    setShowSettings(false)
    expect(mountCounts.sidebar).toBe(1)
    expect(mountCounts.taskPanel).toBe(1)

    setShowArchived(true)
    setShowArchived(false)
    expect(mountCounts.taskPanel).toBe(1)
  })

  test('TurnFoldRow summary truncates instead of forcing shrink-0 horizontal overflow', () => {
    const { container } = render(() => (
      <TurnFoldRow
        row={{
          kind: 'turn',
          key: 'turn:1',
          open: false,
          live: false,
          durationMs: 49000,
          steps: 14,
          agents: 2,
          edits: 3,
          failed: 1,
          retried: ['very-long-command-name-that-overflows'],
          running: 1,
        }}
        onToggle={() => {}}
      />
    ))
    const button = container.querySelector('button')!
    expect(button.className).toContain('min-w-0')
    const summary = button.querySelector('span')!
    expect(summary.className).not.toContain('shrink-0')
    expect(summary.className).toContain('min-w-0')
  })
})
