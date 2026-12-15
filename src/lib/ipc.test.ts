import { describe, test, expect, vi, beforeEach } from 'vitest'
import * as ipc from './ipc'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

import { invoke } from '@tauri-apps/api/core'

describe('ipc', () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset()
  })

  test('all project functions are exported', () => {
    expect(typeof ipc.addProject).toBe('function')
    expect(typeof ipc.listProjects).toBe('function')
    expect(typeof ipc.deleteProject).toBe('function')
  })

  test('all task functions are exported', () => {
    expect(typeof ipc.createTask).toBe('function')
    expect(typeof ipc.listTasks).toBe('function')
    expect(typeof ipc.getTask).toBe('function')
    expect(typeof ipc.deleteTask).toBe('function')
    expect(typeof ipc.archiveTask).toBe('function')
    expect(typeof ipc.checkTaskWorktree).toBe('function')
    expect(typeof ipc.restoreTask).toBe('function')
  })

  test('all session functions are exported', () => {
    expect(typeof ipc.createSession).toBe('function')
    expect(typeof ipc.sendMessage).toBe('function')
    expect(typeof ipc.abortMessage).toBe('function')
    expect(typeof ipc.listSessions).toBe('function')
    expect(typeof ipc.getSession).toBe('function')
    expect(typeof ipc.getOutputLines).toBe('function')
  })

  test('all git/worktree functions are exported', () => {
    expect(typeof ipc.getDiff).toBe('function')
    expect(typeof ipc.mergeBranch).toBe('function')
    expect(typeof ipc.getBranchStatus).toBe('function')
    expect(typeof ipc.getRepoInfo).toBe('function')
  })

  test('consolidated GitHub wrappers are exported', () => {
    expect(typeof ipc.getGithubOverview).toBe('function')
    expect(typeof ipc.getGithubActions).toBe('function')
    expect(typeof ipc.getGithubWorkflowJobs).toBe('function')
    expect(typeof ipc.getGithubWorkflowLog).toBe('function')
  })

  test('utility functions are exported', async () => {
    expect(typeof ipc.openInFinder).toBe('function')
    expect(typeof ipc.revealInFinder).toBe('function')
    await ipc.revealInFinder('/tmp/repo/src/App.tsx')
    expect(invoke).toHaveBeenCalledWith('open_in_finder', { path: '/tmp/repo/src/App.tsx', reveal: true })
  })

  test('blob store wrappers are exported', () => {
    expect(typeof ipc.uploadAttachment).toBe('function')
    expect(typeof ipc.getBlob).toBe('function')
    expect(typeof ipc.getStorageStats).toBe('function')
  })

  test('getBlob reads the raw ArrayBuffer body as bytes', async () => {
    vi.mocked(invoke).mockResolvedValueOnce(new Uint8Array([137, 80, 78, 71]).buffer)
    const bytes = await ipc.getBlob('h1')
    expect(invoke).toHaveBeenCalledWith('get_blob', { hash: 'h1' })
    expect(bytes).toBeInstanceOf(Uint8Array)
    expect(Array.from(bytes)).toEqual([137, 80, 78, 71])
  })

  describe('account selection', () => {
    test('createSession passes the account selection', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ id: 's1' })
      await ipc.createSession('t1', 'claude', undefined, { kind: 'account', id: 'a1' })
      expect(invoke).toHaveBeenCalledWith('create_session', {
        taskId: 't1',
        agentType: 'claude',
        model: undefined,
        account: { kind: 'account', id: 'a1' },
      })
    })

    test('createSessionHandoff passes source, target, model and account', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ session: { id: 's2' }, attachment: { hash: 'h' } })
      await ipc.createSessionHandoff('s1', 'codex', 'gpt-5', { kind: 'account', id: 'a1' })
      expect(invoke).toHaveBeenCalledWith('create_session_handoff', {
        sourceSessionId: 's1',
        targetAgentType: 'codex',
        model: 'gpt-5',
        account: { kind: 'account', id: 'a1' },
      })
    })

    test('createSessionHandoff sends model and account null by default', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ session: { id: 's2' }, attachment: { hash: 'h' } })
      await ipc.createSessionHandoff('s1', 'antigravity')
      expect(invoke).toHaveBeenCalledWith('create_session_handoff', {
        sourceSessionId: 's1',
        targetAgentType: 'antigravity',
        model: null,
        account: null,
      })
    })

    test('createSession sends account null by default', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ id: 's1' })
      await ipc.createSession('t1', 'claude', 'opus')
      expect(invoke).toHaveBeenCalledWith('create_session', {
        taskId: 't1',
        agentType: 'claude',
        model: 'opus',
        account: null,
      })
    })

    test('createTask passes the account selection', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ task: { id: 't1' }, session: { id: 's1' } })
      await ipc.createTask('p1', 'main', 'codex', undefined, { kind: 'default' })
      expect(invoke).toHaveBeenCalledWith('create_task', {
        projectId: 'p1',
        baseBranch: 'main',
        agentType: 'codex',
        directory: undefined,
        account: { kind: 'default' },
      })
    })

    test('createTask sends account null by default', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ task: { id: 't1' }, session: { id: 's1' } })
      await ipc.createTask('p1')
      expect(invoke).toHaveBeenCalledWith('create_task', {
        projectId: 'p1',
        baseBranch: undefined,
        agentType: undefined,
        directory: undefined,
        account: null,
      })
    })
  })

  describe('accounts', () => {
    const snapshot = { accounts: [], defaults: [], projectAccounts: [] }

    test('account wrappers invoke the right commands', async () => {
      vi.mocked(invoke).mockResolvedValue(snapshot)

      await expect(ipc.listAccounts()).resolves.toEqual(snapshot)
      expect(invoke).toHaveBeenLastCalledWith('list_accounts')

      const input = {
        agentType: 'claude' as const,
        label: 'Acme',
        color: '#d97757',
        existingDir: null,
        env: [{ key: 'ANTHROPIC_API_KEY', value: 'sk-ant-1', secret: true }],
      }
      await ipc.createAccount(input)
      expect(invoke).toHaveBeenLastCalledWith('create_account', { input })

      const edit = { id: 'a1', label: 'Acme 2', color: '#000000', env: [{ key: 'ANTHROPIC_API_KEY', value: null, secret: true }] }
      await ipc.updateAccount(edit)
      expect(invoke).toHaveBeenLastCalledWith('update_account', { input: edit })

      await ipc.removeAccount('a1', true)
      expect(invoke).toHaveBeenLastCalledWith('remove_account', { accountId: 'a1', deleteDir: true })

      await ipc.setProjectAccount('p1', 'claude', null)
      expect(invoke).toHaveBeenLastCalledWith('set_project_account', { projectId: 'p1', agentType: 'claude', accountId: null })

      await ipc.setProjectAccount('p1', 'claude', 'a1')
      expect(invoke).toHaveBeenLastCalledWith('set_project_account', { projectId: 'p1', agentType: 'claude', accountId: 'a1' })
    })

    test('a rejected account command surfaces its error', async () => {
      vi.mocked(invoke).mockRejectedValueOnce('ACCOUNT_ERROR:{"kind":"inUse"}')
      await expect(ipc.removeAccount('a1', false)).rejects.toBe('ACCOUNT_ERROR:{"kind":"inUse"}')
    })

    test('startAccountTerminal opens a login or logout terminal', async () => {
      vi.mocked(invoke).mockResolvedValue({ terminalId: 't1', hint: 'Sign in, then type /quit.' })

      await expect(ipc.startAccountTerminal('a1', 'login', 24, 80)).resolves.toEqual({
        terminalId: 't1',
        hint: 'Sign in, then type /quit.',
      })
      expect(invoke).toHaveBeenLastCalledWith('start_account_terminal', { accountId: 'a1', action: 'login', rows: 24, cols: 80 })

      await ipc.startAccountTerminal('a2', 'logout', 30, 100)
      expect(invoke).toHaveBeenLastCalledWith('start_account_terminal', { accountId: 'a2', action: 'logout', rows: 30, cols: 100 })
    })

    test('a refused terminal start surfaces its error', async () => {
      vi.mocked(invoke).mockRejectedValueOnce('ACCOUNT_ERROR:{"kind":"busy"}')
      await expect(ipc.startAccountTerminal('a1', 'login', 24, 80)).rejects.toBe('ACCOUNT_ERROR:{"kind":"busy"}')
    })

    test('listAccounts is an empty snapshot in demo mode', async () => {
      vi.stubEnv('VITE_DEMO_MODE', 'true')
      vi.resetModules()
      try {
        const demo = await import('./ipc')
        const { invoke: demoInvoke } = await import('@tauri-apps/api/core')
        await expect(demo.listAccounts()).resolves.toEqual(snapshot)
        expect(demoInvoke).not.toHaveBeenCalled()
      } finally {
        vi.unstubAllEnvs()
        vi.resetModules()
      }
    })
  })

  describe('listAgentSkills', () => {
    test('passes the scan root and the account', async () => {
      vi.mocked(invoke).mockResolvedValueOnce([])
      await ipc.listAgentSkills('claude', '/repo', 'a1')
      expect(invoke).toHaveBeenCalledWith('list_agent_skills', {
        agentKind: 'claude',
        scanRoot: '/repo',
        accountId: 'a1',
      })
    })

    test('sends nulls when there is no scan root or account', async () => {
      vi.mocked(invoke).mockResolvedValueOnce([])
      await ipc.listAgentSkills('claude')
      expect(invoke).toHaveBeenCalledWith('list_agent_skills', {
        agentKind: 'claude',
        scanRoot: null,
        accountId: null,
      })
    })
  })

  describe('claudeCloudAvailability', () => {
    test('asks about the given project', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ available: false, reason: 'Account "Acme" is signed out' })
      const result = await ipc.claudeCloudAvailability('p1')
      expect(invoke).toHaveBeenCalledWith('claude_cloud_availability', { projectId: 'p1' })
      expect(result).toEqual({ available: false, reason: 'Account "Acme" is signed out' })
    })
  })

  describe('askSideQuestion', () => {
    test('forwards camelCase args to ask_side_question and resolves to typed object', async () => {
      vi.mocked(invoke).mockResolvedValueOnce({ response: 'ok', synthetic: false })
      const result = await ipc.askSideQuestion('s1', 'q?')
      expect(invoke).toHaveBeenCalledWith('ask_side_question', { sessionId: 's1', question: 'q?' })
      expect(result).toEqual({ response: 'ok', synthetic: false })
    })

    test('resolves to null when CLI cannot answer', async () => {
      vi.mocked(invoke).mockResolvedValueOnce(null)
      const result = await ipc.askSideQuestion('s1', 'q?')
      expect(result).toBeNull()
    })

    test('rejects when invoke throws', async () => {
      vi.mocked(invoke).mockRejectedValueOnce(new Error('No active session'))
      await expect(ipc.askSideQuestion('s1', 'q?')).rejects.toThrow('No active session')
    })
  })

  describe('setResourceMonitorOverlayOpen', () => {
    test('invokes set_resource_monitor_overlay_open with { open: true }', async () => {
      vi.mocked(invoke).mockResolvedValueOnce(undefined)
      await ipc.setResourceMonitorOverlayOpen(true)
      expect(invoke).toHaveBeenCalledWith('set_resource_monitor_overlay_open', { open: true })
    })

    test('passes false through', async () => {
      vi.mocked(invoke).mockResolvedValueOnce(undefined)
      await ipc.setResourceMonitorOverlayOpen(false)
      expect(invoke).toHaveBeenCalledWith('set_resource_monitor_overlay_open', { open: false })
    })
  })

  describe('getResourceUsageNow', () => {
    test('invokes get_resource_usage_now and returns the sample', async () => {
      const sample = {
        total: { rssBytes: 1000, cpuPct: 1.5 },
        app: { rssBytes: 200, cpuPct: 0.5 },
        tasks: [
          { taskId: 'a', taskName: 'Task A', pid: 100, rssBytes: 800, cpuPct: 1.0 },
        ],
        sampledAtMs: 1234,
      }
      vi.mocked(invoke).mockResolvedValueOnce(sample)
      const result = await ipc.getResourceUsageNow()
      expect(invoke).toHaveBeenCalledWith('get_resource_usage_now')
      expect(result).toEqual(sample)
    })
  })

  describe('voice dictation', () => {
    test('each wrapper invokes its command with the documented argument keys', async () => {
      vi.mocked(invoke).mockResolvedValue(undefined)
      const cases: [() => Promise<unknown>, string, Record<string, unknown> | undefined][] = [
        [() => ipc.voiceStatus(), 'voice_status', undefined],
        [() => ipc.voiceSetEnabled(true), 'voice_set_enabled', { enabled: true }],
        [() => ipc.voiceSetLanguage('fr'), 'voice_set_language', { language: 'fr' }],
        [() => ipc.voiceSetHoldKey('right-option'), 'voice_set_hold_key', { key: 'right-option' }],
        [() => ipc.voiceBegin('task-3', 's1'), 'voice_begin', { window: 'task-3', draft: 's1' }],
        [() => ipc.voiceSetTarget('task-3', null), 'voice_set_target', { window: 'task-3', draft: null }],
        [() => ipc.voiceEnd(), 'voice_end', undefined],
        [() => ipc.voiceCancel(), 'voice_cancel', undefined],
        [() => ipc.voiceDownloadModel('whisper-turbo'), 'voice_download_model', { model: 'whisper-turbo' }],
        [() => ipc.voiceCancelDownload('whisper-turbo'), 'voice_cancel_download', { model: 'whisper-turbo' }],
        [() => ipc.voiceDeleteModel('whisper-turbo'), 'voice_delete_model', { model: 'whisper-turbo' }],
        [() => ipc.voiceRequestMicrophone(), 'voice_request_microphone', undefined],
        [() => ipc.voiceOpenAccessibilitySettings(), 'voice_open_accessibility_settings', undefined],
      ]
      for (const [call, command, args] of cases) {
        vi.mocked(invoke).mockClear()
        await call()
        if (args === undefined) expect(invoke).toHaveBeenCalledWith(command)
        else expect(invoke).toHaveBeenCalledWith(command, args)
      }
    })
  })

  describe('mcp server controls', () => {
    test('wrap the mcp commands', async () => {
      vi.mocked(invoke).mockResolvedValue(undefined)
      await ipc.getMcpStatus('s1')
      expect(invoke).toHaveBeenCalledWith('get_mcp_status', { sessionId: 's1' })
      await ipc.authenticateMcpServer('s1', 'linear')
      expect(invoke).toHaveBeenCalledWith('authenticate_mcp_server', { sessionId: 's1', serverName: 'linear' })
      await ipc.reconnectMcpServer('s1', 'linear')
      expect(invoke).toHaveBeenCalledWith('reconnect_mcp_server', { sessionId: 's1', serverName: 'linear' })
    })
  })
})
