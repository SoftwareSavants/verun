# Verun

The open-source workspace for parallel coding agents.

Spin up multiple AI coding agents - in isolated git worktrees or existing folders - and manage them from a single native app with a full editor, terminal, and git workflow built in. No account, no subscription, no data leaving your machine.

![Verun screenshot](screenshot.png)

## Run agents in parallel

Task headers identify the owning project, including in detached windows. Terminal-mode Claude tasks are automatically named from their conversation.

New tasks open as drafts from **New task** (`⌘N`) at the top of the sidebar, in either sidebar view; the draft's header switches its project without losing what you typed. Write a prompt, pick a harness and model from the combined selector, choose where to run it below the composer, and send to start. Use a new worktree for an isolated branch and ports, the project folder to work in place, or any existing folder, including non-Git directories. Tasks sharing a folder see the same files; archiving or removing a direct-folder task preserves those files. For isolated worktrees, lifecycle hooks copy `.env` files, install dependencies, and start dev servers automatically so each agent starts ready to work. Define your setup once in a `.verun.json` and the whole team gets the same config.

## Multi-agent support

Pluggable agent backend with first-class support for Claude Code, Codex, Antigravity, and Grok (structured approvals, streaming, resume; plan mode where the agent supports it). Cursor and OpenCode are also supported.

Hand a session off to another agent mid-task: Verun starts a linked session on the other harness in the same worktree and seeds it with the conversation so far and the branch's git state, so switching from Claude to Codex (or any other pair) needs no copy-paste.

Choose models per session, including Claude Opus 5.5, Claude Fable 5.2, GPT-6.1 Sol, GPT-6 Astra, and Gemini 4 Neon.

- **Multiple accounts per harness** - add several Claude, Codex, Antigravity, Grok, or OpenCode logins (Cursor via API key) in Settings and bind each project to the account it should use; Default keeps behaving as before.

## Stay in control without babysitting

- **Task board** - scan live Needs you, Running, Idle, In review and Done columns across projects and groups; search tasks, open a card, or reveal archived work. Columns follow agent activity automatically. Claude terminal sessions report activity through per-launch observer hooks; unavailable status is shown separately. Terminal detection is partial, and approvals stay in Claude.

- **Readable work logs** - a finished turn shows your prompt, one "Worked for 3m 12s · 14 steps" row and the final reply, so scrolling back reads as a conversation. When a background subagent sets off more work, that gets a row of its own below the reply, and real messages on the way never fold. Steps read as sentences ("Read src/lib/markdown.ts", "Run the markdown tests", "+3 −1" on edits), and older steps of a running turn group into one line while the latest three stay live. Failures nothing fixed, subagents and work still going on never fold away
- **Subagents in chat** - each Claude subagent is one quiet block with its task, type and status; while it runs it shows its last three steps, and opened, its whole log scrolls in a pane of its own that starts at the newest step. Background agents and shells still running after a turn are listed above the composer when their block isn't on screen
- **Steps** - queue follow-up prompts while an agent is working; arm them to auto-send on idle, or fire manually
- **Voice dictation** - hold a key (Fn by default, or Right Option / Right Command) or click the mic in the chat or new-task box, speak, and release: the words land in the composer for you to review before sending. Transcribed on-device with Whisper, in 12 languages; audio is never saved or sent anywhere. Off by default and Apple Silicon only; turning it on downloads a ~574 MB model once. Separate from Claude Code's own `/voice` in terminal sessions
- **Side question (`/btw`)** - type `/btw <question>` mid-stream (or click the "Ask sideways" button that appears in the corner of the chat while Claude is working) to ask an ephemeral question - the answer shows in a floating panel and never enters conversation history
- **Fork from any message** - hover any past reply to rewind the conversation in place, or branch into a new task with the worktree restored to the code as it was at that exact turn. Verun takes a git snapshot at every turn, so you can undo an entire direction - not just a line of code. With more than one Claude account, a fork can run on another account, and a session that hits its usage limit offers "Continue on <account>" in chat and in the terminal view
- **Tool approval** - a tool policy per task: Ask every time, Auto (Claude sessions run in Claude Code's own auto mode, with Verun's worktree guard), or Full auto
- **MCP servers** - answer MCP servers' questions in chat, and see servers that failed or need sign-in from a composer chip with one-click Sign in / Reconnect; hide the ones you never use
- **Catch up on long sessions** - a session opens at what finished since you last looked, and a turn outline on the chat's edge jumps between prompts
- **UI / Terminal toggle for Claude** - flip any Claude session into a real PTY running `claude --resume` to use the unmodified TUI, while history, fork, and search keep working because Verun tails the on-disk transcript. The mode is sticky per session with an app-wide default in Settings. On macOS, allow microphone access when prompted to use Claude Code's `/voice` dictation
- **Notifications** - desktop alerts when an agent finishes, fails, or needs approval so you can context-switch away

## Full workspace, not just a launcher

- **Attention ranking** - tasks waiting on input, failing CI, conflicting, or errored rank at the top of their project (and at the top of the Recent view) with distinct tinting and an inline reason badge instead of being moved to a separate section; every task shows a status icon matching the board.
- **Keep awake** - Verun keeps your Mac awake while agents are working and lets it sleep once they're idle or waiting on you. Click the cup in the sidebar to keep the screen on for a set time or until you turn it off, sessions or not.
- **Continue & import outside sessions** - Claude Code and Codex sessions you started in a terminal show under the `+` palette's **Recent** tab; searching or pasting any Verun task/session ID or external agent session ID there (or in New task's **Import ID** tab) opens an existing task/session directly or imports and resumes it.
- **Quick tasks** - run an agent in any folder, including your home folder or a non-git directory, without adding a project first: the sidebar + menu or `⌘⌥N`. Good for quick investigations and cross-project cleanups.
- **Recent tasks** - flip the sidebar from projects to one list by recent activity: attention-needed tasks ranked at the top, then the work you're in the middle of first with each task's project and age, and anything untouched for days folded away. The board orders cards by recent activity too.
- **Project groups** - organize repositories into collapsible sidebar sections, focus on one group, and search across every group without missing tasks that need attention.

- **Continue from Claude cloud** - search cloud sessions directly in New Task and click one to import its conversation and code onto an independent local branch, without terminal steps. Imports run in the background with sidebar progress and retry. Requires Claude Code signed in with a Claude subscription.

- **Code editor** - CodeMirror 6 with syntax highlighting, code folding, and 15+ languages
- **TypeScript intellisense** - bundled tsgo with autocomplete, diagnostics, hover, go-to-definition, find references, and rename
- **Problems panel** - project-wide type checking with click-to-navigate, one-click "ask agent to fix", and at most four background checker processes across all tasks
- **Side-by-side diffs** - syntax-highlighted diffs for working-tree changes and individual commits
- **Git workflow** - commit, push, create PR, merge, and inspect branch-scoped GitHub Actions/PR state without leaving the app; remote refresh is cached and only invalidated when relevant GitHub state changes
- **Integrated terminal** - drop into any task's worktree with a built-in shell; Cmd-click (Ctrl-click) file paths, including wrapped ones, to open persistent editor tabs at their line and column, including read-only files outside the workspace; Cmd+V pastes images and Finder files as paths; bounded output buffers and parser backpressure keep noisy commands responsive while preserving recent scrollback across windows
- **File tree & Quick Open** - browse files (gitignored entries shown dimmed like VS Code), fuzzy-find with CMD+P, preview media and markdown inline
- **Markdown editor & plan review** - edit markdown files and agent plans as they look, comment on any part and send the comments to the agent, and compare a revised plan with the one you sent back
- **Workspace search** - Cmd+Shift+F content search across the task's worktree with case/whole-word/regex toggles and include/exclude globs, powered by embedded ripgrep
- **Multi-window** - pop any task into its own window for side-by-side work across monitors; open windows come back where you left them on relaunch
- **Bootstrap from Better-T-Stack** - create a new project inside Verun via an in-app [Better-T-Stack](https://better-t-stack.dev) builder: big icon-and-description cards per option, a left category rail, a `~`-anchored folder picker with keyboard completion, live command preview, and `⌘↵` to scaffold. Verun runs the CLI (no install required), writes a sensible `.verun.json`, and hands off to the Add Project dialog
- **Clone from GitHub** - from the first-screen empty state ("Clone from GitHub") or the sidebar `+` menu ("Clone GitHub repo..."); same dialog with a typeahead over your repos (via your existing `gh` CLI auth), a destination folder prompt, `git clone`, and project registration — no terminal hop. Falls back to a paste-a-Git-URL input when `gh` is missing or unauthenticated

## Open source & local

Verun runs entirely on your machine. Sessions talk directly to the CLI - nothing is proxied, nothing phones home, nothing requires an account. Your code stays in your git worktrees, your history stays in a local SQLite database, and the source code is yours to audit, modify, and share under the AGPL-3.0.

## Download

| Platform | Link |
|----------|------|
| macOS (Apple Silicon) | [Download .dmg](https://github.com/SoftwareSavants/verun/releases/latest/download/Verun_aarch64.dmg) |
| macOS (Intel) | [Download .dmg](https://github.com/SoftwareSavants/verun/releases/latest/download/Verun_x64.dmg) |
| Windows | [Download .exe](https://github.com/SoftwareSavants/verun/releases/latest/download/Verun_x64-setup.exe) |
| Linux | [Download .AppImage](https://github.com/SoftwareSavants/verun/releases/latest/download/Verun_amd64.AppImage) |

The app auto-updates after the first install. Or browse all versions on the [Releases](https://github.com/SoftwareSavants/verun/releases) page.

### Build from source

```bash
git clone https://github.com/SoftwareSavants/verun.git
cd verun
bash scripts/setup.sh
pnpm tauri build
```

Requires [Rust](https://rustup.rs), Node.js 18+, pnpm, and Xcode Command Line Tools (macOS). Apple Silicon builds also need [CMake](https://cmake.org) (`brew install cmake`) for the dictation engine.

## How it works

```
Project (repo) → Tasks (worktrees) → Sessions (agent conversations)
```

Add a repo, create tasks - each gets an isolated worktree with an auto-generated branch name like `sleepy-capybara-472`. Run multiple agent sessions per task and switch between them freely.

## Stack

Tauri v2 (Rust + tokio) / Solid.js + TypeScript / UnoCSS / xterm.js / SQLite

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[AGPL-3.0](LICENSE)
