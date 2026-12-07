// Dev-only browser harness: renders the real app outside Tauri with mocked
// IPC over the demo seed data, so UI can be screenshotted headlessly.
// Run with: VITE_DEMO_MODE=true pnpm exec vite, then open /uilab.html
import { mockIPC, mockWindows } from '@tauri-apps/api/mocks'

const params = new URLSearchParams(location.search)
const theme = params.get('theme') ?? 'dark'
document.documentElement.dataset.theme = theme
try {
  localStorage.setItem('verun:appearance', JSON.stringify({ mode: theme }))
  // Notification permission toast is noise for screenshots.
  localStorage.setItem('verun:notificationsPrompted', 'true')
} catch { /* ignore */ }

const FIXED: Record<string, unknown> = {
  default_bootstrap_dir: '/Users/dev/code',
  pty_list_for_task: [],
  ensure_quick_project: { id: 'quick-tasks', name: 'Quick tasks', repoPath: '/Users/dev', baseBranch: '', setupHook: '', destroyHook: '', startCommand: '', autoStart: false, createdAt: 1, defaultAgentType: 'claude' },
  inspect_task_directory: { path: '/Users/dev', isGit: false, branch: '' },
  get_repo_info: { root: '/Users/dev/verun', currentBranch: 'main', branches: ['main', 'develop', 'release/0.16'] },
  // One agent blocked on the user, so "needs me" is represented on the floor.
  session_activity_snapshot: [{
    sessionId: 'demo-sess-perf-1', launch: 'uilab', revision: 1, phase: 'waiting',
    harness: 'claude', source: 'uilab', coverage: 'full', pending: ['Bash'],
  }],
}
const unknown = new Set<string>()
mockWindows('main')
mockIPC(async (cmd, args) => {
  if (!unknown.has(cmd)) { unknown.add(cmd); console.debug('[uilab] unmocked', cmd) }
  const a = (args as Record<string, unknown> | undefined) ?? {}
  if (cmd === 'list_available_agents') {
    const { DEMO_AGENTS } = await import('../lib/seedData')
    return DEMO_AGENTS
  }
  if (cmd === 'create_session') {
    const { DEMO_SESSIONS } = await import('../lib/seedData')
    const now = Date.now()
    const session = {
      id: `demo-sess-${now}`,
      taskId: String(a.taskId ?? 'demo-task-md'),
      name: null,
      resumeSessionId: null,
      status: 'idle' as const,
      startedAt: now,
      endedAt: null,
      totalCost: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
      parentSessionId: null,
      forkedAtMessageUuid: null,
      agentType: (a.agentType ? String(a.agentType) : 'claude') as import('../types').AgentType,
      model: a.model ? String(a.model) : null,
      closedAt: null,
      accountId: null,
    }
    DEMO_SESSIONS.push(session)
    return session
  }
  if (cmd === 'create_task') {
    const { DEMO_TASKS, DEMO_SESSIONS } = await import('../lib/seedData')
    const now = Date.now()
    const prompt = String(a.initialPrompt ?? a.name ?? 'New task').trim()
    const name = prompt.slice(0, 48) || 'New task'
    const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 24) || 'task'
    const agentType = (a.agentType ? String(a.agentType) : 'claude') as import('../types').AgentType
    const task = {
      id: `demo-task-${now}`,
      projectId: String(a.projectId ?? 'demo-proj-verun'),
      name,
      worktreePath: String(a.directory ?? `/Users/dev/verun/.verun/worktrees/${slug}`),
      branch: `feat/${slug}`,
      createdAt: now,
      mergeBaseSha: null,
      portOffset: DEMO_TASKS.length,
      archived: false,
      archivedAt: null,
      lastCommitMessage: null,
      parentTaskId: null,
      agentType,
    }
    const session = {
      id: `demo-sess-${now}`,
      taskId: task.id,
      name: null,
      resumeSessionId: null,
      status: 'idle' as const,
      startedAt: now,
      endedAt: null,
      totalCost: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
      parentSessionId: null,
      forkedAtMessageUuid: null,
      agentType,
      model: a.model ? String(a.model) : null,
      closedAt: null,
      accountId: null,
    }
    DEMO_TASKS.unshift(task)
    DEMO_SESSIONS.push(session)
    return { task, session }
  }
  if (cmd === 'reopen_session') {
    const { DEMO_SESSIONS, DEMO_CLOSED_SESSIONS } = await import('../lib/seedData')
    const sid = String(a.sessionId ?? '')
    const idx = DEMO_CLOSED_SESSIONS.findIndex(s => s.id === sid)
    if (idx !== -1) {
      const [closed] = DEMO_CLOSED_SESSIONS.splice(idx, 1)
      const reopened = { ...closed, closedAt: null, status: 'idle' as const }
      DEMO_SESSIONS.push(reopened)
      return reopened
    }
    return DEMO_SESSIONS.find(s => s.id === sid) ?? null
  }
  if (cmd === 'close_session') {
    const { DEMO_SESSIONS, DEMO_CLOSED_SESSIONS } = await import('../lib/seedData')
    const sid = String(a.sessionId ?? '')
    const idx = DEMO_SESSIONS.findIndex(s => s.id === sid)
    if (idx !== -1) {
      const [open] = DEMO_SESSIONS.splice(idx, 1)
      DEMO_CLOSED_SESSIONS.unshift({ ...open, closedAt: Date.now() })
    }
    return null
  }
  if (cmd === 'rename_session') {
    const { DEMO_SESSIONS } = await import('../lib/seedData')
    const s = DEMO_SESSIONS.find(x => x.id === String(a.sessionId ?? ''))
    if (s) s.name = a.name ? String(a.name) : null
    return null
  }
  if (cmd === 'adopt_outside_session') {
    const { DEMO_SESSIONS, DEMO_OUTSIDE_SESSIONS } = await import('../lib/seedData')
    const taskId = String(a.taskId ?? 'demo-task-md')
    const outside = (a.session ?? {}) as Record<string, unknown>
    const list = DEMO_OUTSIDE_SESSIONS[taskId]
    if (list) {
      const idx = list.findIndex(o => o.resumeId === String(outside.resumeId ?? ''))
      if (idx !== -1) list.splice(idx, 1)
    }
    const now = Date.now()
    const session = {
      id: `demo-sess-adopt-${now}`,
      taskId,
      name: outside.title ? String(outside.title) : 'Adopted session',
      resumeSessionId: outside.resumeId ? String(outside.resumeId) : null,
      status: 'idle' as const,
      startedAt: now,
      endedAt: null,
      totalCost: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
      parentSessionId: null,
      forkedAtMessageUuid: null,
      agentType: (outside.agentType ? String(outside.agentType) : 'claude') as import('../types').AgentType,
      model: null,
      closedAt: null,
      accountId: null,
    }
    DEMO_SESSIONS.push(session)
    return session
  }
  if (cmd === 'lookup_session_by_id') {
    const id = String(a.id ?? '').trim()
    const { DEMO_TASKS, DEMO_SESSIONS, DEMO_CLOSED_SESSIONS, DEMO_EXTERNAL_DISK_SESSIONS } = await import('../lib/seedData')
    const openSess = DEMO_SESSIONS.find(s => s.id === id || s.resumeSessionId === id)
    if (openSess) {
      const task = DEMO_TASKS.find(t => t.id === openSess.taskId)
      if (task) return { kind: 'verunSession', task, session: openSess }
    }
    const closedSess = DEMO_CLOSED_SESSIONS.find(s => s.id === id || s.resumeSessionId === id)
    if (closedSess) {
      const task = DEMO_TASKS.find(t => t.id === closedSess.taskId)
      if (task) return { kind: 'verunSession', task, session: closedSess }
    }
    const task = DEMO_TASKS.find(t => t.id === id)
    if (task) {
      const firstSess = DEMO_SESSIONS.find(s => s.taskId === task.id)
      return { kind: 'verunTask', task, sessionId: firstSess?.id ?? null }
    }
    const ext = DEMO_EXTERNAL_DISK_SESSIONS.find(e => e.session.resumeId === id)
    if (ext) return { kind: 'outsideSession', session: ext.session, matchedProjectId: ext.matchedProjectId }
    return { kind: 'notFound' }
  }
  if (cmd === 'import_session_by_id') {
    const input = (a.input ?? {}) as Record<string, unknown>
    const { DEMO_TASKS, DEMO_SESSIONS } = await import('../lib/seedData')
    const now = Date.now()
    const agentType = (input.agentType ? String(input.agentType) : 'claude') as import('../types').AgentType
    const targetTask = input.targetTaskId
      ? DEMO_TASKS.find(t => t.id === input.targetTaskId) ?? DEMO_TASKS[0]
      : {
          id: `demo-task-import-${now}`,
          projectId: String(input.projectId ?? 'demo-proj-verun'),
          name: String(input.title ?? input.resumeId ?? 'Imported task'),
          worktreePath: '/Users/dev/verun/.worktrees/imported',
          branch: 'imported-session',
          createdAt: now,
          mergeBaseSha: null,
          portOffset: DEMO_TASKS.length,
          archived: false,
          archivedAt: null,
          lastCommitMessage: null,
          parentTaskId: null,
          agentType,
        }
    if (!input.targetTaskId) DEMO_TASKS.unshift(targetTask)
    const session = {
      id: `demo-sess-import-${now}`,
      taskId: targetTask.id,
      name: String(input.title ?? input.resumeId ?? 'Imported session'),
      status: 'idle' as const,
      agentType,
      model: null,
      resumeSessionId: String(input.resumeId ?? ''),
      startedAt: now,
      endedAt: null,
      closedAt: null,
      totalCost: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
      parentSessionId: null,
      forkedAtMessageUuid: null,
      accountId: null,
    }
    DEMO_SESSIONS.push(session)
    return { task: targetTask, session }
  }
  if (cmd in FIXED) return FIXED[cmd]
  if (/^(list|get_all)_|_snapshot$|_in_progress$/.test(cmd)) return []
  return null
}, { shouldMockEvents: true })

if (params.get('fixture') === 'scale') (await import('./scale')).seedScale()
if (params.get('fixture') === 'recent') (await import('./scale')).seedRecentView()
if (params.get('fixture') === 'long') await (await import('./scale')).seedLongTranscript()
if (params.get('fixture') === 'chat') await (await import('./chat')).seedChat()
if (params.get('fixture') === 'catchup') await (await import('./catchup')).seedCatchUp()
if (params.get('fixture') === 'agents-resumed') await (await import('./agents')).seedResumedAgent()
if (params.get('fixture') === 'agents') await (await import('./agents')).seedAgents(params.get('flat') === '1')
if (params.get('fixture') === 'working') await (await import('./working')).seedWorking()

await import('../index')

// Load PR / CI state for every task, as the live app does once remotes are polled.
{
  const [{ refreshTaskGit }, { tasks }] = await Promise.all([import('../store/git'), import('../store/tasks')])
  setTimeout(() => { for (const t of tasks) void refreshTaskGit(t.id, { local: false, remote: true }) }, 800)
}
