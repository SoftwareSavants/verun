export type SessionStatus = "running" | "idle" | "done" | "error" | "background";

export interface Project {
  id: string;
  name: string;
  repoPath: string;
  baseBranch: string;
  setupHook: string;
  destroyHook: string;
  startCommand: string;
  autoStart: boolean;
  createdAt: number;
  defaultAgentType: AgentType;
}

export type AgentType = "claude" | "codex" | "antigravity" | "grok" | "cursor" | "opencode";

export const AGENT_DISPLAY_NAMES: Record<AgentType, string> = {
  claude: "Claude Code",
  codex: "Codex",
  antigravity: "Antigravity",
  grok: "Grok",
  cursor: "Cursor",
  opencode: "OpenCode",
};

export interface Task {
  id: string;
  projectId: string;
  name: string | null;
  worktreePath: string;
  existingDirectory?: boolean;
  isGit?: boolean;
  branch: string;
  createdAt: number;
  mergeBaseSha: string | null;
  portOffset: number;
  archived: boolean;
  archivedAt: number | null;
  lastCommitMessage: string | null;
  parentTaskId: string | null;
  agentType: AgentType; // legacy DB column, not used - agent lives on sessions
}

export interface Session {
  id: string;
  taskId: string;
  name: string | null;
  resumeSessionId: string | null;
  status: SessionStatus;
  error?: string;
  startedAt: number;
  endedAt: number | null;
  totalCost: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  parentSessionId: string | null;
  forkedAtMessageUuid: string | null;
  agentType: AgentType;
  model: string | null;
  closedAt: number | null;
  /** The extra login this session runs on. `null` is the Default account. */
  accountId: string | null;
}

/** A Claude Code session started outside Verun in a task's folder. */
export interface OutsideSession {
  agentType: AgentType
  resumeId: string
  title: string
  updatedAt: number
  sourceCwd: string
  accountId: string | null
}

export interface OutputLine {
  id: number;
  sessionId: string;
  line: string;
  emittedAt: number;
}

export interface Step {
  id: string;
  sessionId: string;
  message: string;
  attachmentsJson: string | null;
  armed: boolean;
  model: string | null;
  planMode: boolean | null;
  thinkingMode: boolean | null;
  fastMode: boolean | null;
  sortOrder: number;
  createdAt: number;
}

export interface TaskWithSession {
  task: Task;
  session: Session;
}

export interface RepoInfo {
  root: string;
  currentBranch: string;
  branches: string[];
}

export type ModelId = string;

export interface ModelOption {
  id: string;
  label: string;
  description: string;
  minVersion?: string;
}

export interface AgentSkill {
  name: string;
  description: string;
}

/**
 * Which account a new session should run on. `projectDefault` is the project's
 * account for the harness, and what leaving the choice out means; `default` is
 * the user's own CLI login, whatever the project uses.
 */
export type AccountSelection =
  | { kind: "projectDefault" }
  | { kind: "default" }
  | { kind: "account"; id: string };

/** What the UI needs to offer added accounts of a harness. */
export interface AccountSupport {
  login: boolean;
  logout: boolean;
  existingDir: boolean;
  requiredSecret: string | null;
  loginHint: string | null;
  logoutHint: string | null;
  minCliVersion: string | null;
  blockedReason: string | null;
}

export type SignInStatus = "signedIn" | "signedOut" | "apiKey" | "unknown";

/** Who a harness is signed in as, read from the files its CLI keeps. */
export interface AccountIdentity {
  status: SignInStatus;
  email: string | null;
  orgName: string | null;
  plan: string | null;
  providers: string[];
}

/** One env var an account adds to its processes. A secret's value stays in the keychain, so it is `null` here. */
export interface AccountEnvVar {
  key: string;
  value: string | null;
  secret: boolean;
}

/** An added account, with who is signed in to it right now. */
export interface Account {
  id: string;
  agentType: AgentType;
  label: string;
  color: string;
  configDir: string;
  /** Verun created `configDir`, so it may delete it with the account. */
  managedDir: boolean;
  env: AccountEnvVar[];
  /** Set once the account is removed. It stays listed so its sessions keep their history. */
  removedAt: number | null;
  createdAt: number;
  identity: AccountIdentity;
}

/** The Default account of a harness: the user's own CLI login. */
export interface DefaultAccount {
  agentType: AgentType;
  identity: AccountIdentity;
}

/** A project's chosen account for one harness. No entry means Default. */
export interface ProjectAccount {
  projectId: string;
  agentType: AgentType;
  accountId: string;
}

export interface AccountsSnapshot {
  accounts: Account[];
  defaults: DefaultAccount[];
  projectAccounts: ProjectAccount[];
}

/** A secret with `value: null` keeps the value already stored. */
export interface AccountEnvInput {
  key: string;
  value: string | null;
  secret: boolean;
}

export interface NewAccountInput {
  agentType: AgentType;
  label: string;
  color: string;
  /** A folder the user already logged in from. `null`: Verun makes one. */
  existingDir: string | null;
  env: AccountEnvInput[];
}

export interface UpdateAccountInput {
  id: string;
  label: string;
  color: string;
  env: AccountEnvInput[];
}

/** What a terminal does for an account: run the harness's own login or logout command. */
export type AccountTerminalAction = "login" | "logout";

/** A login or logout terminal that is running. Its output goes through the usual PTY commands and events. */
export interface AccountTerminal {
  terminalId: string;
  /** What the user does in the terminal when the command alone does not finish the job. */
  hint: string | null;
}

export interface AgentInfo {
  id: AgentType;
  name: string;
  installHint: string;
  updateHint: string;
  docsUrl: string;
  models: ModelOption[];
  installed: boolean;
  cliVersion?: string;
  supportsStreaming: boolean;
  supportsResume: boolean;
  supportsPlanMode: boolean;
  supportsModelSelection: boolean;
  supportsEffort: boolean;
  supportsSkills: boolean;
  supportsAttachments: boolean;
  supportsFork: boolean;
  /** null: the harness has no added accounts, only the Default login. */
  accountSupport: AccountSupport | null;
}

/**
 * In-memory attachment held briefly by the composer between paste/drop and
 * upload. Once `uploadAttachment` returns, the bytes are dropped and the
 * composer holds the resulting `AttachmentRef` instead.
 */
export interface Attachment {
  name: string;
  mimeType: string;
  data: Uint8Array;
}

/**
 * Reference to a blob in the content-addressed store. This is the persistent
 * shape used in Step.attachmentsJson and OutputItem.userMessage.images;
 * bytes are fetched lazily via `getBlob(hash)` only when rendered.
 */
export interface AttachmentRef {
  hash: string;
  mimeType: string;
  name: string;
  size: number;
}

/**
 * Raw blob handle returned by the upload command. `AttachmentRef` is just
 * `BlobRef` with a user-facing filename glued on.
 */
export interface BlobRef {
  hash: string;
  mime: string;
  size: number;
}

export interface StorageStats {
  totalBytes: number;
  referencedBytes: number;
  unreferencedBytes: number;
  blobCount: number;
  referencedCount: number;
  unreferencedCount: number;
}

/** Result of `create_session_handoff`: the new session plus the packet for its first message. */
export interface SessionHandoff {
  session: Session;
  /** The handoff packet, stored as a markdown file to attach to the first message. */
  attachment: AttachmentRef;
  includedTurns: number;
  omittedTurns: number;
  /** Full transcript of the source session, written for the target agent to read. */
  transcriptPath: string | null;
}

// Structured output items from Claude's stream-json protocol

export interface PlanStep {
  status: string;
  step: string;
}

/**
 * Live state of a Claude background task (subagent or background shell), from
 * its `task_started` / `task_progress` / `task_updated` / `task_notification`
 * events. Each event carries only the fields it knows; later ones win.
 */
export interface AgentProgress {
  taskId: string;
  /** The Agent (or Bash) tool call that started the task. */
  toolUseId?: string;
  /** `local_agent` for subagents, `local_bash` for background shells. */
  taskType?: string;
  description?: string;
  subagentType?: string;
  /** running | completed | failed | stopped | killed | cancelled | error */
  status?: string;
  isBackgrounded?: boolean;
  totalTokens?: number;
  toolUses?: number;
  durationMs?: number;
  lastToolName?: string;
  /** The step the agent is on now, e.g. "Confirm the revert". */
  activity?: string;
  summary?: string;
  error?: string;
  startedAt?: number;
  endedAt?: number;
}

export type OutputItem =
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string }
  | {
      kind: "toolStart";
      tool: string;
      input: string;
      /** The tool_use id, when the agent reports one (absent in old rows). */
      id?: string;
    }
  | { kind: "toolResult"; text: string; isError: boolean; toolUseId?: string }
  /** An item produced by a Claude subagent, nested under the Agent call that spawned it. */
  | { kind: "subagent"; parentToolUseId: string; item: OutputItem }
  | ({ kind: "agentProgress" } & AgentProgress)
  | { kind: "system"; text: string }
  | { kind: "compactBoundary"; trigger?: string; preTokens?: number }
  | { kind: "errorMessage"; message: string; raw?: string }
  | {
      kind: "turnEnd";
      status: string;
      timestamp?: number;
      cost?: number;
      inputTokens?: number;
      outputTokens?: number;
      cacheReadTokens?: number;
      cacheWriteTokens?: number;
      error?: string;
    }
  | { kind: "turnSnapshot"; messageUuid: string }
  | {
      kind: "userMessage";
      text: string;
      images?: AttachmentRef[];
      /** Non-image attachments (e.g. a handoff packet), shown as file chips. */
      files?: AttachmentRef[];
      timestamp?: number;
      /**
       * Set when this turn was synthesised by Verun's wakeup scheduler
       * (issue #230) rather than typed by the human. Carries the model's
       * own `reason` string from the ScheduleWakeup tool call so the chat
       * can render a system marker instead of a user bubble.
       */
      wakeupReason?: string;
    }
  | {
      /**
       * User message replayed from a Claude JSONL transcript (terminal mode).
       * `isMeta` mirrors the CLI's `isMeta` flag — true for CLI-synthesised
       * turns such as ScheduleWakeup follow-ups, false for real human input.
       */
      kind: "transcriptUserMessage";
      text: string;
      isMeta?: boolean;
    }
  | { kind: "planUpdate"; items: PlanStep[]; explanation?: string }
  | { kind: "diffUpdate"; diff: string }
  | { kind: "codexPlanDelta"; itemId: string; delta: string }
  | { kind: "codexPlanReady"; itemId: string; text: string; filePath?: string }
  | { kind: "raw"; text: string };

export interface SessionOutputEvent {
  sessionId: string;
  items: OutputItem[];
}

export interface SessionStatusEvent {
  sessionId: string;
  status: SessionStatus;
  error?: string;
}

export interface RateLimitInfo {
  sessionId: string;
  /** Rate limits belong to the account the session runs on; see `accountKey`. */
  accountKey: string;
  /** Quota decision reported by Claude ("allowed", "allowed_warning", "rejected"). */
  status?: string;
  resetsAt: number;
  overageResetsAt: number;
  rateLimitType: string;
  overageStatus: string;
  isUsingOverage: boolean;
}

// Extra fields the Claude CLI attaches to some approvals.
export interface ApprovalPrompt {
  /** The card itself is how the user responds; never auto-approved. */
  requiresUserInteraction: boolean;
  /** Deny is the safe default; Enter must not approve. */
  defaultToNo: boolean;
  title?: string;
  displayName?: string;
  description?: string;
  mcpServer?: string;
}

export interface ToolApprovalRequest {
  requestId: string;
  sessionId: string;
  toolName: string;
  toolInput: Record<string, unknown>;
  prompt?: ApprovalPrompt;
  /** The tool_use id being approved, so a subagent's request can be traced to its block. */
  toolUseId?: string;
}

export interface McpServerStatus {
  name: string;
  /** connected | failed | needs-auth | pending | disabled */
  status: string;
  error?: string;
}

// Policy types

export type TrustLevel = "normal" | "full_auto" | "supervised";

export interface AuditEntry {
  id: number;
  sessionId: string;
  taskId: string;
  toolName: string;
  toolInputSummary: string;
  decision: string;
  reason: string;
  createdAt: number;
}

export interface PolicyAutoApprovedEvent {
  sessionId: string;
  toolName: string;
  toolInputSummary: string;
  decision: string;
  reason: string;
}

/** A Claude session on the Auto tier runs without Claude's auto mode (its
 *  model or account can't use it), so Verun asks instead. */
export interface AutoModeUnavailableEvent {
  sessionId: string;
  /** What gave it away, for the log. */
  reason: string | null;
}

// Git types

export type ConflictKind =
  | 'bothModified'
  | 'bothAdded'
  | 'bothDeleted'
  | 'addedByUs'
  | 'addedByThem'
  | 'deletedByUs'
  | 'deletedByThem'

export interface FileStatus {
  path: string;
  indexStatus: string; // single character: ' ', 'M', 'A', 'D', 'R', 'C', 'U', '?'
  worktreeStatus: string; // single character: ' ', 'M', 'D', 'U', '?'
  conflict: ConflictKind | null;
  oldPath?: string;
}

export interface FileDiffStats {
  path: string;
  insertions: number;
  deletions: number;
}

export interface GitStatus {
  files: FileStatus[];
  stats: FileDiffStats[];
  totalInsertions: number;
  totalDeletions: number;
}

export interface DiffLine {
  kind: string;
  content: string;
  oldLineNumber?: number;
  newLineNumber?: number;
}

export interface DiffHunk {
  oldStart: number;
  oldCount: number;
  newStart: number;
  newCount: number;
  header: string;
  lines: DiffLine[];
}

export interface FileDiff {
  path: string;
  status: string;
  hunks: DiffHunk[];
  stats: FileDiffStats;
  totalLines: number;
}

export interface DiffContents {
  path: string;
  status: string;
  oldText: string;
  newText: string;
  binary: boolean;
}

export interface BranchCommit {
  hash: string;
  shortHash: string;
  message: string;
  author: string;
  timestamp: number;
  filesChanged: number;
  insertions: number;
  deletions: number;
}

export interface GitHubRepo {
  owner: string;
  name: string;
  url: string;
}

export interface PrInfo {
  number: number;
  url: string;
  state: string;
  title: string;
  body?: string;
  mergeable: string;
  isDraft: boolean;
}

export interface GhStatus {
  installed: boolean
  authenticated: boolean
  /** `true` when `gh auth status` couldn't reach GitHub (DNS lookup failed,
   * connection refused, timed out, etc.). Lets the UI distinguish "no wifi"
   * from "you need to sign in". */
  offline: boolean
  account: string | null
}

export interface RemoteRepo {
  nameWithOwner: string
  description: string | null
  url: string
  sshUrl: string
  isPrivate: boolean
  isFork: boolean
  isArchived: boolean
  updatedAt: string | null
  starCount: number
  /** Owner avatar — the org's logo for org repos, the user's photo for personal repos. */
  ownerAvatarUrl: string | null
  /** "User" or "Organization". */
  ownerType: string | null
}

export interface CiCheck {
  name: string;
  status: string;
  url: string;
}

export interface GitHubOverviewSnapshot {
  github: GitHubRepo | null;
  branchUrl: string | null;
  pr: PrInfo | null;
  checks: CiCheck[];
  fetchedAt: number;
  staleAt: number;
  expiresAt: number;
  isStale: boolean;
  fromCache: boolean;
}

export type WorkflowRunState =
  | "queued"
  | "running"
  | "success"
  | "failure"
  | "cancelled"
  | "skipped";

export interface WorkflowRun {
  databaseId: number;
  number: number;
  workflowName: string;
  state: WorkflowRunState;
  url: string;
  createdAt: string;
  headSha: string;
  headBranch: string;
  event: string;
}

export interface WorkflowJob {
  databaseId: number;
  name: string;
  state: WorkflowRunState;
  startedAt: string | null;
  completedAt: string | null;
  url: string;
}

export interface GitHubActionsSnapshot {
  runs: WorkflowRun[];
  fetchedAt: number;
  staleAt: number;
  expiresAt: number;
  isStale: boolean;
  fromCache: boolean;
}

export interface WorkflowJobsSnapshot {
  runId: number;
  jobs: WorkflowJob[];
  fetchedAt: number;
  staleAt: number;
  expiresAt: number;
  isStale: boolean;
  fromCache: boolean;
}

export interface WorkflowLogSnapshot {
  jobId: number;
  text: string;
  fetchedAt: number;
  staleAt: number;
  expiresAt: number;
  isStale: boolean;
  fromCache: boolean;
}

export type RemoteFetchMode =
  | "cache-first"
  | "stale-while-revalidate"
  | "network-only";

export interface GitHubDebugEvent {
  taskId: string;
  scope: string;
  stage: string;
  mode?: RemoteFetchMode | "event";
  cacheState?: "miss" | "fresh" | "stale";
  fromCache?: boolean;
  durationMs?: number;
  detail?: string;
  emittedAt: number;
}

// Terminal / PTY types

export interface TerminalInstance {
  id: string;
  taskId: string;
  name: string;
  hookType?: "setup" | "destroy";
  isStartCommand?: boolean;
  /** Scrollback to replay into xterm on first mount (from Rust ring buffer).
   *  Consumed and cleared by ShellTerminal. */
  initialReplay?: { data: string; seq: number };
}

export interface PtySpawnResult {
  terminalId: string;
  shellName: string;
}

export interface PtyOutputEvent {
  terminalId: string;
  /** Batch acknowledgement token, independent of the replay byte offset. */
  sequence: number;
  data: string;
  /** Total bytes written to the PTY including this chunk. Used to dedupe live
   *  events against the snapshot returned by pty_list_for_task. */
  seq: number;
}

export interface PtyExitedEvent {
  terminalId: string;
  exitCode?: number;
}

export interface PtyListEntry {
  terminalId: string;
  taskId: string;
  name: string;
  isStartCommand: boolean;
  hookType?: string | null;
  bufferedOutput: string;
  seq: number;
}

// File tree types

export interface FileEntry {
  name: string;
  relativePath: string;
  isDir: boolean;
  isSymlink: boolean;
  size: number | null;
  isGitignored: boolean;
}

export interface FileTreeChangedEvent {
  taskId: string;
  path: string;
  /** After `.gitignore` / `.git/info/exclude` edits — reload all cached tree dirs for this task. */
  ignoreRulesChanged?: boolean;
}

// Diagnostics / Problems

export type DiagnosticSeverity = "error" | "warning" | "info" | "hint";

export interface Problem {
  file: string; // relative path within worktree
  line: number; // 1-based for display
  column: number; // 1-based for display
  endLine: number;
  endColumn: number;
  severity: DiagnosticSeverity;
  message: string;
  code?: string | number;
  source: string; // 'typescript', 'eslint', etc.
}

// Side question (/btw) - ephemeral Q/A while a turn is mid-stream.
// Q/A never enters conversation history nor `output_lines`.
export interface SideQuestionResponse {
  response: string;
  synthetic: boolean;
}

/** Clipboard contents shaped for pasting (see `read_clipboard_paste`). */
export type ClipboardPaste =
  | { kind: 'files'; paths: string[] }
  | { kind: 'image'; path: string }
  | { kind: 'text'; text: string }

/** Persisted delayed follow-up wakeup for a session (see `scheduled_wakeups`). */
export interface ScheduledWakeup {
  id: string;
  sessionId: string;
  prompt: string;
  reason: string | null;
  fireAt: number;
  createdAt: number;
  firedAt: number | null;
}

export interface WakeupChangedEvent {
  sessionId: string;
  wakeup: ScheduledWakeup | null;
}
