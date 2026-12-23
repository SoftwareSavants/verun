import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library'

// The "+" menu of a task: an agent row opens the models of that agent, and a
// model starts a session. A harness with added accounts is a row for each
// account (`Claude Code · Acme`, with its color), and the session starts on the
// account of the row it was picked in. Recent lists the closed sessions of the
// task, each with the account it ran on.
vi.mock('../lib/ipc', () => ({
  listClosedSessions: vi.fn(() => Promise.resolve([])),
  listOutsideSessions: vi.fn(() => Promise.resolve([])),
  lookupSessionById: vi.fn(() => Promise.resolve({ kind: 'notFound' })),
  importSessionById: vi.fn(),
  reopenSession: vi.fn(),
  openTaskWindow: vi.fn(),
  refreshAgents: vi.fn(() => Promise.resolve()),
}))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }))
// The harness icons are images titled with the harness; a row is named by its text.
vi.mock('./SvgIcon', () => ({ default: () => <span data-testid="agent-icon" /> }))
vi.mock('../store/agents', () => ({
  agents: [
    {
      id: 'claude', name: 'Claude Code', installed: true, cliVersion: '1.0.0',
      updateHint: 'npm i -g @anthropic-ai/claude-code',
      models: [
        { id: 'opus', label: 'Opus', description: 'Deep work' },
        { id: 'sonnet', label: 'Sonnet', description: 'Balanced' },
        { id: 'future', label: 'Future Model', description: 'Needs update', minVersion: '2.0.0' },
      ],
    },
    { id: 'codex', name: 'Codex', installed: true, models: [{ id: 'gpt', label: 'GPT', description: 'Coding' }] },
    { id: 'cursor', name: 'Cursor', installed: true, models: [] },
    {
      id: 'antigravity', name: 'Antigravity', installed: false, models: [],
      installHint: 'curl -fsSL https://antigravity.google/cli/install.sh | bash',
      docsUrl: 'https://antigravity.google/docs/cli/reference',
    },
  ],
}))

import { NewSessionMenu } from './NewSessionMenu'
import * as ipc from '../lib/ipc'
import { applySnapshot } from '../store/accounts'
import { makeAccount, makeIdentity, makeSnapshot } from '../test/accountFixtures'
import { makeSession } from '../test/sessionFixtures'
import type { Session } from '../types'

const acme = makeAccount()
const beta = makeAccount({ id: 'a2', label: 'Beta', color: '#16a34a' })
const key = makeAccount({ id: 'k1', agentType: 'cursor', label: 'Key', color: '#ea580c' })

const onCreate = vi.fn()

/** Shows the menu of a task in project `p1`. */
function show(props: { projectId?: string; defaultAgent?: 'claude' | 'codex'; onReopen?: (sessionId: string) => Promise<void> } = {}) {
  render(() => (
    <NewSessionMenu taskId="t1" projectId={props.projectId ?? 'p1'} defaultAgent={props.defaultAgent} onCreate={onCreate} onReopen={props.onReopen} />
  ))
  fireEvent.click(screen.getByTitle('New Session'))
}

/** The open menu: its agent rows are its buttons, top to bottom. */
const menu = () => document.querySelector('[data-new-session-menu]') as HTMLElement
const rowNames = () => Array.from(menu().querySelectorAll('button[data-installed-agent]')).map((b) => b.textContent)
const row = (name: string | RegExp) => within(menu()).getByRole('button', { name })

/** Hovers an agent row, which opens its models next to the menu. */
const hover = (name: string | RegExp) => fireEvent.mouseEnter(row(name))
const model = (name: string | RegExp) => screen.getByRole('button', { name })
/** What the open models say they are for: the account of the row hovered, for a harness with accounts. */
const submenuHeader = () => document.querySelector('[data-submenu-header]') as HTMLElement | null
/** The open models of the row hovered. */
const submenu = () => document.querySelector('[data-model-submenu]') as HTMLElement

beforeEach(() => {
  onCreate.mockReset()
  onCreate.mockResolvedValue(undefined)
  applySnapshot(makeSnapshot())
})
afterEach(() => cleanup())

describe('<NewSessionMenu />', () => {
  test('without accounts it is one row per installed agent, and a model starts a session with no account', () => {
    show()

    expect(rowNames()).toEqual(['Claude Code', 'Codex', 'Cursor'])
    hover('Claude Code')
    fireEvent.click(model(/Sonnet/))

    expect(onCreate).toHaveBeenCalledWith('claude', 'sonnet', undefined)
  })

  test('an agent without models starts a session when its row is clicked', () => {
    show()

    fireEvent.click(row('Cursor'))

    expect(onCreate).toHaveBeenCalledWith('cursor', undefined, undefined)
  })

  test('without accounts the models are not headed by anything', () => {
    show()

    hover('Claude Code')

    expect(model(/Opus/)).toBeTruthy()
    expect(submenuHeader()).toBeNull()
    expect(submenu()).toBeTruthy()
  })

  test('the default agent comes first', () => {
    show({ defaultAgent: 'codex' })

    expect(rowNames()).toEqual(['Codex', 'Claude Code', 'Cursor'])
  })

  test('lists uninstalled agents under Not installed and shows install instructions without starting a session', async () => {
    show()

    expect(within(menu()).getByText('Not installed')).toBeTruthy()
    const agyRow = row('Antigravity')
    fireEvent.click(agyRow)

    expect(onCreate).not.toHaveBeenCalled()
    expect(within(submenu()).getByText('curl -fsSL https://antigravity.google/cli/install.sh | bash')).toBeTruthy()
    fireEvent.click(within(submenu()).getByRole('button', { name: /Re-check/i }))
    expect(ipc.refreshAgents).toHaveBeenCalledTimes(1)
  })

  describe('with accounts', () => {
    beforeEach(() => applySnapshot(makeSnapshot({ accounts: [acme, beta, key] })))

    test('a harness with accounts is a row for each, Default first for a project that uses none', () => {
      show()

      expect(rowNames()).toEqual(['Claude Code · Default', 'Claude Code · Acme', 'Claude Code · Beta', 'Codex', 'Cursor · Default', 'Cursor · Key'])
    })

    test('the account the project uses leads its harness', () => {
      applySnapshot(makeSnapshot({ accounts: [acme, beta], projectAccounts: [{ projectId: 'p1', agentType: 'claude', accountId: 'a2' }] }))
      show()

      expect(rowNames()).toEqual(['Claude Code · Beta', 'Claude Code · Default', 'Claude Code · Acme', 'Codex', 'Cursor'])
    })

    test('another project has its own', () => {
      applySnapshot(makeSnapshot({ accounts: [acme, beta], projectAccounts: [{ projectId: 'p1', agentType: 'claude', accountId: 'a2' }] }))
      show({ projectId: 'p2' })

      expect(rowNames()).toEqual(['Claude Code · Default', 'Claude Code · Acme', 'Claude Code · Beta', 'Codex', 'Cursor'])
    })

    test('a model picked under an account starts a session on it', () => {
      show()

      hover('Claude Code · Acme')
      fireEvent.click(model(/Opus/))

      expect(onCreate).toHaveBeenCalledWith('claude', 'opus', { kind: 'account', id: 'a1' })
    })

    test('a model picked under Default starts a session on Default', () => {
      show()

      hover('Claude Code · Default')
      fireEvent.click(model(/Sonnet/))

      expect(onCreate).toHaveBeenCalledWith('claude', 'sonnet', { kind: 'default' })
    })

    test('the models follow the row that is hovered', () => {
      show()

      hover('Claude Code · Beta')
      expect(screen.getByRole('button', { name: /Opus/ })).toBeTruthy()
      hover('Codex')

      expect(screen.queryByRole('button', { name: /Opus/ })).toBeNull()
      fireEvent.click(model(/GPT/))
      expect(onCreate).toHaveBeenCalledWith('codex', 'gpt', undefined)
    })

    // The rows of one harness open the same models, so what a click starts is only
    // told by the row it was opened from. The models name it, and a pointer crossing
    // rows on its way to them cannot start a session on one it did not notice.
    test('the models are headed by the account of the row they belong to', () => {
      show()

      hover('Claude Code · Default')
      expect(submenuHeader()?.textContent).toBe('Claude Code · Default')
      hover('Claude Code · Acme')

      expect(submenuHeader()?.textContent).toBe('Claude Code · Acme')
    })

    test('a pointer that crosses rows on its way ends on the last one, which the header names and the click starts the session on', () => {
      show()

      hover('Claude Code · Acme')
      hover('Claude Code · Beta')

      expect(submenuHeader()?.textContent).toBe('Claude Code · Beta')
      fireEvent.click(model(/Opus/))
      expect(onCreate).toHaveBeenCalledOnce()
      expect(onCreate).toHaveBeenCalledWith('claude', 'opus', { kind: 'account', id: 'a2' })
    })

    test('the header has the color of the account, and Default has none', () => {
      show()

      hover('Claude Code · Acme')
      expect(within(submenuHeader()!).getByTestId('account-color').style.backgroundColor).toBe('rgb(124, 58, 237)')
      hover('Claude Code · Default')

      expect(within(submenuHeader()!).queryByTestId('account-color')).toBeNull()
    })

    test('the header has the full name as a tooltip, since a long label is cut short', () => {
      show()

      hover('Claude Code · Acme')

      expect(submenuHeader()!.getAttribute('title')).toBe('Claude Code · Acme')
    })

    test('renders as a centered palette dialog with backdrop and Escape dismissal, and Recent is always available without a separate Import ID tab', () => {
      show()

      expect(screen.getByRole('dialog', { name: 'New session' })).toBeTruthy()
      expect(screen.queryByRole('button', { name: /Import ID/i })).toBeNull()
      fireEvent.click(screen.getByRole('button', { name: /Recent/i }))
      expect(screen.getByPlaceholderText(/Search sessions/i)).toBeTruthy()

      fireEvent.keyDown(window, { key: 'Escape' })
      expect(screen.queryByRole('dialog', { name: 'New session' })).toBeNull()

      // Re-open and dismiss by clicking the backdrop
      fireEvent.click(screen.getByTitle('New Session'))
      const backdrop = document.querySelector('[data-new-session-palette]') as HTMLElement
      fireEvent.mouseDown(backdrop)
      expect(screen.queryByRole('dialog', { name: 'New session' })).toBeNull()
    })

    test('searching by ID in Recent triggers lookup and offers inline import when found on disk or unknown', async () => {
      vi.mocked(ipc.lookupSessionById).mockResolvedValueOnce({
        kind: 'outsideSession',
        session: { agentType: 'claude', resumeId: 'ext-disk-42', title: 'Fix auth bug', updatedAt: Date.now(), sourceCwd: '/repo', accountId: null },
        matchedProjectId: 'p1',
      })
      vi.mocked(ipc.importSessionById).mockResolvedValueOnce({
        task: { id: 't1', projectId: 'p1', name: 'Task 1', worktreePath: '/wt', branch: 'b', createdAt: 1, mergeBaseSha: null, portOffset: 0, archived: false, archivedAt: null, lastCommitMessage: null, parentTaskId: null, agentType: 'claude' },
        session: makeSession({ id: 's-imp', taskId: 't1', resumeSessionId: 'ext-disk-42' }),
      })

      show()
      fireEvent.click(screen.getByRole('button', { name: /Recent/i }))
      const input = screen.getByPlaceholderText(/Search sessions/i)
      fireEvent.input(input, { target: { value: 'ext-disk-42' } })
      fireEvent.keyDown(input, { key: 'Enter' })

      expect(await screen.findByText('Found on this Mac')).toBeTruthy()
      fireEvent.click(screen.getByRole('button', { name: /Import session/i }))
      await waitFor(() => expect(ipc.importSessionById).toHaveBeenCalledWith(expect.objectContaining({
        resumeId: 'ext-disk-42',
        agentType: 'claude',
        targetTaskId: 't1',
      })))
    })

    test('a harness without accounts has models and no header, also right after a row that has one', () => {
      show()

      hover('Claude Code · Acme')
      expect(submenuHeader()).not.toBeNull()
      hover('Codex')

      expect(model(/GPT/)).toBeTruthy()
      expect(submenuHeader()).toBeNull()
    })

    test('an agent without models has no models to head', () => {
      show()

      hover('Cursor · Key')

      expect(submenuHeader()).toBeNull()
    })

    test('an agent without models starts its session on the account of the row clicked', () => {
      show()

      fireEvent.click(row('Cursor · Key'))

      expect(onCreate).toHaveBeenCalledWith('cursor', undefined, { kind: 'account', id: 'k1' })
    })

    test('an account has its color, Default does not', () => {
      show()

      expect(within(row('Claude Code · Default')).queryByTestId('account-color')).toBeNull()
      expect(within(row('Claude Code · Acme')).getByTestId('account-color').style.backgroundColor).toBe('rgb(124, 58, 237)')
      expect(within(row('Codex')).queryByTestId('account-color')).toBeNull()
    })

    test('a row with an account has its full name as a tooltip, since a long label is cut short', () => {
      show()

      expect(row('Claude Code · Acme').getAttribute('title')).toBe('Claude Code · Acme')
      expect(row('Codex').hasAttribute('title')).toBe(false)
    })

    test('the Default row says who the harness is signed in as', () => {
      applySnapshot(makeSnapshot({
        accounts: [acme],
        defaults: [{ agentType: 'claude', identity: makeIdentity({ status: 'signedIn', email: 'me@home.dev' }) }],
      }))
      show()

      expect(row(/^Claude Code · Default/).textContent).toContain('me@home.dev')
      expect(row('Claude Code · Acme').textContent).not.toContain('me@home.dev')
    })

    test('closes the menu once a session is being started', () => {
      show()

      hover('Claude Code · Acme')
      fireEvent.click(model(/Opus/))

      expect(document.querySelector('[data-new-session-menu]')).toBeNull()
    })
  })

  describe('recent sessions', () => {
    const closedSession = (overrides: Partial<Session> = {}) => makeSession({ name: 'Refactor', endedAt: 1000, closedAt: 2000, ...overrides })

    /** Opens the menu of a task whose closed sessions are `sessions`, and its Recent list. Returns the list's rows. */
    async function showRecent(sessions: Session[]) {
      vi.mocked(ipc.listClosedSessions).mockResolvedValueOnce(sessions)
      show({ onReopen: vi.fn() })
      fireEvent.click(await screen.findByRole('button', { name: /Recent/ }))
      return screen.getAllByTitle('Reopen session')
    }

    // Fresh accounts, not the shared ones above: the store keeps the objects it is given and updates them in place.
    beforeEach(() => applySnapshot(makeSnapshot({ accounts: [makeAccount()] })))

    test('a session that ran on an account shows its dot, right after the agent icon', async () => {
      const [row] = await showRecent([closedSession({ accountId: 'a1' })])

      const dot = within(row).getByTitle('Acme · dev@acme.com')
      expect(dot.style.backgroundColor).toBe('rgb(124, 58, 237)')
      expect(within(row).getByTestId('agent-icon').nextElementSibling).toBe(dot)
    })

    test('a session on Default shows no dot', async () => {
      const [row] = await showRecent([closedSession({ accountId: null })])

      expect(within(row).queryByRole('img')).toBeNull()
      expect(row.textContent).toContain('Refactor')
    })

    test('a session whose account was removed since shows it as removed', async () => {
      applySnapshot(makeSnapshot({ accounts: [makeAccount({ removedAt: 3000 })] }))

      const [row] = await showRecent([closedSession({ accountId: 'a1' })])

      expect(within(row).getByTitle('Acme (removed)')).toBeTruthy()
    })

    test('each session has the dot of its own account', async () => {
      const other = makeAccount({ id: 'a2', label: 'Beta', color: '#16a34a', identity: makeIdentity({ status: 'signedIn', email: 'me@beta.dev' }) })
      applySnapshot(makeSnapshot({ accounts: [makeAccount(), other] }))

      const rows = await showRecent([
        closedSession({ id: 's1', name: 'First', accountId: 'a2' }),
        closedSession({ id: 's2', name: 'Second', accountId: null }),
        closedSession({ id: 's3', name: 'Third', accountId: 'a1' }),
      ])

      expect(rows.map((r) => within(r).queryByRole('img')?.getAttribute('title') ?? null)).toEqual(['Beta · me@beta.dev', null, 'Acme · dev@acme.com'])
    })

    test('always shows a search bar in Recent and filters by name, session id, and resume id', async () => {
      await showRecent([
        closedSession({ id: 'sess-alpha-111', resumeSessionId: 'cli-res-999', name: 'Refactor auth' }),
        closedSession({ id: 'sess-beta-222', resumeSessionId: 'cli-res-888', name: 'Fix tests' }),
      ])

      const input = screen.getByPlaceholderText(/Search sessions/i) as HTMLInputElement
      expect(input).toBeTruthy()

      // Search by Verun session id
      fireEvent.input(input, { target: { value: 'beta-222' } })
      expect(screen.getAllByTitle('Reopen session').map(el => el.textContent)).toEqual([expect.stringContaining('Fix tests')])

      // Search by CLI resumeSessionId
      fireEvent.input(input, { target: { value: 'res-999' } })
      expect(screen.getAllByTitle('Reopen session').map(el => el.textContent)).toEqual([expect.stringContaining('Refactor auth')])

      // Non-matching query shows No matches
      fireEvent.input(input, { target: { value: 'does-not-exist' } })
      expect(screen.queryAllByTitle('Reopen session')).toHaveLength(0)
      expect(screen.getByText('No matches')).toBeTruthy()
    })
  })

  describe('sessions started outside Verun', () => {
    const outside = (overrides = {}) => ({ agentType: 'claude', resumeId: 'r1', title: 'Fix the flaky login test', updatedAt: Date.now() - 60_000, sourceCwd: '/repo', accountId: null, ...overrides })

    test('Recent lists them under their own heading, even with no closed sessions, and picking one continues it', async () => {
      vi.mocked(ipc.listOutsideSessions).mockResolvedValueOnce([outside()] as never)
      const onAdopt = vi.fn().mockResolvedValue(undefined)
      render(() => <NewSessionMenu taskId="t1" projectId="p1" onCreate={onCreate} onReopen={vi.fn()} onAdopt={onAdopt} />)
      fireEvent.click(screen.getByTitle('New Session'))
      fireEvent.click(await screen.findByRole('button', { name: /Recent/ }))

      expect(screen.getByText('Started outside Verun')).toBeTruthy()
      fireEvent.click(screen.getByTitle('Continue this session in Verun'))
      expect(onAdopt).toHaveBeenCalledWith(expect.objectContaining({ resumeId: 'r1' }))
    })

    test('Recent search filters outside sessions by resumeId and hides No matches when an outside session matches', async () => {
      vi.mocked(ipc.listOutsideSessions).mockResolvedValueOnce([
        outside({ resumeId: 'ext-uuid-777', title: 'Deploy worker' }),
        outside({ resumeId: 'ext-uuid-888', title: 'Other task' }),
      ] as never)
      render(() => <NewSessionMenu taskId="t1" projectId="p1" onCreate={onCreate} onReopen={vi.fn()} onAdopt={vi.fn()} />)
      fireEvent.click(screen.getByTitle('New Session'))
      fireEvent.click(await screen.findByRole('button', { name: /Recent/ }))

      const input = screen.getByPlaceholderText(/Search sessions/i) as HTMLInputElement
      fireEvent.input(input, { target: { value: 'ext-uuid-777' } })

      const matches = screen.getAllByTitle('Continue this session in Verun')
      expect(matches).toHaveLength(1)
      expect(matches[0].textContent).toContain('Deploy worker')
      expect(screen.queryByText('No matches')).toBeNull()
    })

    test('without an adopt handler they are not offered', async () => {
      vi.mocked(ipc.listOutsideSessions).mockResolvedValueOnce([outside()] as never)
      show({ onReopen: vi.fn() })
      fireEvent.click(screen.getByRole('button', { name: /Recent/ }))
      await Promise.resolve()
      expect(screen.queryByText('Started outside Verun')).toBeNull()
      expect(screen.queryByTitle('Continue this session in Verun')).toBeNull()
    })
  })

  test('clicking a model whose minVersion exceeds cliVersion shows the agent updateHint', () => {
    show()
    hover('Claude Code')
    fireEvent.click(model(/Future Model/))
    expect(screen.getByText('npm i -g @anthropic-ai/claude-code')).toBeTruthy()
  })
})
