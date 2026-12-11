import { describe, test, expect, afterEach, beforeEach, vi } from 'vitest'
import { render, cleanup, fireEvent, screen } from '@solidjs/testing-library'

vi.mock('../lib/ipc', () => ({}))

import { McpStatusChip } from './McpStatusChip'
import { setSessionMcpServers, unhideAllMcpServers } from '../store/mcpServers'

beforeEach(() => { localStorage.clear(); unhideAllMcpServers() })
afterEach(() => cleanup())

const connectors = ['Apollo.io', 'Attio', 'Google Drive'].map(n => ({ name: `claude.ai ${n}`, status: 'needs-auth' }))

describe('McpStatusChip', () => {
  test('nothing to show when every server is fine', () => {
    setSessionMcpServers('m1', [{ name: 'github', status: 'connected' }])
    const { container } = render(() => <McpStatusChip sessionId="m1" />)
    expect(container.textContent).toBe('')
  })

  test('a failed server leads; servers only waiting for sign-in stay quiet', () => {
    setSessionMcpServers('m2', [{ name: 'moyasar', status: 'failed', error: 'No endpoint' }, ...connectors])
    const { getByRole } = render(() => <McpStatusChip sessionId="m2" />)
    expect(getByRole('button', { name: /MCP/ }).textContent).toContain('1 MCP failed')
    cleanup()
    setSessionMcpServers('m3', connectors)
    const quiet = render(() => <McpStatusChip sessionId="m3" />)
    expect(quiet.getByRole('button', { name: /MCP/ }).textContent).toContain('3 MCP sign-ins')
  })

  test('the list separates failed from not signed in, with connector names', () => {
    setSessionMcpServers('m4', [{ name: 'moyasar', status: 'failed', error: 'No endpoint' }, ...connectors])
    render(() => <McpStatusChip sessionId="m4" />)
    fireEvent.click(screen.getByRole('button', { name: /MCP/ }))
    const t = document.body.textContent ?? ''
    expect(t).toContain('Failed')
    expect(t).toContain('No endpoint')
    expect(screen.getByRole('button', { name: 'Reconnect moyasar' })).toBeTruthy()
    // Optional connectors fold into one line until asked for.
    expect(t).toContain('Not signed in')
    expect(t).toContain('3 servers')
    expect(t).not.toContain('Google Drive')
    fireEvent.click(screen.getByRole('button', { name: 'Show servers not signed in' }))
    expect(document.body.textContent).toContain('Google Drive')
    expect(screen.getByRole('button', { name: 'Sign in to Attio' })).toBeTruthy()
  })

  test('hiding servers is remembered and can be undone', () => {
    setSessionMcpServers('m5', connectors)
    render(() => <McpStatusChip sessionId="m5" />)
    fireEvent.click(screen.getByRole('button', { name: /MCP/ }))
    fireEvent.click(screen.getByRole('button', { name: 'Hide all not signed in' }))
    // Down to a bare icon, still there to bring them back.
    expect(screen.getByRole('button', { name: /MCP/ }).textContent).toBe('')
    expect(document.body.textContent).toContain('3 hidden')
    expect(JSON.parse(localStorage.getItem('verun:mcpHidden') ?? '[]')).toHaveLength(3)
    fireEvent.click(screen.getByRole('button', { name: 'Show hidden' }))
    expect(screen.getByRole('button', { name: /MCP/ }).textContent).toContain('3 MCP sign-ins')
  })
})
