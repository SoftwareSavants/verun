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
  if (cmd === 'lookup_session_by_id') {
    const id = String((args as Record<string, unknown> | undefined)?.id ?? '').trim()
    const { DEMO_TASKS, DEMO_SESSIONS } = await import('../lib/seedData')
    const sess = DEMO_SESSIONS.find(s => s.id === id || s.resumeSessionId === id)
    if (sess) {
      const task = DEMO_TASKS.find(t => t.id === sess.taskId)
      if (task) return { kind: 'verunSession', task, session: sess }
    }
    const task = DEMO_TASKS.find(t => t.id === id)
    if (task) {
      const firstSess = DEMO_SESSIONS.find(s => s.taskId === task.id)
      return { kind: 'verunTask', task, sessionId: firstSess?.id ?? null }
    }
    return { kind: 'notFound' }
  }
  if (cmd === 'import_session_by_id') {
    const input = ((args as Record<string, unknown> | undefined)?.input ?? {}) as Record<string, unknown>
    const { DEMO_TASKS } = await import('../lib/seedData')
    const now = Date.now()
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
          portOffset: 0,
          archived: false,
          archivedAt: null,
          lastCommitMessage: null,
          parentTaskId: null,
          agentType: String(input.agentType ?? 'claude'),
        }
    const session = {
      id: `demo-sess-import-${now}`,
      taskId: targetTask.id,
      name: String(input.title ?? input.resumeId ?? 'Imported session'),
      status: 'idle',
      agentType: String(input.agentType ?? 'claude'),
      model: input.model ? String(input.model) : null,
      resumeSessionId: String(input.resumeId ?? ''),
      startedAt: now,
      endedAt: null,
      closedAt: null,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheCreationTokens: 0,
      costUsd: 0,
      sessionCwd: targetTask.worktreePath,
      viewMode: 'chat',
      accountId: null,
    }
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
