import { createSignal } from 'solid-js'
import type { AgentSkill, AgentType } from '../types'
import * as ipc from '../lib/ipc'

export interface Command {
  name: string
  description: string
  category: 'app' | 'cli' | 'skill'
  /** If true, selecting from the palette inserts `/name ` instead of running immediately. */
  takesArgs?: boolean
  /** Restrict command to Claude sessions only. */
  claudeOnly?: boolean
}

/** Context needed to resolve commands and skills for a given composer. */
export interface SkillContext {
  agentKind: AgentType
  /** Active session id — scopes dynamic CLI slash commands from `system:init`. */
  sessionId?: string
  /** The session's account (null/absent: Default) - skills live in its home, so it keys both caches. */
  accountId?: string | null
  /** Repo root - coarse cache key and fallback scan root. */
  projectRoot: string
  /** Task id - fine cache key; skills differ per worktree. */
  taskId?: string
  /** Worktree path - scan root for fine cache refresh. */
  worktreePath?: string
}

/**
 * Built-in Verun UI-mode commands.
 * - `app` commands execute locally inside Verun (e.g. `/fork` uses Verun's own
 *   `forkInTask`, `/context` queries `get_context_usage`, `/clear` resets the session).
 * - `cli` commands (like `/compact`) are sent straight to the agent CLI.
 */
export const APP_COMMANDS: Command[] = [
  { name: 'compact', description: 'Compact conversation to free context (Tab to add focus instructions)', category: 'cli', claudeOnly: true },
  { name: 'context', description: 'Show current context window usage', category: 'app', claudeOnly: true },
  { name: 'cost', description: 'Show session cost and token usage', category: 'app' },
  { name: 'fork', description: 'Fork this session in the current task', category: 'app' },
  { name: 'model', description: 'Switch model (e.g. /model sonnet) or list models', category: 'app' },
  { name: 'plan', description: 'Toggle plan mode', category: 'app' },
  { name: 'think', description: 'Toggle extended thinking mode', category: 'app' },
  { name: 'fast', description: 'Toggle fast mode', category: 'app' },
  { name: 'rename', description: 'Rename the current session', category: 'app', takesArgs: true },
  { name: 'mcp', description: 'Show MCP server status', category: 'app', claudeOnly: true },
  { name: 'copy', description: 'Copy the last assistant reply to clipboard', category: 'app' },
  { name: 'clear', description: 'Clear the current session and start fresh', category: 'app' },
  { name: 'new-session', description: 'Create a new session on the current task', category: 'app' },
  { name: 'btw', description: 'Ask an ephemeral side question (not added to history)', category: 'app', takesArgs: true },
]

const APP_COMMAND_NAMES = new Set(
  APP_COMMANDS.filter(c => c.category === 'app').map(c => c.name),
)

const BUILTIN_NAMES = new Set(APP_COMMANDS.map(c => c.name))

/**
 * Interactive TUI-only Claude slash commands that rely on terminal UI prompts
 * or lifecycle actions and cannot run in headless `stream-json` UI mode.
 */
const UNSUPPORTED_TUI_COMMANDS = new Set([
  'add-dir',
  'agents',
  'allowed-tools',
  'buddy',
  'bug',
  'chrome',
  'color',
  'config',
  'desktop',
  'doctor',
  'effort',
  'exit',
  'export',
  'extra-usage',
  'feedback',
  'help',
  'hooks',
  'ide',
  'insights',
  'install-github-app',
  'keybindings',
  'login',
  'logout',
  'memory',
  'mobile',
  'output-style',
  'passes',
  'permissions',
  'plugin',
  'privacy-settings',
  'quit',
  'rate-limit-options',
  'release-notes',
  'reload-plugins',
  'remote-control',
  'resume',
  'rewind',
  'sandbox',
  'status',
  'statusline',
  'stickers',
  'tasks',
  'terminal-setup',
  'theme',
  'upgrade',
  'usage',
  'vim',
  'voice',
])

const KNOWN_CLI_DESCRIPTIONS: Record<string, string> = {
  init: 'Initialize CLAUDE.md for this repository',
  review: 'Review a pull request or recent changes',
  'pr-comments': 'Fetch and address pull request review comments',
  'security-review': 'Run a security review of pending changes',
}

export function isAppCommandName(name: string): boolean {
  return APP_COMMAND_NAMES.has(name.toLowerCase())
}

const byKey = new Map<string, AgentSkill[]>()
const byTask = new Map<string, AgentSkill[]>()
const cliCommandsBySession = new Map<string, string[]>()
const inFlight = new Set<string>()
const [version, setVersion] = createSignal(0)

const accountPart = (accountId: string | null | undefined) => accountId ?? 'default'
const coarseKey = (agent: AgentType, accountId: string | null | undefined, projectRoot: string) =>
  `${agent}|${accountPart(accountId)}|${projectRoot}`
// Starts with the task id: dropTaskSkills matches on that prefix.
const taskKey = (taskId: string, agent: AgentType, accountId: string | null | undefined) =>
  `${taskId}|${agent}|${accountPart(accountId)}`

export function setSessionCliCommands(sessionId: string, commands: string[]): void {
  const cleaned = commands
    .map(c => c.trim().replace(/^\/+/, ''))
    .filter(c => c.length > 0)
  cliCommandsBySession.set(sessionId, cleaned)
  setVersion(v => v + 1)
}

export function clearSessionCliCommands(sessionId: string): void {
  if (cliCommandsBySession.delete(sessionId)) {
    setVersion(v => v + 1)
  }
}

export function getSkills(ctx: SkillContext): AgentSkill[] {
  version()
  if (ctx.taskId) {
    const fine = byTask.get(taskKey(ctx.taskId, ctx.agentKind, ctx.accountId))
    if (fine) return fine
  }
  return byKey.get(coarseKey(ctx.agentKind, ctx.accountId, ctx.projectRoot)) ?? []
}

export function hasSkill(name: string, ctx: SkillContext): boolean {
  return getSkills(ctx).some(s => s.name === name)
}

async function loadCoarse(agent: AgentType, accountId: string | null | undefined, projectRoot: string): Promise<void> {
  const key = coarseKey(agent, accountId, projectRoot)
  if (byKey.has(key) || inFlight.has(key)) return
  inFlight.add(key)
  try {
    const skills = await ipc.listAgentSkills(agent, projectRoot, accountId ?? null)
    byKey.set(key, skills)
    setVersion(v => v + 1)
  } catch (e) {
    console.warn('coarse skill load failed:', e)
  } finally {
    inFlight.delete(key)
  }
}

export function refreshTaskSkills(ctx: SkillContext): void {
  if (!ctx.taskId) return
  const scan = ctx.worktreePath ?? ctx.projectRoot
  const key = taskKey(ctx.taskId, ctx.agentKind, ctx.accountId)
  if (inFlight.has(key)) return
  inFlight.add(key)
  ipc.listAgentSkills(ctx.agentKind, scan, ctx.accountId ?? null)
    .then(skills => {
      byTask.set(key, skills)
      setVersion(v => v + 1)
    })
    .catch(e => console.warn('task skill refresh failed:', e))
    .finally(() => inFlight.delete(key))
}

/** Ensure coarse cache is populated and kick off a background fine refresh. */
export function primeSkills(ctx: SkillContext): void {
  void loadCoarse(ctx.agentKind, ctx.accountId, ctx.projectRoot)
  refreshTaskSkills(ctx)
}

/** Drop fine-cached entries for a task (e.g. on archive/delete). */
export function dropTaskSkills(taskId: string): void {
  const prefix = `${taskId}|`
  let changed = false
  for (const key of Array.from(byTask.keys())) {
    if (key.startsWith(prefix)) {
      byTask.delete(key)
      changed = true
    }
  }
  if (changed) setVersion(v => v + 1)
}

export function filterCommands(query: string, ctx: SkillContext): Command[] {
  const skills = getSkills(ctx)
  const isClaude = ctx.agentKind === 'claude'
  const builtins = APP_COMMANDS.filter(c => !c.claudeOnly || isClaude)
  const skillNames = new Set(skills.map(s => s.name))

  const dynamicCli: Command[] = []
  if (isClaude && ctx.sessionId) {
    const reported = cliCommandsBySession.get(ctx.sessionId) ?? []
    const seen = new Set<string>()
    for (const rawName of reported) {
      const lower = rawName.toLowerCase()
      if (
        BUILTIN_NAMES.has(lower) ||
        UNSUPPORTED_TUI_COMMANDS.has(lower) ||
        skillNames.has(rawName) ||
        seen.has(lower)
      ) {
        continue
      }
      seen.add(lower)
      dynamicCli.push({
        name: rawName,
        description: KNOWN_CLI_DESCRIPTIONS[lower] ?? 'Claude Code slash command',
        category: 'cli',
      })
    }
  }

  const all: Command[] = [
    ...builtins,
    ...dynamicCli,
    ...skills.map(s => ({
      name: s.name,
      description: s.description,
      category: 'skill' as const,
    })),
  ]
  const q = query.toLowerCase().replace(/^\//, '')
  if (!q) return all
  return all.filter(c =>
    c.name.toLowerCase().includes(q) || c.description.toLowerCase().includes(q)
  )
}
