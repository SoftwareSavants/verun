import { TaskHeading } from './TaskHeading';
import { copyToClipboard } from '../lib/clipboard';
import { clsx } from "clsx";
import {
  AlertCircle,
  Archive,
  ArrowRightLeft,
  ChevronDown,
  ClipboardCopy,
  CornerUpRight,
  FolderOpen,
  GitBranch,
  GitCompare,
  Loader2,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Play,
  Plus,
  RotateCcw,
  Square,
  Terminal,
  TerminalSquare,
  Trash2,
  X,
} from "lucide-solid";
import {
  Component,
  For,
  Show,
  Suspense,
  createEffect,
  createSignal,
  lazy,
  on,
  onCleanup,
  untrack,
} from "solid-js";
import cursorIcon from "../assets/icons/cursor.svg?raw";
import finderIcon from "../assets/icons/finder.svg?raw";
import vscodeIcon from "../assets/icons/vscode.svg?raw";
import zedIcon from "../assets/icons/zed.svg?raw";
import { agentIcon } from "../lib/agents";
import { failureText } from "../lib/accountErrors";
import { getFileIcon } from "../lib/fileIcons";
import * as ipc from "../lib/ipc";
import { openNewSession } from "../lib/newSession";
import { fileManagerName } from "../lib/platform";
import { canUseTerminalView } from "../lib/terminalMode";
import {
  cancelCloseTab,
  closeAllTabs,
  closeOtherTabs,
  forceCloseTab,
  mainView,
  openTabs,
  pendingClose,
  pinTab,
  requestCloseTab,
  restoreTabState,
  revealFileInTree,
  setActiveTab,
  setMainView,
} from "../store/editorView";
import { problemSeverityForPath } from "../store/problems";
import { projectById, projects } from "../store/projects";
import {
  abortMessage,
  closeSession,
  handOffSession,
  isHandoffSession,
  loadOutputLines,
  loadSessions,
  moveSessionToNewTask,
  outputItems,
  renameSession,
  reopenSession,
  adoptOutsideSession,
  sessionById,
  sessionCosts,
  sessionsForTask,
} from "../store/sessions";
import { sessionViewMode } from "../store/sessionViewMode";
import { agents } from "../store/agents";
import { openModelPicker } from "../store/modelPicker";
import { isSetupRunning, setupError, setupFailed } from "../store/setup";
import { sideQuestionPanelData } from "../store/sideQuestion";
import { loadSteps } from "../store/steps";
import { forkInTask, forkToNewTask } from "../store/fork";
import { initTaskContext } from "../store/taskContext";
import {
  getTaskError,
  isTaskCreating,
  getCloudTaskPhase,
  removePlaceholderTask,
  restoreTask,
  retryTaskCreation,
  taskById,
} from "../store/tasks";
import {
  isStartCommandRunning,
  refitActiveTerminal,
  setActiveTerminalForTask,
  spawnStartCommand,
  startCommandTerminalId,
  stopStartCommand,
} from "../store/terminals";
import {
  addToast,
  clearSessionUnread,
  consumePendingSessionNav,
  focusOrSelectTask,
  getLastSessionForTask,
  isSessionUnread,
  pickAndAddProject,
  rightPanelWidth,
  selectedSessionId,
  selectedTaskId,
  setRightPanelWidth,
  setSelectedSessionIdForTask,
  setShowBtsBuilder,
  setShowCloneRepo,
  setShowSettings,
  setShowTerminal,
  setTerminalHeight,
  setTerminalHeightAndPersist,
  showTerminal,
  terminalHeight,
  toggleTerminal,
} from "../store/ui";
import type { AccountSelection, AgentType, OutsideSession, Session } from "../types";
import { AGENT_DISPLAY_NAMES } from "../types";
import { AccountDot } from "./AccountDot";
import { ChatView } from "./ChatView";
import { ClaudeViewToggle } from "./ClaudeViewToggle";
import { SessionForkButton } from "./SessionForkButton";
import { ConfirmDialog } from "./ConfirmDialog";
import { ContextMenu } from "./ContextMenu";
const FileViewer = lazy(() => import("./FileViewer").then(m => ({ default: m.FileViewer })));
import { GitActions, hasGitActionsContent } from "./GitActions";
import { GithubIcon } from "./icons/GithubIcon";
import { MessageInput } from "./MessageInput";
import { NewSessionMenu } from "./NewSessionMenu";
import { QuickOpen } from "./QuickOpen";
import { RightPanel } from "./RightPanel";
const SessionTerminal = lazy(() => import("./SessionTerminal").then(m => ({ default: m.SessionTerminal })));
import { AgentStrip } from "./AgentStrip";
import { selectSettingsSection } from "../store/settingsNav";
import { SideQuestionPanel } from "./SideQuestionPanel";
import { StepList } from "./StepList";
import SvgIcon from "./SvgIcon";
const TerminalPanel = lazy(() => import("./TerminalPanel").then(m => ({ default: m.TerminalPanel })));

function formatDuration(ms: number): string {
  const secs = Math.floor(ms / 1000);
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  const remSecs = secs % 60;
  if (mins < 60) return `${mins}m ${remSecs}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${remMins}m`;
}

function SessionTime(props: { session: Session }) {
  const [now, setNow] = createSignal(Date.now());

  createEffect(() => {
    if (props.session.status !== "running") return;
    setNow(Date.now());
    const interval = setInterval(() => setNow(Date.now()), 1000);
    onCleanup(() => clearInterval(interval));
  });

  const elapsed = () => {
    const end = props.session.endedAt || now();
    return formatDuration(end - props.session.startedAt);
  };

  return <span class="text-text-dim">{elapsed()}</span>;
}

const EDITORS = [
  { label: "VS Code", app: "Visual Studio Code", svg: vscodeIcon },
  { label: "Cursor", app: "Cursor", svg: cursorIcon },
  { label: "Zed", app: "Zed", svg: zedIcon },
  { label: fileManagerName, app: fileManagerName, svg: finderIcon },
];

function OpenInButton(props: { path: string }) {
  const [open, setOpen] = createSignal(false);
  let containerRef: HTMLDivElement | undefined;

  const defaultEditor = () => EDITORS[0];

  const handleOpen = (app: string) => {
    if (app === fileManagerName) {
      ipc.openInFinder(props.path);
    } else {
      ipc.openInApp(props.path, app);
    }
    setOpen(false);
  };

  // Close dropdown on outside click
  const handleClickOutside = (e: MouseEvent) => {
    if (containerRef && !containerRef.contains(e.target as Node)) {
      setOpen(false);
    }
  };

  createEffect(() => {
    if (open()) {
      document.addEventListener("mousedown", handleClickOutside);
    } else {
      document.removeEventListener("mousedown", handleClickOutside);
    }
    onCleanup(() =>
      document.removeEventListener("mousedown", handleClickOutside),
    );
  });

  return (
    <div
      ref={containerRef}
      class="toolbar-chrome relative flex items-stretch text-text-muted hover:text-text-secondary transition-colors"
    >
      <button
        class="flex items-center px-1.5 hover:bg-surface-2 transition-colors rounded-l-md"
        onClick={() => handleOpen(defaultEditor().app)}
        title={`Open in ${defaultEditor().label}`}
      >
        <SvgIcon svg={defaultEditor().svg} size={14} />
      </button>
      <span class="w-px self-stretch bg-outline/8" />
      <button
        class="flex items-center px-1 hover:bg-surface-2 transition-colors rounded-r-md"
        onClick={() => setOpen(!open())}
        title="Choose editor"
      >
        <ChevronDown size={10} />
      </button>
      <Show when={open()}>
        <div class="absolute right-0 top-full mt-1 bg-surface-2 ring-1 ring-outline/8 rounded-lg shadow-xl py-1 z-50 min-w-[120px]">
          <For each={EDITORS}>
            {(editor) => (
              <button
                class="w-full flex items-center gap-2 px-3 py-1.5 text-[11px] text-text-muted hover:text-text-secondary hover:bg-surface-2 transition-colors"
                onClick={() => handleOpen(editor.app)}
              >
                <SvgIcon svg={editor.svg} size={12} />
                {editor.label}
              </button>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

export const TaskPanel: Component = () => {
  createEffect(
    on(selectedTaskId, async (taskId) => {
      if (taskId) {
        initTaskContext(taskId);
        restoreTabState(taskId);
        const pickSession = () => {
          // Scope writes to taskId: if the user switched tasks during the await,
          // plain setSelectedSessionId would read the current selectedTaskId and
          // clobber the wrong task's context — surfacing as messages from one task
          // appearing in another task's session view.
          const pending = consumePendingSessionNav(taskId);
          const taskSessions = sessionsForTask(taskId);
          if (pending && taskSessions.some((s) => s.id === pending)) {
            setSelectedSessionIdForTask(taskId, pending);
          } else {
            const last = getLastSessionForTask(taskId);
            if (last && taskSessions.some((s) => s.id === last)) {
              setSelectedSessionIdForTask(taskId, last);
            } else if (taskSessions.length > 0) {
              setSelectedSessionIdForTask(taskId, taskSessions[0].id);
            } else {
              setSelectedSessionIdForTask(taskId, null);
            }
          }
        };

        // Switch immediately when sessions for this task are already cached,
        // refreshing from SQLite in the background so task switches feel instant.
        if (sessionsForTask(taskId).length > 0) {
          pickSession();
          void loadSessions(taskId).then(() => {
            if (selectedTaskId() === taskId && !selectedSessionId()) {
              pickSession();
            }
          });
        } else {
          await loadSessions(taskId);
          pickSession();
        }
        // The LSP is not started here: the editor and the Problems panel
        // start it on demand (see ProblemsPanel), so merely viewing a task
        // doesn't leave a tsgo process running for it.
      }
    }),
  );

  createEffect(
    on(selectedSessionId, async (sessionId) => {
      if (sessionId) {
        clearSessionUnread(sessionId);
        // Fire these in parallel — the steps list renders reactively, it
        // doesn't need to block the chat view from painting.
        const outputs = loadOutputLines(sessionId);
        loadSteps(sessionId).catch(() => {});
        await outputs;
        // Best-effort pre-warm so the first message on a Claude session doesn't
        // pay the CLI boot cost. No-op for non-persistent agents (Codex, etc).
        // Skip if the session is already running — it has a live process.
        const s = sessionById(sessionId);
        if (s && s.status !== "running") {
          ipc.prewarmSession(sessionId).catch(() => {});
        }
      }
    }),
  );

  const task = () => {
    const id = selectedTaskId();
    return id ? taskById(id) : undefined;
  };

  const taskSessions = () => {
    const id = selectedTaskId();
    return id ? sessionsForTask(id) : [];
  };

  // Scroll active tab into view when it changes
  let tabBarRef: HTMLDivElement | undefined;
  createEffect(() => {
    const tid = selectedTaskId();
    if (!tid || !tabBarRef) return;
    const view = mainView(tid);
    if (!view) return;
    const selector =
      view === "session"
        ? (() => {
            const sid = selectedSessionId();
            return sid ? `[data-session-id="${CSS.escape(sid)}"]` : null;
          })()
        : `[data-tab-path="${CSS.escape(view)}"]`;
    if (!selector) return;
    const el = tabBarRef.querySelector(selector) as HTMLElement | null;
    el?.scrollIntoView({
      behavior: "smooth",
      block: "nearest",
      inline: "nearest",
    });
  });

  // File tab context menu
  const [tabMenu, setTabMenu] = createSignal<{
    x: number;
    y: number;
    path: string;
    taskId: string;
  } | null>(null);
  const closeTabMenu = () => setTabMenu(null);

  // Session tab context menu & inline rename.
  const [sessionMenu, setSessionMenu] = createSignal<{
    x: number;
    y: number;
    session: Session;
  } | null>(null);
  const [renamingSessionId, setRenamingSessionId] = createSignal<string | null>(null);
  const handoffTargets = (source: Session) =>
    agents.filter((a) => a.installed && a.id !== source.agentType);
  const handleForkInTask = async (session: Session) => {
    try {
      await forkInTask(session.id, null);
      setMainView(session.taskId, "session");
      addToast("Forked in this task", "success");
    } catch (e) {
      addToast(failureText(e), "error");
    }
  };
  const handleForkToNewTask = async (session: Session) => {
    try {
      const result = await forkToNewTask(session.id, null, "current");
      setMainView(result.task.id, "session");
      addToast("Forked to new task", "success");
    } catch (e) {
      addToast(failureText(e), "error");
    }
  };
  const handleMoveToNewTask = async (session: Session) => {
    try {
      const prevSessions = sessionsForTask(session.taskId);
      const result = await moveSessionToNewTask(session.id);
      if (selectedSessionId() === session.id) {
        const remaining = prevSessions.filter((s) => s.id !== session.id);
        setSelectedSessionIdForTask(session.taskId, remaining[0]?.id ?? null);
      }
      focusOrSelectTask(result.task);
      setSelectedSessionIdForTask(result.task.id, result.session.id);
      setMainView(result.task.id, "session");
    } catch (e) {
      addToast(`Move to new task failed: ${String(e)}`, "error");
    }
  };
  const handleHandoff = async (
    source: Session,
    target: AgentType,
    model?: string,
    account?: AccountSelection,
  ) => {
    try {
      const session = await handOffSession(source.id, target, model, account);
      setSelectedSessionIdForTask(source.taskId, session.id);
      setMainView(source.taskId, "session");
    } catch (e) {
      addToast(`Handoff failed: ${String(e)}`, "error");
    }
  };
  const openHandoffPicker = (source: Session) =>
    openModelPicker({
      title: `Hand off ${sessionLabel(source)} to…`,
      placeholder: "Search harnesses and models…",
      projectId: taskById(source.taskId)?.projectId,
      excludeAgents: [source.agentType],
      onPick: (agent, model, account) =>
        handleHandoff(source, agent, model, account),
    });
  const sessionLabel = (s: Session) =>
    s.name || AGENT_DISPLAY_NAMES[s.agentType];

  const handleNewSession = async (
    agentType: string,
    model?: string,
    account?: AccountSelection,
  ) => {
    const tid = selectedTaskId();
    if (!tid) return;
    await openNewSession(tid, agentType, model, account);
  };

  const handleAdoptSession = async (outside: OutsideSession) => {
    const tid = selectedTaskId();
    if (!tid) return;
    try {
      const session = await adoptOutsideSession(tid, outside);
      setSelectedSessionIdForTask(tid, session.id);
      setMainView(tid, "session");
    } catch (e) {
      addToast(`Couldn't continue that session: ${e}`, "error");
    }
  };

  const handleReopenSession = async (sessionId: string) => {
    const tid = selectedTaskId();
    if (!tid) return;
    await reopenSession(sessionId);
    setSelectedSessionIdForTask(tid, sessionId);
    setMainView(tid, "session");
  };

  const currentSession = () => {
    const sid = selectedSessionId();
    return sid ? sessionById(sid) : undefined;
  };

  const [showChanges, setShowChanges] = createSignal(
    localStorage.getItem("verun:showChanges") !== "false",
  );
  const [rightPanelDragging, setRightPanelDragging] = createSignal(false);

  // Tasks whose terminal panel has been opened in this window. The panel (and
  // its xterms + auto-spawned shell) only mounts once that happens; after that
  // it stays mounted while hidden so its xterm state is preserved.
  const [terminalOpenedTasks, setTerminalOpenedTasks] = createSignal<
    ReadonlySet<string>
  >(new Set());
  createEffect(() => {
    const tid = selectedTaskId();
    if (!tid || !showTerminal() || untrack(terminalOpenedTasks).has(tid)) return;
    setTerminalOpenedTasks((prev) => new Set(prev).add(tid));
  });
  const terminalMounted = (taskId: string) =>
    showTerminal() || terminalOpenedTasks().has(taskId);
  const toggleChanges = () => {
    const next = !showChanges();
    setShowChanges(next);
    localStorage.setItem("verun:showChanges", String(next));
  };

  return (
    <div class="flex-1 min-w-0 min-h-0 w-full h-full flex overflow-hidden bg-surface-0">
      <Show
        when={task()}
        fallback={
          <div
            class="flex-1 flex items-center justify-center drag-region"
            data-tauri-drag-region
          >
            <div class="text-center max-w-xs no-drag">
              <div class="flex items-center justify-center gap-3 mb-5 text-text-dim">
                <div class="flex flex-col items-center gap-1">
                  <div class="w-8 h-8 rounded-lg bg-surface-2 flex items-center justify-center text-xs font-medium text-text-muted">
                    1
                  </div>
                  <span class="text-[10px]">Project</span>
                </div>
                <span class="text-text-dim/40 mt-[-14px]">&rarr;</span>
                <div class="flex flex-col items-center gap-1">
                  <div class="w-8 h-8 rounded-lg bg-surface-2 flex items-center justify-center text-xs font-medium text-text-muted">
                    2
                  </div>
                  <span class="text-[10px]">Task</span>
                </div>
                <span class="text-text-dim/40 mt-[-14px]">&rarr;</span>
                <div class="flex flex-col items-center gap-1">
                  <div class="w-8 h-8 rounded-lg bg-surface-2 flex items-center justify-center text-xs font-medium text-text-muted">
                    3
                  </div>
                  <span class="text-[10px]">Session</span>
                </div>
              </div>
              <Show
                when={projects.length > 0}
                fallback={
                  <>
                    <p class="text-sm text-text-secondary mb-1">
                      Add a project to get started
                    </p>
                    <p class="text-xs text-text-dim leading-relaxed mb-4">
                      Point Verun at a git repo, clone one from GitHub, or
                      bootstrap a new one to spin up parallel worktrees.
                    </p>
                    <div class="flex items-stretch justify-center gap-2">
                      <button
                        class="flex flex-col items-start justify-center gap-1.5 w-32 h-14 px-3 rounded-md bg-surface-2 ring-1 ring-outline/8 text-text-secondary hover:bg-surface-3 hover:text-text-primary transition-colors whitespace-nowrap"
                        onClick={pickAndAddProject}
                        title="Add an existing project (\u2318O)"
                      >
                        <FolderOpen size={14} />
                        <span class="text-[11px]">Add project</span>
                      </button>
                      <button
                        class="flex flex-col items-start justify-center gap-1.5 w-32 h-14 px-3 rounded-md bg-surface-2 ring-1 ring-outline/8 text-text-secondary hover:bg-surface-3 hover:text-text-primary transition-colors whitespace-nowrap"
                        onClick={() => setShowCloneRepo(true)}
                        title="Clone a GitHub repository"
                      >
                        <GithubIcon size={14} />
                        <span class="text-[11px]">Clone repo</span>
                      </button>
                      <button
                        class="flex flex-col items-start justify-center gap-1.5 w-32 h-14 px-3 rounded-md bg-surface-2 ring-1 ring-outline/8 text-text-secondary hover:bg-surface-3 hover:text-text-primary transition-colors whitespace-nowrap"
                        onClick={() => setShowBtsBuilder(true)}
                        title="Bootstrap a new project"
                      >
                        <Plus size={14} />
                        <span class="text-[11px]">Bootstrap new</span>
                      </button>
                    </div>
                  </>
                }
              >
                <p class="text-sm text-text-secondary mb-1">
                  Pick a task to get started
                </p>
                <p class="text-xs text-text-dim leading-relaxed">
                  Select a task from the sidebar, or press{" "}
                  <kbd class="px-1 py-0.5 rounded bg-surface-3 text-text-muted text-[10px] font-mono">
                    {"\u2318"}N
                  </kbd>{" "}
                  to create one.
                </p>
              </Show>
            </div>
          </div>
        }
      >
        {(t) => {
          const creating = () => isTaskCreating(t().id);
          const error = () => getTaskError(t().id);

          return (
            <>
              {/* Chat column */}
              <div class="flex flex-col flex-1 min-w-0 overflow-hidden bg-surface-1">
                {/* Header — drag region for titlebar */}
                <div
                  class="shrink-0 px-4 pt-8 pb-2 flex items-center justify-between gap-2 bg-surface-1 drag-region"
                  data-tauri-drag-region
                >
                  <div class="flex items-center gap-2 min-w-0 no-drag">
                    <TaskHeading projectName={projectById(t().projectId)?.name} taskName={t().name} />
                    <button
                      class="text-[11px] text-text-dim hover:text-text-secondary truncate min-w-0 transition-colors"
                      title="Click to copy path"
                      onClick={() => {
                        navigator.clipboard.writeText(t().worktreePath);
                        addToast("Path copied to clipboard", "info");
                      }}
                    >
                      {t().worktreePath.split("/").slice(-2).join("/")}
                    </button>
                  </div>
                  <Show when={!creating() && !error()}>
                    <div class="flex items-center gap-2 no-drag shrink-0">
                      <OpenInButton path={t().worktreePath} />

                      {/* Start command button */}
                      {(() => {
                        const project = () => projectById(t().projectId);
                        const hasStartCommand = () => !!project()?.startCommand;
                        const isRunning = () => isStartCommandRunning(t().id);
                        const setupRunning = () => isSetupRunning(t().id);
                        const [showNoStartCmd, setShowNoStartCmd] =
                          createSignal(false);

                        const handleStart = async () => {
                          const cmd = project()?.startCommand;
                          if (!cmd) {
                            setShowNoStartCmd(true);
                            return;
                          }
                          setShowTerminal(true);
                          await spawnStartCommand(t().id, cmd);
                        };
                        const handleStop = async () => {
                          await stopStartCommand(t().id);
                        };
                        const focusLogs = () => {
                          const tid = startCommandTerminalId(t().id);
                          if (tid) {
                            setActiveTerminalForTask(t().id, tid);
                            setShowTerminal(true);
                            requestAnimationFrame(() =>
                              refitActiveTerminal(t().id),
                            );
                          }
                        };

                        return (
                          <>
                            <Show
                              when={isRunning()}
                              fallback={
                                <button
                                  class="toolbar-btn gap-1 px-2"
                                  onClick={handleStart}
                                  disabled={setupRunning()}
                                  title={
                                    setupRunning()
                                      ? "Waiting for setup hook…"
                                      : hasStartCommand()
                                        ? "Start project (F5)"
                                        : "Set up a start command"
                                  }
                                >
                                  <Play size={12} />
                                  <span>Start</span>
                                </button>
                              }
                            >
                              <div class="toolbar-chrome flex items-stretch ring-accent/30 overflow-hidden">
                                <button
                                  class="flex items-center gap-1 px-2 text-[11px] text-accent hover:bg-accent/10 transition-colors"
                                  onClick={handleStop}
                                  title="Stop (F5)"
                                >
                                  <Square size={10} class="fill-current" />
                                  <span>Stop</span>
                                </button>
                                <span class="w-px self-stretch bg-accent/20" />
                                <button
                                  class="flex items-center px-1.5 text-accent/60 hover:text-accent hover:bg-accent/10 transition-colors"
                                  onClick={focusLogs}
                                  title="View start command logs"
                                >
                                  <TerminalSquare size={12} />
                                </button>
                              </div>
                            </Show>

                            {/* No start command dialog */}
                            <ConfirmDialog
                              open={showNoStartCmd()}
                              title="No start command"
                              message="Set up a start command in project settings to auto-run a process (e.g. dev server) for each task."
                              confirmLabel="Go to Settings"
                              onConfirm={() => {
                                setShowNoStartCmd(false);
                                selectSettingsSection(t().projectId);
                                setShowSettings(true);
                              }}
                              onCancel={() => setShowNoStartCmd(false)}
                            />
                          </>
                        );
                      })()}

                      <button
                        class={clsx(
                          "toolbar-btn w-6 justify-center",
                          showTerminal() && "text-text-secondary bg-surface-2",
                        )}
                        onClick={toggleTerminal}
                        title={
                          showTerminal() ? "Hide terminal" : "Show terminal"
                        }
                      >
                        <Terminal size={13} />
                      </button>
                      <Show when={t().isGit !== false && hasGitActionsContent(t().id)}>
                        <span class="w-px h-4 bg-outline/8 mx-1" />
                        <GitActions
                          taskId={t().id}
                          sessionId={selectedSessionId()}
                          isRunning={currentSession()?.status === "running"}
                        />
                        <span class="w-px h-4 bg-outline/8 mx-1" />
                      </Show>
                      <button
                        class="toolbar-btn w-6 justify-center"
                        onClick={toggleChanges}
                        title={
                          showChanges()
                            ? "Hide changes panel"
                            : "Show changes panel"
                        }
                      >
                        {showChanges() ? (
                          <PanelRightClose size={14} />
                        ) : (
                          <PanelRightOpen size={14} />
                        )}
                      </button>
                    </div>
                  </Show>
                </div>

                {/* Creating state */}
                <Show when={creating()}>
                  <div class="flex-1 flex items-center justify-center">
                    <div class="text-center">
                      <Loader2
                        size={24}
                        class="animate-spin text-accent mx-auto mb-3"
                      />
                      <p class="text-sm text-text-secondary mb-1">
                        {getCloudTaskPhase(t().id) ?? "Setting up worktree…"}
                      </p>
                      <p class="text-xs text-text-dim">
                        {getCloudTaskPhase(t().id) ? "You can keep working in other tasks while this imports." : "Fetching latest and creating branch"}
                      </p>
                    </div>
                  </div>
                </Show>

                {/* Error state */}
                <Show when={error()}>
                  <div class="flex-1 flex items-center justify-center">
                    <div class="text-center max-w-sm">
                      <AlertCircle
                        size={24}
                        class="text-status-error mx-auto mb-3"
                      />
                      <p class="text-sm text-text-secondary mb-2">
                        {getCloudTaskPhase(t().id) ? "Cloud import failed" : "Task setup failed"}
                      </p>
                      <p class="text-xs text-status-error/80 bg-status-error/5 ring-1 ring-status-error/10 rounded-lg px-3 py-2 mb-4 text-left">
                        {error()}
                      </p>
                      <div class="flex items-center justify-center gap-2">
                        <button
                          class="btn-ghost text-xs flex items-center gap-1.5"
                          onClick={() => removePlaceholderTask(t().id)}
                        >
                          <Trash2 size={12} />
                          Delete
                        </button>
                        <button
                          class="btn-primary text-xs flex items-center gap-1.5"
                          onClick={() =>
                            retryTaskCreation(
                              t().id,
                              t().projectId,
                              projectById(t().projectId)?.baseBranch ?? "main",
                            )
                          }
                        >
                          <RotateCcw size={12} />
                          Retry
                        </button>
                      </div>
                    </div>
                  </div>
                </Show>

                {/* Normal task UI */}
                <Show when={!creating() && !error()}>
                  {/* Setup hook progress banner — thin status, controls are in header */}
                  <Show when={isSetupRunning(t().id)}>
                    <div class="flex items-center gap-2 px-4 py-1.5 bg-accent-muted/30 border-b-1 border-b-solid border-b-accent/15 text-xs text-text-secondary">
                      <Loader2
                        size={11}
                        class="animate-spin text-accent shrink-0"
                      />
                      <span>Running setup hook…</span>
                    </div>
                  </Show>
                  <Show when={setupFailed(t().id)}>
                    <div class="flex items-center gap-2 px-4 py-1.5 bg-status-error/10 border-b-1 border-b-solid border-b-status-error/15 text-xs text-status-error/80">
                      <AlertCircle size={11} class="shrink-0" />
                      <span>
                        Setup failed
                        {setupError(t().id) ? `: ${setupError(t().id)}` : ""}
                      </span>
                    </div>
                  </Show>

                  {/* Unified tab bar — sessions + open files */}
                  <div
                    ref={tabBarRef}
                    class="shrink-0 relative z-10 flex items-stretch overflow-x-auto scrollbar-hide tab-bar-bg"
                  >
                    {/* New session button */}
                    <NewSessionMenu
                      taskId={t().id}
                      taskName={t().name}
                      projectId={t().projectId}
                      defaultAgent={
                        projectById(t().projectId)?.defaultAgentType
                      }
                      onCreate={handleNewSession}
                      onReopen={handleReopenSession}
                      onAdopt={handleAdoptSession}
                    />
                    {/* Session tabs */}
                    <For each={taskSessions()}>
                      {(session) => {
                        const isActive = () =>
                          mainView(t().id) === "session" &&
                          selectedSessionId() === session.id;
                        const hasUnread = () =>
                          isSessionUnread(session.id) &&
                          session.status !== "running";
                        return (
                          <div
                            data-session-id={session.id}
                            class={clsx(
                              "group shrink-0 h-8 flex items-center gap-1.5 px-3 text-[11px] rounded-t-md whitespace-nowrap cursor-pointer",
                              isActive()
                                ? "relative z-10 bg-surface-0 text-text-primary tab-active-frame"
                                : hasUnread()
                                  ? "text-accent hover:text-accent-hover tab-unread-pulse"
                                  : "text-text-muted hover:text-text-secondary hover:bg-outline/3",
                            )}
                            onClick={() => {
                              setSelectedSessionIdForTask(t().id, session.id);
                              setMainView(t().id, "session");
                            }}
                            onContextMenu={(e) => {
                              e.preventDefault();
                              setSessionMenu({
                                x: e.clientX,
                                y: e.clientY,
                                session,
                              });
                            }}
                          >
                            <SvgIcon
                              svg={agentIcon(session.agentType)}
                              size={10}
                            />
                            <AccountDot
                              accountId={session.accountId}
                              size={6}
                            />
                            <Show when={isHandoffSession(session)}>
                              <span
                                class="text-text-dim flex"
                                title={`Handed off from ${(() => {
                                  const parent = sessionById(
                                    session.parentSessionId!,
                                  );
                                  return parent
                                    ? sessionLabel(parent)
                                    : "another session";
                                })()}`}
                              >
                                <ArrowRightLeft size={9} />
                              </span>
                            </Show>
                            <Show
                              when={renamingSessionId() === session.id}
                              fallback={
                                <span
                                  onDblClick={(e) => {
                                    e.stopPropagation();
                                    setRenamingSessionId(session.id);
                                  }}
                                >
                                  {session.name ||
                                    AGENT_DISPLAY_NAMES[session.agentType]}
                                </span>
                              }
                            >
                              {(() => {
                                let settled = false;
                                const initialName = session.name || AGENT_DISPLAY_NAMES[session.agentType];
                                const commit = (raw: string) => {
                                  if (settled) return;
                                  settled = true;
                                  const val = raw.trim();
                                  if (val && val !== initialName) renameSession(session.id, val);
                                  setRenamingSessionId(null);
                                };
                                return (
                                  <input
                                    aria-label="Rename session"
                                    class="text-[11px] bg-surface-1 text-text-primary ring-1 ring-accent/60 rounded px-1 py-0 w-28 outline-none"
                                    value={initialName}
                                    ref={(el) =>
                                      requestAnimationFrame(() => {
                                        el.focus();
                                        el.select();
                                      })
                                    }
                                    onKeyDown={(e) => {
                                      e.stopPropagation();
                                      if (e.isComposing || e.keyCode === 229) return;
                                      if (e.key === "Enter") {
                                        e.preventDefault();
                                        commit(e.currentTarget.value);
                                      } else if (e.key === "Escape") {
                                        settled = true;
                                        setRenamingSessionId(null);
                                      }
                                    }}
                                    onBlur={(e) => commit(e.currentTarget.value)}
                                    onClick={(e) => e.stopPropagation()}
                                    onDblClick={(e) => e.stopPropagation()}
                                  />
                                );
                              })()}
                            </Show>
                            <SessionTime session={session} />
                            <Show when={sessionCosts[session.id] > 0}>
                              <span class="text-text-dim">
                                $
                                {sessionCosts[session.id] < 1
                                  ? sessionCosts[session.id].toFixed(3)
                                  : sessionCosts[session.id].toFixed(2)}
                              </span>
                            </Show>
                            <ClaudeViewToggle
                              session={session}
                              sessionId={session.id}
                              active={isActive()}
                            />
                            <SessionForkButton
                              session={session}
                              active={isActive()}
                            />

                            <Show when={session.status === "running"}>
                              <button
                                class="ml-0.5 text-status-error hover:text-red-300 transition-colors"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  abortMessage(session.id);
                                }}
                                title="Stop"
                              >
                                <Square size={8} />
                              </button>
                            </Show>

                            <Show when={session.status !== "running"}>
                              <button
                                class="ml-0.5 opacity-0 group-hover:opacity-100 text-text-dim hover:text-text-muted transition-all"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  const sessions = taskSessions();
                                  const idx = sessions.findIndex(
                                    (s) => s.id === session.id,
                                  );
                                  if (selectedSessionId() === session.id) {
                                    const next =
                                      sessions[idx + 1] || sessions[idx - 1];
                                    setSelectedSessionIdForTask(
                                      session.taskId,
                                      next?.id ?? null,
                                    );
                                  }
                                  closeSession(session.id);
                                }}
                                title="Close session"
                              >
                                <X size={10} />
                              </button>
                            </Show>
                          </div>
                        );
                      }}
                    </For>

                    {/* File tabs */}
                    <For each={openTabs(t().id)}>
                      {(tab) => {
                        const isActive = () =>
                          mainView(t().id) === tab.relativePath;
                        const isDiff = () => tab.kind === "diff";
                        const diffSuffix = () => {
                          if (!isDiff() || !tab.diffSource) return "";
                          if (tab.diffSource.type === "commit")
                            return ` @ ${tab.diffSource.commitHash.slice(0, 7)}`;
                          return " (diff)";
                        };
                        return (
                          <div
                            data-tab-path={tab.relativePath}
                            class={clsx(
                              "group shrink-0 h-8 flex items-center gap-1.5 px-3 text-[11px] rounded-t-md whitespace-nowrap cursor-pointer",
                              isActive()
                                ? "relative z-10 bg-surface-0 text-text-primary tab-active-frame"
                                : "text-text-muted hover:text-text-secondary hover:bg-outline/3",
                            )}
                            onClick={() => {
                              if (mainView(t().id) === tab.relativePath) return;
                              setActiveTab(t().id, tab.relativePath);
                              if (!isDiff())
                                revealFileInTree(t().id, tab.relativePath);
                            }}
                            onDblClick={() => pinTab(t().id, tab.relativePath)}
                            onContextMenu={(e) => {
                              e.preventDefault();
                              setTabMenu({
                                x: e.clientX,
                                y: e.clientY,
                                path: tab.relativePath,
                                taskId: t().id,
                              });
                            }}
                          >
                            {(() => {
                              if (isDiff())
                                return (
                                  <GitCompare size={10} class="shrink-0" />
                                );
                              const I = getFileIcon(tab.name);
                              return <I size={10} class="shrink-0" />;
                            })()}
                            <span
                              class={clsx(
                                "truncate max-w-32",
                                tab.preview && "italic",
                                !isDiff() &&
                                  problemSeverityForPath(
                                    t().id,
                                    tab.relativePath,
                                    false,
                                  ) === "error" &&
                                  "text-status-error",
                                !isDiff() &&
                                  problemSeverityForPath(
                                    t().id,
                                    tab.relativePath,
                                    false,
                                  ) === "warning" &&
                                  "text-yellow-500",
                              )}
                            >
                              {tab.dirty ? "\u2022 " : ""}
                              {tab.name}
                              {diffSuffix()}
                            </span>
                            <button
                              class={clsx(
                                "ml-0.5 shrink-0 text-text-dim hover:text-text-muted transition-opacity",
                                tab.dirty
                                  ? "opacity-100"
                                  : "opacity-0 group-hover:opacity-100",
                              )}
                              onClick={(e) => {
                                e.stopPropagation();
                                requestCloseTab(t().id, tab.relativePath);
                              }}
                              title="Close"
                            >
                              <X size={10} />
                            </button>
                          </div>
                        );
                      }}
                    </For>
                  </div>

                  {/* Main content — chat or editor. Side borders extend the active tab's frame.
                      A file dropped anywhere on it goes to the chat composer. */}
                  <div
                    data-chat-drop-zone
                    class="relative -mt-px flex-1 flex flex-col min-h-0 min-w-0 overflow-hidden rounded-t-md bg-surface-0 border-t-1 border-t-solid border-t-outline/8 border-l-1 border-l-solid border-l-outline/8 border-r-1 border-r-solid border-r-outline/8"
                    style="isolation: isolate; clip-path: inset(0 round 6px 6px 0 0);"
                  >
                    <Show
                      when={mainView(t().id) !== "session"}
                      fallback={
                        <>
                          <Show
                            when={
                              canUseTerminalView(currentSession()) &&
                              sessionViewMode(selectedSessionId()) ===
                                "terminal" &&
                              selectedSessionId()
                            }
                            fallback={
                              <>
                                <div class="flex-1 min-h-0 min-w-0 overflow-hidden">
                                  <Show when={selectedSessionId()} keyed>
                                    {(sid) => {
                                      const session = () => sessionById(sid);
                                      return (
                                        <ChatView
                                          output={outputItems[sid] || []}
                                          sessionStatus={session()?.status}
                                          sessionId={sid}
                                          taskId={t().id}
                                          agentType={session()?.agentType}
                                          model={session()?.model}
                                        />
                                      );
                                    }}
                                  </Show>
                                </div>
                                <Show
                                  when={t().archived}
                                  fallback={
                                    <>
                                      <AgentStrip
                                        status={currentSession()?.status}
                                        items={outputItems[selectedSessionId() ?? ""] || []}
                                      />
                                      <StepList
                                        sessionId={selectedSessionId()}
                                        isRunning={
                                          currentSession()?.status === "running"
                                        }
                                      />
                                      <MessageInput
                                        sessionId={selectedSessionId()}
                                        isRunning={
                                          currentSession()?.status === "running"
                                        }
                                      />
                                    </>
                                  }
                                >
                                  <div class="px-4 py-3 border-t-1 border-t-solid border-t-outline/8 bg-surface-1 flex items-center gap-3">
                                    <Archive
                                      size={16}
                                      class="shrink-0 text-text-dim"
                                    />
                                    <span class="flex-1 text-sm text-text-muted">
                                      This task is archived
                                    </span>
                                    <button
                                      class="px-3 py-1.5 text-xs font-medium rounded-md bg-accent/10 text-accent hover:bg-accent/20 transition-colors flex items-center gap-1.5"
                                      onClick={() => restoreTask(t().id)}
                                    >
                                      <RotateCcw size={12} />
                                      Restore
                                    </button>
                                  </div>
                                </Show>
                              </>
                            }
                          >
                            <div class="flex-1 min-h-0 min-w-0 overflow-hidden">
                              {/* `keyed` so switching between two terminal-mode
                                  sessions in the same task remounts SessionTerminal
                                  - otherwise its onMount only fires once and the
                                  visible PTY stays bound to the first session. */}
                              <Show when={selectedSessionId()} keyed>
                                {(sid) => (
                                  <Suspense>
                                    <SessionTerminal sessionId={sid} />
                                  </Suspense>
                                )}
                              </Show>
                            </div>
                          </Show>
                        </>
                      }
                    >
                      <div class="flex-1 min-h-0 min-w-0 overflow-hidden">
                        <Suspense>
                          <FileViewer
                            taskId={t().id}
                            relativePath={mainView(t().id)}
                          />
                        </Suspense>
                      </div>
                    </Show>
                  </div>

                  {/* Unsaved changes confirm */}
                  <ConfirmDialog
                    open={!!pendingClose(t().id)}
                    title="Unsaved changes"
                    message={`"${pendingClose(t().id)?.split("/").pop()}" has unsaved changes. Close without saving?`}
                    confirmLabel="Close without saving"
                    danger
                    onConfirm={() => {
                      const path = pendingClose(t().id);
                      if (path) forceCloseTab(t().id, path);
                    }}
                    onCancel={() => cancelCloseTab(t().id)}
                  />

                  {/* Session tab context menu */}
                  <ContextMenu
                    open={!!sessionMenu()}
                    onClose={() => setSessionMenu(null)}
                    pos={
                      sessionMenu()
                        ? { x: sessionMenu()!.x, y: sessionMenu()!.y }
                        : undefined
                    }
                    minWidth="min-w-44"
                    items={(() => {
                      const menu = sessionMenu();
                      if (!menu) return [];
                      const canFork = !!menu.session.resumeSessionId;
                      const canForkWorktree =
                        t().isGit !== false && !t().existingDirectory;
                      return [
                        {
                          label: "Rename",
                          icon: Pencil,
                          action: () => setRenamingSessionId(menu.session.id),
                        },
                        {
                          label: "Fork in this task",
                          icon: GitBranch,
                          disabled: !canFork,
                          action: () => {
                            void handleForkInTask(menu.session);
                          },
                        },
                        ...(canForkWorktree
                          ? [
                              {
                                label: "Fork in new task",
                                icon: GitBranch,
                                disabled: !canFork,
                                action: () => {
                                  void handleForkToNewTask(menu.session);
                                },
                              },
                            ]
                          : []),
                        {
                          label: "Move to new task",
                          icon: CornerUpRight,
                          disabled: menu.session.status === "running",
                          action: () => {
                            void handleMoveToNewTask(menu.session);
                          },
                        },
                        { separator: true },
                        {
                          label: "Hand off\u2026",
                          icon: ArrowRightLeft,
                          disabled: handoffTargets(menu.session).length === 0,
                          action: () => openHandoffPicker(menu.session),
                        },
                      ];
                    })()}
                  />

                  {/* File tab context menu */}
                  <ContextMenu
                    open={!!tabMenu()}
                    onClose={closeTabMenu}
                    pos={
                      tabMenu()
                        ? { x: tabMenu()!.x, y: tabMenu()!.y }
                        : undefined
                    }
                    items={
                      tabMenu()
                        ? [
                            {
                              label: "Close",
                              shortcut: "\u2318W",
                              icon: X,
                              action: () =>
                                requestCloseTab(
                                  tabMenu()!.taskId,
                                  tabMenu()!.path,
                                ),
                            },
                            {
                              label: "Close Others",
                              icon: X,
                              action: () =>
                                closeOtherTabs(
                                  tabMenu()!.taskId,
                                  tabMenu()!.path,
                                ),
                            },
                            {
                              label: "Close All",
                              icon: X,
                              action: () => closeAllTabs(tabMenu()!.taskId),
                            },
                            { separator: true },
                            {
                              label: "Copy Relative Path",
                              icon: ClipboardCopy,
                              action: () =>
                                void copyToClipboard(tabMenu()!.path).catch(() => {}),
                            },
                          ]
                        : []
                    }
                  />

                  {/* Terminal panel — resizable bottom section, mounted on first open then kept in DOM to preserve xterm state */}
                  <div
                    class="h-1 cursor-row-resize bg-border-subtle hover:bg-accent/50 transition-colors shrink-0"
                    style={{ display: showTerminal() ? "block" : "none" }}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      const startY = e.clientY;
                      const startH = terminalHeight();
                      const onMove = (ev: MouseEvent) => {
                        const delta = startY - ev.clientY;
                        setTerminalHeight(
                          Math.max(100, Math.min(600, startH + delta)),
                        );
                      };
                      const onUp = () => {
                        document.removeEventListener("mousemove", onMove);
                        document.removeEventListener("mouseup", onUp);
                        setTerminalHeightAndPersist(terminalHeight());
                        // Refit after resize completes
                        const tid = selectedTaskId();
                        if (tid) refitActiveTerminal(tid);
                      };
                      document.addEventListener("mousemove", onMove);
                      document.addEventListener("mouseup", onUp);
                    }}
                  />
                  <div
                    style={{
                      height: `${terminalHeight()}px`,
                      display: showTerminal() ? "block" : "none",
                    }}
                    class="shrink-0 overflow-hidden"
                  >
                    <Show when={terminalMounted(t().id)}>
                      <Suspense>
                        <TerminalPanel
                          taskId={t().id}
                          startCommand={projectById(t().projectId)?.startCommand}
                          autoStart={projectById(t().projectId)?.autoStart}
                        />
                      </Suspense>
                    </Show>
                  </div>
                </Show>
              </div>

              {/* Right panel — collapsible, contains Changes + Files tabs */}
              <Show when={showChanges() && !creating() && !error()}>
                <div
                  class="w-px cursor-col-resize shrink-0 bg-border-subtle hover:bg-accent/20 transition-colors relative z-10"
                  classList={{ "!bg-accent/40": rightPanelDragging() }}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    setRightPanelDragging(true);
                    const startX = e.clientX;
                    const startW = rightPanelWidth();
                    const onMove = (ev: MouseEvent) => {
                      const maxRight = Math.max(220, Math.min(700, window.innerWidth - 360));
                      const next = Math.max(
                        220,
                        Math.min(maxRight, startW + (startX - ev.clientX)),
                      );
                      setRightPanelWidth(next);
                    };
                    const onUp = () => {
                      setRightPanelDragging(false);
                      localStorage.setItem(
                        "verun:rightPanelWidth",
                        String(rightPanelWidth()),
                      );
                      window.removeEventListener("mousemove", onMove);
                      window.removeEventListener("mouseup", onUp);
                    };
                    window.addEventListener("mousemove", onMove);
                    window.addEventListener("mouseup", onUp);
                  }}
                  style={{
                    "margin-left": "-3px",
                    "margin-right": "-3px",
                    padding: "0 3px",
                    "background-clip": "content-box",
                  }}
                />
                <div
                  style={{ width: `${rightPanelWidth()}px` }}
                  class="shrink-0 overflow-hidden"
                >
                  <RightPanel taskId={t().id} />
                </div>
              </Show>
            </>
          );
        }}
      </Show>
      <QuickOpen />
      <Show when={sideQuestionPanelData()} keyed>
        {(p) => (
          <SideQuestionPanel
            sessionId={p.sessionId}
            taskId={sessionById(p.sessionId)?.taskId}
            prefill={p.prefill}
            autoSubmit={p.autoSubmit}
            openId={p.openId}
          />
        )}
      </Show>
    </div>
  );
};
