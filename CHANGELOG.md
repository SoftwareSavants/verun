# Changelog

## 0.25.4 - 2027-01-01

- Sessions no longer go silent and then run two agents at once ([#336](https://github.com/SoftwareSavants/verun/issues/336)): a message that reached a session's helper process in parts while the agent was printing ended the connection, the chat froze, and the next message started a second agent on the same transcript. Verun now reconnects to the running agent without losing output or input, including helpers started by older versions; starting a session first ends any helper it still has; strays from earlier versions are ended at startup; and a prewarm, a send and a terminal can no longer each start an agent for the same session
- Agent output and MCP answers that arrive in parts are no longer cut or dropped mid-line
- A helper that ends late no longer removes the socket or saved state of the session's newer one, which made that session impossible to reattach after an update
- Escape typed into a running account login or logout command reaches the command again instead of closing the dialog and killing it
- Mobile companion connects straight to the Mac over the local network or Tailscale when it can, and through the relay when it can't: the same pinned-key Noise encryption either way, one phone per connection, and nothing answered before a phone proves its pairing key (listens on TCP 47821 while the companion is enabled)
- Mobile companion dashboard opens in one `bootstrap` round trip (projects, tasks, recent sessions, approvals) instead of one request per project, and the encrypted handshake now tells the phone what this desktop supports and where to reach it
- Mobile companion signs in to the relay with a nonce of its own, saving a round trip on every reconnect, and asks for a challenge only when the relay is older or the clocks disagree
- Mobile companion streams output in batches every 60 ms, and no longer drops bursts of output, large approvals, pages heavy with escaped characters, or output that arrives while a session is opening: everything is now sized to fit an encrypted frame
- Revoking a phone refuses it before cutting it off, so it can't reconnect in between
- Approval notifications for the mobile companion no longer fail when the request contains non-English text
- Markdown files open in a rich text editor, next to Preview and Source; saving changes only the blocks you edited and keeps front matter, HTML and images as they are
- Comment on any selection or section of a markdown file and send the comments to the agent
- Plan review lets you edit the plan and comment on its sections, and shows side by side what changed since the version you sent back
- A slow-loading preview no longer shows the previous file's content, and switching sessions no longer shows another session's plan
- Agent replies no longer fold into the work log when a background subagent finishes and sets off more work: that work gets its own row below the reply, saying what it followed, and longer messages written mid-turn always stay in view

## 0.25.3 - 2026-12-29

- Agent MCP audio transcription & cross-project task spawning: added `verun_transcribe_audio` (transcribes local audio/video files on-device via Verun's built-in Whisper engine, decoding WAV directly and M4A/MP3/AAC/FLAC/MP4/MOV via macOS `afconvert` with `ffmpeg` fallback for OGG/OPUS/WebM), added `verun_list_projects` to discover configured projects, and updated `verun_spawn_task` and `verun_list_tasks` to target any project by `project_id`, name (case-insensitive), or `repo_path` plus optional `workspace` (`worktree` / `project`) and `model` on `verun_spawn_task`
- Native clipboard copy from context menus: added in-process Rust `write_clipboard` (`NSPasteboard` on macOS) and routed all context-menu copy actions (Copy Link, Copy, Copy Path, Copy Code, Copy Message, Cut, etc.) through `copyToClipboard` so WKWebView's DOM user-gesture restriction no longer rejects copies triggered from native `NSMenu` callbacks; restored `action()`-before-`onClose()` ordering in `ContextMenu` so file-tree and tab menu actions read live menu state before clearing it
- Quote AI responses to reply: right-clicking selected text, code blocks, links, or messages inside chat now offers **Quote** / **Quote Message** alongside Copy (plus a **Quote in reply** button next to Copy on assistant replies), inserting a markdown blockquote (`> ...`) into the composer and focusing it ready to reply

## 0.25.2 - 2026-12-29

- Mobile companion background responsiveness on macOS: disabled macOS App Nap (`NSAppSleepDisabled` in `Info.plist` plus an `NSProcessInfo` `UserInitiatedAllowingIdleSystemSleep` activity guard while the companion runtime is active) so WebSocket RPCs, transcript loads, and Whisper voice transcription stay instant even when Verun Desktop is unfocused, hidden, or minimized
- Mobile companion instant newest-first loading & scroll-up pagination: `backfill_chunks_for_session` now sends only the latest 45 rows / 80 KB (newest-first) with `{ oldestLineId, hasMore }` cursors instead of blasting 500 lines oldest-to-newest, `get_output_lines({ parsed: true, beforeId })` serves bounded 48 KB history pages, and `normalize_output_item` caps oversized tool inputs/outputs so no item ever exceeds Noise_IK's 65 KB ceiling
- Mobile companion router concurrency & self-healing: decoupled `Frame::Call`, `Frame::Subscribe` backfill, and offline push HTTP dispatch from the main WebSocket loop (preserving strict sequential Noise encryption/decryption order), auto-recovered from Noise decrypt desync via `WireTag::SessionReset`, returned explicit `response_too_large` errors instead of silently dropping oversized results, and fanned out `session-status` and `tool-approval-request` to Dashboard subscribers
- Mobile companion push notifications: stop sending false "Rate limit" pushes on routine Claude `rate_limit_event` (`status: "allowed"`) quota telemetry — carry `status` in `RateLimitInfoEvent` and only dispatch a `rate_limit` push when `status == "rejected"` (deduplicated per account + reset window)
- Dev builds keep line tables only for the app crate and no debug info for dependencies, roughly halving each worktree's `src-tauri/target` (set `CARGO_PROFILE_DEV_DEBUG=2` for full debugger info)
- End-of-turn snapshot lookup skips JSON-parsing transcript lines that cannot be assistant messages, so finding the last assistant reply no longer parses every tool result in the session on every turn
- Streaming chat replies longer than 8,000 characters re-render their markdown every 100 ms (250 ms past 32,000) instead of every frame, bounding the cost of re-parsing the whole reply on each delta; shorter replies and finished messages are unchanged
- Claude terminal transcript tails back off from 100 ms to 250 ms after 2 s and 500 ms after 10 s without new output, so idle terminals stop issuing ten `stat` calls a second each (a growing transcript keeps the 100 ms cadence)
- Release builds no longer write every raw agent stream-json line to `verun.log` (one locked stderr write per token delta per running session); set `VERUN_LOG_STREAM=1` to turn it back on for debugging, dev builds are unchanged
- Pre-commit hook only runs the half of the suite the staged files can affect: docs-only commits skip checks, frontend-only commits skip the Rust build/tests/clippy, Rust-only commits skip `tsc` and vitest (`make check` still runs everything)
- `make check` no longer runs `cargo check` before `cargo clippy` (clippy already type-checks the crate), and `make setup` no longer compiles the unused `cargo-watch` and duplicate `tauri-cli` from source
- Release workflow caches Rust dependency builds (`Swatinem/rust-cache`) on all four platform jobs so releases stop recompiling every crate from scratch

## 0.25.1 - 2026-12-24

- Mobile companion voice transcription fix: added `WAVE_FORMAT_EXTENSIBLE` (`0xFFFE` / `65534`) PCM `SubFormat` decoding in `decode_wav_to_16k_f32` so macOS `afconvert`-converted audio transcribes cleanly without `unsupported_wav_format` errors
- Mobile companion Recent ordering & Terminal-task UI support: sorted `list_tasks` by latest session `lastActiveAt DESC` with `isRunning` and `isTerminal` metadata, bridged live Claude Terminal `session-activity` phases to mobile, routed mobile prompts (with attachments) and interrupt/abort commands directly into active Claude Terminal PTYs via bracketed paste so desktop terminals stay open while UI-mode output streams live, and normalized `agentProgress` / desktop-only items instead of leaking raw JSON

## 0.25.0 - 2026-12-24

- Latest model catalog across providers: added Claude Opus 5.6 (new default), Claude Sonnet 5.6, Claude Sonnet 5.5, and Claude Haiku 5.5 for Claude Code; GPT-6.3 Astra (new default), GPT-6.2 Sol, GPT-6.2 Astra, GPT-6.1 Terra, and GPT-6 Luna for Codex (plus `codex update` hint); Grok 4.7 (new default) and Grok 4.3 for Grok; Gemini Helium for Antigravity; and updated Cursor fallback models
- Native macOS context menus: replaced custom HTML context menus across the app (sidebar, file tree, terminals, chat, code editor, composer, tabs, changes, and keep-awake) with genuine AppKit `NSMenu` via Rust `show_context_menu` — instant open, native vibrancy, keyboard navigation/type-ahead, native right-aligned shortcuts, checkmarks, section headers, and red destructive styling (plus an instant, keyboard-accessible HTML fallback for non-macOS/tests)
- Terminal link interactions: plain left-click no longer opens the link popover (keeping click-and-drag text selection uninterrupted); `⌘`/Ctrl-click now opens the link popover (ignoring middle/right-click and active selections) and right-click on any hovered URL or file path includes link/file actions directly in the terminal context menu
- Proactive UX polish across terminals, popovers, composers, dialogs, and editor: fixed `<input>` focus and nested right-click stacking inside `Popover`; made terminal shortcuts CapsLock-safe and kept `⌘F` focused on the existing find query; fixed CodeMirror `SearchPanel` live match counts and invalid-regex crashes; preserved code indentation when removing `[Image #N]` refs; allowed sending `@unknown` when `FileMention` has 0 matches; guarded composer auto-focus, approval shortcuts, dictation targets, drops, and task shortcuts when Settings/Archived/TaskBoard/modals or Tab-focused buttons are active; fixed streaming chat auto-scroll fighting user scroll-up; stacked `Dialog` and `ImageViewer` Escape handling via `registerDismissable` with IME guards; fixed stale async target races in `CommitComposer` and `CodeEditor` plus clipboard fallback on editor paste; preserved `updateHint` in `NewSessionMenu`; fixed double-click detach and Enter+blur double-commit on task/session renames; prevented `#fragment` markdown clicks from opening `tauri://localhost`
- Composer text drag-and-drop: dragging plain text, links (`text/uri-list`), or plain-text files into the chat composer (`MessageInput` / `ComposerEditor`) or New Task prompt (`NewTaskView`) now inserts the text at the drop/caret position with a live CodeMirror `dropCursor()` instead of being swallowed by the file-only drop handler
- Merge conflicts status moved from `Needs you` (attention/error styling) into `In review` (`review` column, amber icon) so conflicting PRs no longer pin tasks to the top of the sidebar or override running/background status
- Live-update session status preservation: persisted and restored Claude terminal `ActivitySnapshot` (phase, pending waits, native session ID, background counts) across `restart_for_update` so surviving terminals no longer reset to "unknown status" (with hook relay retry on `ConnectionRefused` during the restart window); replaced the background-only guard on between-turn main-agent output with per-turn `aborted_turn` tracking so reattached chat sessions streaming live logs immediately flip to `running` while post-abort trailing chunks stay `idle`; promoted `busy` sessions to `running` on reattach and bidirectionally in `list_sessions`

## 0.24.3 - 2026-12-23

- Mobile companion connection reliability: added 25 s WebSocket keepalive pings with 10 s pong timeout and 10 s connect timeout so post-sleep / idle NAT drops self-heal immediately instead of wedging in a false "Connected" state, and changed close code `4007` (`replaced_by_new_session`) from fatal stop to automatic backoff reconnect

## 0.24.2 - 2026-12-22

- Security hardening for mobile companion media & voice RPCs: enforced strict hex validation on blob hashes (`blob::validate_blob_hash` + 64-char SHA-256 checks) to prevent path traversal on reads/materialized video writes, bounded `PendingUploads` chunk counts/sizes/duplicates/global RAM, removed `/tmp` and unscoped repo roots from `read_blob_chunk` (requiring `taskId` and using range seeks instead of full-file reads), bounded WAV sample rates/duration and added a 15 s `afconvert` timeout with explicit media/audio MIME allowlists, and sanitized attachment filenames
- Sidebar task status accuracy across Claude terminals, chat sessions, detached windows, and Mobile Companion: resolved anonymous Claude `PermissionRequest` / `AskUserQuestion` waits on `PostToolUse` / `PostToolUseFailure` / `PermissionDenied` (without waiting on nonexistent `PostToolBatch`), prevented late post-`Stop` tool completions from re-entering `Working`, allowed `SessionStart` to rebind changed native session IDs, made the activity hook relay synchronous with wider timeouts, broadcast `tool-approval-resolved` across windows and Mobile Companion with frontend deduplication and focus-refresh reconciliation, guarded between-turn `resumed_on_own` transitions to active background work, cleared stale `running` DB rows on terminal open/reattach and `list_sessions`, and stopped non-busy shims with un-acked metadata bytes from preserving stale `running` status across live updates
- Composer inline image sync, dictation clipboard fix, and dictate-and-send: deleting an `[Image #N]` badge from composer text now removes its image attachment and renumbers surviving badges instead of leaving it in the attachment strip above; external macOS dictation serializes pasteboard writes, avoids snapshotting/restoring leftover previous dictated text, uses a `Private` `CGEventSource`, and widens commit/restore delays (plus explicit `no_context: true` in Whisper); moved the dictation control directly next to Send and enabled Send while dictating to finish and auto-send non-empty transcripts; added `<HoldKey> + Shift` (`Fn + Shift`, `Right ⌥ + Shift`, `Right ⌘ + Shift`) to dictate and automatically send in Verun composers, terminals, and external apps

## 0.24.1 - 2026-12-22

- Mobile companion media & voice mode: added chunked E2EE `upload_blob_chunk`, `read_blob_chunk` (path-jailed to task/project/app media files), attachment support on `send_message` (including videos materialized to disk), preserved user message `attachments` in mobile transcripts, and added `transcribe_audio` reusing Verun Desktop's local Whisper engine
- Mobile companion `list_tasks` now excludes archived tasks and bounds each response under Noise_IK's 65 KB single-message ceiling so projects with many archived tasks load reliably on mobile

## 0.24.0 - 2026-12-19

- Mobile companion backend and Settings UI: QR pairing over `Noise_IK_25519_ChaChaPoly_SHA256`, per-connection binary relay WebSocket sessions (`https://relay.verun.dev` default) with automatic `SessionReset` re-handshake, offline encrypted push dispatch with dead-token eviction, relay-side `/pair/revoke`, chunked session output backfill, live mobile prompt echo, and Settings > Mobile Companion controls
- Claude Effort control: unified **Think** and **Fast** into a single cycling **Effort** (`Max` / `Med` / `Low`) button in the chat composer
- Composer ghost caret fix: enabled CodeMirror `drawSelection()` in `ComposerEditor` (removing WebKit's native `contenteditable` caret) and explicitly reset selection and scroll to `0` on clear, eliminating the stale second cursor left behind after sending a message
- Terminal link click popover: plain-clicking any URL (plain text or OSC 8 hyperlink) or file path in a terminal now opens a cursor-anchored popover with **Open** / **Copy link** (or **Open file** / **Reveal in Finder** / **Copy path**), while `⌘`-click / `Ctrl`-click continues to open immediately and drag-selecting stays uninterrupted
- New task defaults to **Project folder** with a segmented **Folder / Worktree / Custom folder** switch matching the Chat/Terminal toggle (and a compact folder button for Quick tasks)
- System-wide dictation HUD pill (`voice-hud`) now renders reliably above external apps: fixed `#root` staying at `opacity: 0` / opaque background, loaded theme CSS variables into the standalone HUD window (with light/dark sync), prewarmed the hidden HUD window when global dictation is enabled for instant display, and positioned it on the active cursor monitor
- Uninstalled agent discovery & install instructions: **New session** (`NewSessionMenu`), **New task** (`HarnessModelPicker`), and **Settings → Accounts** (`AccountsSettings`) now surface uninstalled supported CLIs (such as Antigravity) with copyable install commands, docs links, and a **Re-check** button (and opening Settings refreshes CLI detection automatically)
- Fork terminal sessions: added a **Fork session** button (with account picker, **Fork in this task**, and **Fork in new task**) on active Claude terminal session tabs, added **Fork in this task** / **Fork in new task** to the session tab right-click menu, and preserved the source session's view mode (`terminal` / `ui`) on both in-task and new-task forks
- Continue after usage-limit reset: usage-limit error banners (in both chat and terminal modes) now offer a **Continue after reset** button that parses the reset timestamp (with timezone + 1-minute safety buffer, falling back to account `rate_limit_event`), persists a scheduled wakeup in SQLite that survives app restarts/updates, shows a live countdown + cancel button, and auto-cancels if you send a message manually first
- Project favicons in sidebar headers: automatically discovers each project's local favicon/app icon in Rust (`get_project_favicons`, supporting Next.js, Vite/HTML `<link rel="icon">`, `public/`, `static/`, `assets/`, Tauri/Flutter/Electron icons, and monorepo `apps/*`) with a clean folder fallback and hover collapse chevron
- Sidebar `+` dropdown menu now consolidates project actions and **New group…** at the top of the sidebar, removing the standalone folder-plus icon between the project-group dropdown and the Projects/Recent view toggle
- Long-lived session history persistence, `verun-shim` macOS socket paths, and idle session status sync: removed the 10k-item per-process persistence cutoff in `stream.rs` that silently dropped assistant replies from SQLite while keeping user messages, coalesced DB writes on a 1 s cadence (and turn end / approval / exit) to cut row bloat and keep initial loads rich, moved `verun-shim` sockets to `/tmp/verun-s-<uid>-<hash8>/` so paths stay under macOS's 104-byte `sun_path` limit (fixing early exit code 1 fallback and capturing startup stderr), and filtered `get_active_session_ids` by `busy` so idle prewarmed/reattached sessions no longer show as running spinners
- Pasting, dropping, and attaching files in the **New task** dialog: images attach with preview thumbnails (and persist in drafts / forward to `sendMessage` and `queueMessage`), non-image files from Finder or the file tree insert `@path` mentions, and background chat/terminal panes ignore native drops while the New Task palette is open

## 0.23.0 - 2026-12-15

- Context-aware right-click menus across the app: web links now offer **Open Link**, **Copy Link**, and **Copy Text**; markdown file links offer **Open File**, **Reveal in Finder**, and **Copy Path**; code blocks offer **Copy Code**; messages offer **Copy Message**; inputs, chat composers, and terminals offer **Cut / Copy / Paste / Select All** (plus **Find…** and **Clear** in terminals); fixed double context menus when a component already handles right-click
- Sidebar Recent view now updates task names reactively when renamed after task list refreshes or creations (`renderTaskRow` tracks `ForById`'s live task accessor instead of a stale mount-time snapshot)
- UI-mode slash commands: added `/compact` (with live compacting status and compacted boundary divider), `/context`, `/cost`, `/fork` (using Verun's in-task fork), `/model`, `/think`, `/fast`, `/rename`, `/mcp`, and `/copy`, plus dynamic Claude CLI slash commands from `system:init` with TUI-only filtering
- Claude session cost calculation now computes per-turn deltas from Claude Code's cumulative `total_cost_usd` (across turns, `--resume`, and live-update reattaches) with a one-time SQLite repair pass for previously inflated Claude sessions
- Terminal mode on added Claude accounts now strips stale `session-owner` transcript markers during cross-account forks/continues and repairs existing mismatched markers before `claude --resume`, preventing Claude's "This session belongs to another account" dialog
- Reveal in Finder now reveals and highlights files and folders in Finder (`open -R` on macOS, `explorer /select,` on Windows, parent dir on Linux) instead of opening files in their default application

## 0.22.0 - 2026-12-14

- Zero-interruption updates via detached `verun-shim` sidecar: chat agent CLI sessions (Claude, Codex, Antigravity), Claude terminal TUIs, shells, and dev servers now run under detached per-process shims with monotonic-offset output ring buffers, exact-once `ack_offset` replay (preserving pending tool approvals), `ActivityBridge` port rebinding, and auto-reconnecting `verun-mcp-relay` so updating Verun leaves ongoing sessions running uninterrupted

## 0.21.0 - 2026-12-13

- Composer placeholder, inline `@file` badges, and positional `[Image #N]` badges: fixed composer placeholder overlapping typed text after view/session switches (serialized CodeMirror history instead of caching stale `EditorState` listeners), redesigned inline `@file` chips with file icon, muted directory hint, and hover remove button, added inline `[Image #N]` badges with live thumbnails, hover preview popover, and click-to-inspect in both composer and sent chat bubbles, and interleaved Claude user content blocks so Claude receives each image at the exact position referenced in the message
- Idle LSP eviction: automatically stops `tsgo` servers for inactive tasks after 5 minutes (skipping the focused task and detached task windows), restarts them transparently on focus, rebinds mounted `CodeEditor` views via a CodeMirror `Compartment`, and cleans up crashed clients on `lsp-exit`
- Inline code review on diffs: click the review gutter `+` or **Comment** in `DiffEditor` (side-by-side or inline) to add, edit, or delete line/range review comments and batch-send them to the active chat composer with `@file` mentions
- Start-command terminal + MCP integration: implemented `verun_app_restart` and `verun_app_send_input`, fixed exited Dev Server detection in `verun_app_start`/`verun_app_logs` with ANSI stripping + `exit_code`/`has_errors`/`error_lines`, synced MCP-managed Dev Servers live into `TerminalPanel`, and added a one-click **Fix** action on errored start-command tabs
- Voice mode anywhere inside or outside Verun: hold-to-talk now works in any focused input, textarea, CodeMirror editor, or terminal across Verun (with an inline listening pill when outside a composer), plus system-wide macOS dictation into external apps via clipboard-preserving `Cmd+V` and a non-activating floating HUD (configurable in **Settings → Dictation → Dictate outside Verun**)
- Startup bundle splitting: lazy-loaded `SettingsPage`, `AddProjectDialog`, `TerminalPanel`, `SessionTerminal`, `CodeEditor`, `DiffEditor`, `highlighter`, and `lsp` with vendor chunking (`xterm`, `cm-core`, `cm-lsp`, `cm-merge`, `solid`), cutting eager startup JS by ~38% (`index` chunk 1.95 MB → 693 KB)

## 0.20.0 - 2026-12-12

- Terminal paste speed fixed: short-circuited macOS pasteboard image materialization/TIFF→PNG conversion when files or text win, cached repeated screenshot conversions by pasteboard change count, fast-pathed plain-text DOM pastes with zero IPC, decoupled PTY writes onto a dedicated FIFO writer thread (no DashMap lock hold or large-paste stall), and eliminated the 30 ms pre-emit sleep on idle PTY echoes (4 ms trailing coalesce)
- UI chat composer upgraded from `contenteditable` to CodeMirror 6 (`ComposerEditor`): preserves scroll and caret position on paste (no jump-to-bottom or `&nbsp;` corruption), restores full native macOS editing/undo/redo (`Cmd+Z`/`Cmd+Shift+Z`, `Opt/Cmd+Arrow`, `Opt/Cmd+Backspace`, `Ctrl+A/E/K`, IME composition, right-click menu), preserves per-session undo history across tab switches, and renders `@file` mentions as atomic chips that copy cleanly as `@path` without zero-width spaces
- Chat pane horizontal overflow fixed across `Layout`, `TaskPanel`, `ChatView`, `StepList`, `TurnFoldRow`, and `MessageInput`, with scrollable markdown tables, portaled composer popovers (usage, tool policy, MCP), and explicit UnoCSS borders
- One-step **Add Project** dialog replaces the slow native Finder modal with the keyboard-driven `PathAutocomplete` folder picker (with inline Finder fallback, tilde expansion in Rust, `.verun.json` auto-loading, optional group picker, and compact scripts/auto-detect controls), skipping redundant setup popups after GitHub clones that already include `.verun.json`
- Startup, switching, and streaming performance optimizations: kept Sidebar/TaskPanel mounted across Settings/Archived toggles, lazy-loaded `FileViewer`/secondary dialogs (~1 MB smaller startup chunk), skipped archived tasks and redundant `checkGithub` calls during git/session refresh, indexed `projectById`/`sessionById`/`sessionsForTask`, O(W) work-log retry detection, parallel CLI probing, bounded untracked/preview file reads, and SQLite `synchronous=NORMAL` + `sessions(resume_session_id)` index

## 0.19.0 - 2026-12-07

- Centered command-palette modals for both **New task** (`⌘N`) and the task **`+` (New session)** button, with Esc/backdrop dismiss keeping drafts intact
- **Import by ID**: paste any Verun task/session ID or external agent session ID in New task's `Import ID` tab or the task `+` palette's always-visible `Recent` tab to open existing Verun tasks/sessions directly (reopening if closed), auto-detect local Claude/Codex transcripts across accounts, or resume by ID with any installed agent
- Session tab rename (right-click → Rename or double-click) and **Move to new task** (preserving history, steps, and Claude resume transcript in a fresh worktree), plus searchable Recent sessions by name and session/resume ID
- Sidebar UX overhaul: attention-needed tasks (waiting on input, CI failing, merge conflicts, errors) rank at the top of their project and the Recent view with distinct tinted styling and inline reason badges instead of moving into a separate section; collapsible projects with persisted state and collapsed counts/attention dots; unified task + project search; fixed inline rename, `Cmd+Shift+P`, `Select` viewport clamping, `RightPanel` reactivity, and preserving active task when toggling Archived
- Local macOS signed and notarized release script (`scripts/release.sh` / `make release`) and interactive UI lab demo seed data

## 0.18.0 - 2026-11-28

- Antigravity CLI (`agy acp`) replaces retired Gemini CLI with persistent ACP streaming, Gemini 4 Neon (`gemini-4-neon`) default model, config-option model/effort/plan-mode switching, image attachments, structured tool approvals, multi-account support (`GEMINI_HOME` + `agy acp --login` / `GEMINI_API_KEY`), and skill discovery

## 0.17.1 - 2026-11-19

- Drop a file anywhere on a chat, not just on its input box, to mention it (images attach); files also drag from the file tree onto the chat
- The fork menu on a chat reply opens under its button into the chat, instead of being cut off at the chat's right edge over your message; every anchored menu now renders above the panes so none can be clipped
- Clicking a task in the sidebar's Recent view or on the task board no longer sometimes does nothing while agents run: rows were rebuilt on every status change, and a click that straddled a rebuild was lost
- Switching to a terminal no longer shows it blank or garbled until something is resized: a terminal shown again, or the window coming back, gets a fresh renderer instead of clearing the glyph cache every terminal shares

## 0.17.0 - 2026-11-13

- Verun needs macOS 10.15 (Catalina) or later
- Voice dictation in the chat and new-task boxes: hold Fn (or Right Option / Right Command) or click the mic, speak, and the text lands in the draft, transcribed on your Mac by Whisper in 12 languages
- Dictation is off by default, Apple Silicon only: Settings > Dictation or the mic button walks through microphone, language, a one-time 574 MB model and Accessibility for the hold key
- The model download can be cancelled, and stops up front when the disk has too little free space
- Each project's new-task box keeps its prompt as a draft until the task is sent or the box is closed, so dictation finishing while it is hidden is not lost
- Cmd+Z undoes a dictated take in a focused chat or new-task box
- Building from source on Apple Silicon needs cmake for whisper.cpp (`brew install cmake`)
- The "Auto-safe" tool policy is now "Auto": Claude chat sessions run in Claude Code's own auto mode instead of Verun's rules, and whatever Claude still asks about comes to you. Every session starts in its tier's mode by name (auto for Auto, default for Ask and Full auto), so a `defaultMode` in your Claude settings can't put an Ask session in auto. Switching tiers mid-turn (even with an approval open), leaving Plan, and approving a plan put a session in its tier's mode
- Verun's worktree guard holds in auto mode: per-session ask rules bring `git worktree remove`/`prune`, deletes and moves under `.verun` (with `sudo`, `bash -c` or `git -C` too), and the usual ways into another task's worktree (`rm` or `mv` with `../`, `find ... -delete` with `..` or `.verun`, `xargs rm`) to the approval card. An auto mode rule covers other phrasings, and leaves the session's own files to it. Nothing is written to your Claude settings
- When Claude's auto mode isn't available for a session's model or account, Verun says so once and asks instead
- The terminal view starts Claude in the mode closest to its tier, always with the same guard: auto mode for Auto, bypass permissions for Full auto (the guard still asks, and the bypass warning is skipped for that terminal only), and the default mode for Ask so it asks (Claude would otherwise start new terminals in auto mode)
- Finished turns fold their work (thinking, in-between messages, tool calls) into one "Worked for 3m 12s · 14 steps · 2 edits" row above the final reply; open it to see every step. Subagents, plan cards, turn-status lines, failures nothing later fixed and work still running stay in view, a failure a later attempt at the same step fixed reads "pnpm lint failed, then passed", and search unfolds everything and shows each step's command
- A running turn has the same row, counting up ("Working for 2m 4s"); its narration is set quieter than replies, its latest three steps stay live with the running one tinted, and older steps group into one line ("Read 3 files, searched 2 times, ran 1 command")
- Steps read as sentences with an icon per kind: "Read src/lib/markdown.ts", Claude's description of a command (the command shows when opened), "+3 −1" on edits, paths relative to the worktree or the project, Codex shell commands without their shell wrapper; a reply's copy and fork buttons appear when you point at it
- Codex: each turn's plan and diff appear in that turn, instead of a later turn updating the first turn's cards
- A running subagent shows its last three steps, as the same rows as its log; opened, its log scrolls in a pane of its own that starts at the newest step and grows upward, with its report below. The background strip above the composer no longer repeats a subagent whose block is on screen
- macOS inline predictive text is off in Verun's windows: its suggestion panel held clicks and keys (Send, Enter) on the main thread until it closed, which read as a freeze of a second or two
- Pasting (in a terminal or the chat box) reads the clipboard in-process instead of starting `osascript` each time, which cost 100-300 ms per paste and more under load
- A terminal you switch back to catches up on its missed output without pausing 30 ms between batches
- A Claude terminal that printed a lot while it was not shown no longer gets an "earlier output omitted" line through its screen on return; Claude is asked to redraw instead (shell terminals keep the note)
- Coming back to a running Claude terminal no longer sits on "Starting Claude Code..." until a key is pressed: the overlay clears as soon as the terminal shows output, including output already on screen
- New task (⌘N) at the top of the sidebar starts a task from either view, including recent activity; the draft's header switches its project (most recently active first) and keeps what you typed
- In the Recent sidebar view, ⌘⌥↑/↓ and ⌘1-9 follow the order on screen (Needs you, then most recent) instead of the project order
- Claude Fable 5.2 (`claude-fable-5-2`) in the Claude model picker, right after the Opus 5.5 default; Fable 5.1 stays selectable as previous-generation

## 0.16.6 - 2026-11-12

- Fork a Claude session onto another account: the fork menu picks which account the fork runs on, copying the transcript into that account's home
- A usage-limit error offers "Continue on <account>": it forks the whole session to that account and picks up where it stopped. Terminal sessions show the same as a floating pill
- Terminal sessions show API errors (usage limit, prompt too long) as errors in their chat history, as chat sessions do
- Restarting into an update stops every session cleanly first (terminal Claudes get a hang-up so they save and exit) and relaunches Verun the way the Dock does, instead of as a child of the old process; with agents working, Restart asks first
- Quitting also lets terminal Claudes save and exit instead of dying with the app
- Verun keeps a log at ~/Library/Logs/com.softwaresavants.verun/verun.log (rotated at 5 MB); a terminal that exits early or with an error logs what it last showed
- "Your turn, work still running" now says what is running (for terminal sessions: "2 agents and 1 shell"), so subagents still working read apart from a lone shell or watcher
- A status key in the sidebar footer explains every task status icon
- Recent tasks in the sidebar are two-line tiles: the title gets the full width, with project, age and shortcut on the line below
- Opening a task from Needs you, or a project from search, keeps the sidebar on All projects instead of switching it to that project's group

## 0.16.5 - 2026-11-11

- Fixed chat sessions freezing for good: a tool call longer than 500 bytes with non-English text (such as Arabic) crashed the session's output reader, so Claude kept working unseen, subagents stalled, and new messages got no reply while the session showed "running". Long tool summaries now cut on a character boundary, and if a session's reader ever fails, Verun stops that session with an error you can retry instead of leaving it hanging

## 0.16.4 - 2026-11-11

- The sidebar can list tasks by recent activity instead of by project (toggle next to the group picker): Needs you stays pinned on top, then every other task in one list with the most recently active first and its project and age beside it; tasks untouched for 3+ days fold under one line, and Cmd+1-9 follow the order shown. The task board orders its cards by recent activity too
- A session whose turn ended with subagents, shells or artifact watchers still going no longer shows as running: it reads as your turn with a still "work in background" icon (chat and terminal alike), so a question Claude asked doesn't hide behind a spinner, and watchers that stop silently can't leave it stuck. Keep-awake still covers the background work, the "completed" notification still waits for it, and switching a terminal session with live background work to the chat is refused instead of stopping it

## 0.16.3 - 2026-11-11

- Coming back to a chat session opens it at a "New · 3 turns since 14:02" line above the turns that finished since you last looked (remembered per session across restarts; also marked when you return to a window left open), with a jump back to it if you scroll away first
- Long chat sessions get a turn outline on the right edge: a tick per prompt that expands on hover or focus into the list of prompts with their times, new and failed turns marked, to jump between turns
- MCP server status moves from the amber banner above the composer into a composer chip: a failed server leads with Reconnect and its error, servers never signed in (such as unused claude.ai connectors) stay quiet and fold into one line, and any server can be hidden for good
- Composer controls wrap as whole controls in a narrow window instead of breaking their labels over lines

## 0.16.2 - 2026-11-10

- Links and file paths open on Cmd-click (Ctrl-click elsewhere) in chat, rendered markdown and terminals, like an editor; a plain click is free for selecting text. They underline with a pointer only while the modifier is held, external links carry a ↗, and a path like `src/a.ts:12:3` opens at that line and column
- Failed tool rows say "Failed" with their first error line while collapsed, running ones show a spinner, Cmd-click on a Read/Edit/Write row opens its file, and an expanded row's output has a copy button
- Code blocks in chat get a header with their language and a copy button (copies the code only); paths in tables lose their chip styling, and tool arguments, thinking previews and turn durations are easier to read
- Expanded agent blocks, tool rows, thinking and wakeups keep their header pinned to the top of the chat while you scroll through them (rows inside an agent pin under its header), so you can collapse them from anywhere; collapsing returns you to the block instead of leaving you further down the conversation
- A subagent Claude resumes with SendMessage shows as its own block where it was resumed, with its task, current step and live progress, instead of an empty "general-purpose" row; the previous run's "didn't finish" note no longer carries over
- Agent blocks and the background strip show the agent's task, not its latest step ("Running ..."), which now appears as the current action
- An interrupted agent reads as stopped, not in error red; the background strip is one row per task without a heading, and the "Ask sideways" pill no longer covers the last block
- Task windows that were open when Verun quit reopen on launch at the same position and size (skipping archived or deleted tasks, and positions on a monitor that is gone)
- Open editor tabs follow edits made outside Verun (agents, other editors) as they happen, not only when the window regains focus: a clean tab updates in place, keeping cursor, scroll and undo, and saving no longer raises a false "changed on disk" conflict. Tabs with unsaved edits still get the keep/overwrite prompt. Markdown and SVG previews follow outside edits too

## 0.16.1 - 2026-11-10

- Chat shows each Claude subagent as one collapsible block with its type, task, live progress (tools, tokens, current action) and result, its own actions nested inside instead of mixed into the main agent's; a strip above the composer lists background agents and shells still running and jumps to their block
- A background subagent's own output no longer flips its session from background to running
- Notifications come from one rule for chat and terminal sessions: "Task completed" only when work actually finished (not when you press Stop, Esc or Ctrl-C, and not while background agents still run), "Task failed" on failure, and one notification per wait for input. Terminal sessions now notify on completion and get unread markers too
- Terminal-view Claude sessions stay working while their turn's subagents or background shells run, instead of showing idle until Claude resumes
- A session whose turn ends while subagents or background shells keep running now shows as working instead of idle, and goes back to running when Claude resumes on its own after they report back; "Task completed" fires once that work settles
- A session's Claude terminal no longer also appears as a "Claude Code" tab in the bottom terminal panel, which left either the panel tab or the session view blank (#250)

## 0.16.0 - 2026-11-09

- Quick tasks: run an agent in any folder (home, a non-git dir, a parent of several repos) without adding a project, from the sidebar + menu or Cmd+Opt+N
- New task composer keeps agent, location, base branch and chat/terminal choice in one row, names the checked-out branch and says "no isolation" for Project folder, and shows whether the task opens in chat or the terminal
- A new task in terminal view starts Claude in the terminal with its prompt, instead of also sending it through a chat process, which duplicated the conversation (#277)
- Recent now lists Claude Code sessions started outside Verun in the task's folder (or the project's main checkout) and continues them in Verun with their history, across the Default and added Claude accounts
- Chat no longer freezes on send or session open: blocks build incrementally per flush, rendered markdown is cached, the streaming message re-renders at most once per frame, and task status lookups are O(1)
- Chat keeps updating in very long sessions (past 50k output items) instead of freezing at the in-memory cap
- Sending a message no longer freezes the window: keep-awake starts and stops `caffeinate` off the main thread
- Streaming text and thinking tokens are merged per 30 ms flush, so a turn is a handful of chat items and DB rows instead of one per token
- Attached terminals send only new output each tick instead of rebuilding the 256 KB scrollback
- Activity monitor samples only Verun's own process tree, off the async runtime, every 10 s while the overlay is closed
- Images load as raw bytes instead of a JSON number array
- Session handoff across harnesses: right-click a session tab, pick "Hand off…", then the target harness, model and account. Verun starts a linked session on it in the same worktree with the handoff packet (recent conversation, branch commits, uncommitted files, full-transcript path) attached to its composer, so you can add your own context before sending; agents can do the same with the new `verun_handoff_session` MCP tool
- Text attachments: non-image files attached to a message are shown as file chips and inlined into the prompt for every harness
- `verun_create_session` and `verun_spawn_task` MCP tools now accept Grok; their agent lists come from the harness registry instead of a hardcoded copy
- Sidebar pins a collapsible "Needs you" queue of tasks waiting on input, failing CI, conflicting or errored, with the reason on each row and a needs-you count on Task board
- Sidebar task rows are single-line, with one distinct icon per state (needs input, error, CI failing, conflicts, running, idle, PR open, merged) instead of near-identical circles and pulsing edges
- Task board splits Ready into Idle, In review and Done, renames Needs attention to Needs you, shows a full count summary, and uses compact one-line cards with the branch in the tooltip
- Sidebar and board read task status from one shared model, so the two can no longer disagree
- Closing a task's Claude terminal no longer marks its session as crashed, so restored tasks don't show a false Error in Needs you
- Switching a Claude session between chat and terminal view continues the same conversation instead of forking it: the other view's Claude process is retired first, and a switch is refused while that process is mid-turn
- Esc or Ctrl-C in a Claude terminal now reads as Idle instead of Status unavailable
- A desktop notification fires when a Claude terminal session starts waiting for input
- Needs you lists how many tasks have an unknown status, linking to the board
- A task's Error comes from its newest session, so an old crashed session left open no longer flags a healthy task
- Keep awake: the cup in the sidebar footer keeps the Mac awake while agents are working (not while they're idle or waiting on you), or keeps the screen on for 30 min to 4 hours or until turned off
- Menus opened near a window edge stay on screen
- `ui-council` project skill: headless screenshots of the real app (`uilab.html`) judged blind and pairwise by Claude and Codex
- Lower resource use on task switch: the tsgo language server starts only when the editor or Problems panel needs it, with at most 2 alive (least recently used stopped); the project-wide typecheck now reruns on file changes
- Only the selected task (and tasks in their own window) keep a file watcher; other tasks refresh git when a session turn ends, local git refreshes are throttled to once per second per task, and window focus refreshes GitHub state for the selected task only
- The terminal panel (xterm + shell) mounts only after it is first opened for a task; hidden terminals stop receiving output and only the 6 most recently used hidden xterms are kept, the rest redraw from the replay buffer (#109)
- Fresh Claude terminal sessions poll for their transcript with backoff (up to 2 s) instead of every 200 ms

## 0.15.0 - 2026-10-26

- Multiple accounts per harness: bind each project to its own Claude, Codex, Gemini, Grok or OpenCode login, or a Cursor API key, with per-account sign-in, identity, usage and sign-out handling
- Claude transcript folders for long or symlinked worktree paths now resolve to the right slug, fixing resume and title lookup for those Default sessions
- Read-policy path checks match whole path components, so sibling folders sharing a prefix are no longer auto-allowed
- Default with an inherited CLAUDE_CONFIG_DIR reads skills from that dir, and ~/.claude reads are no longer auto-allowed
- Session titles fall back to a plain title instead of borrowing another login: non-Claude sessions on added accounts get a plain title unless the project binds an added Claude account, and Default sessions still use Claude titling
- Deleting a task waits at most 10 s on a locked keychain
- Shells, hooks and dev servers in projects bound to an account lose inherited provider vars
- Confirm dialogs no longer confirm when Enter is pressed on a focused Cancel or other button
- A new session that fails to start (new-session menu, Cmd+T, /new-session, Retry in new session) shows an error toast instead of failing silently
- Claude in Chrome "Enabled by default" is read from the session account's own Claude config

## 0.14.6 - 2026-10-25

- Tools the Claude CLI marks as needing a person are never auto-approved, even in Full auto, and their approval card shows the CLI's title/description with Deny as the keyboard default (#279)
- MCP server questions (elicitations) show as an in-chat form or link instead of silently stalling the tool call (#279)
- MCP servers that failed or need sign-in are shown above the composer with Sign in / Reconnect actions (#279)
- Claude in Chrome tools now load in UI sessions when "Enabled by default" is on (Verun passes `--chrome`, since the CLI ignores that setting in stream-json mode) (#279)
- Cmd+V in terminals pastes screenshots/copied images and Finder files as quoted paths, so image paste into Claude Code works reliably (#278)
- File mentions with spaces in the path serialize as `@"path"` so drafts and sent messages keep them intact (#278)
- Dropping or pasting documents into the chat composer inserts them as @-mentions; dropped images attach again (native drops never reached the DOM handler) (#278)
- Clicking a desktop notification now focuses the right window and session instead of every open window switching tasks (each window sent its own notification with colliding IDs) (#278)

## 0.14.5 - 2026-10-16

- Terminal-to-chat transitions no longer ingest the same Claude user, assistant, and tool messages from both streaming and transcript sources (#277)

- Claude terminal activity feeds the task board and sidebar through isolated observer hooks, with explicit unknown status and process-exit recovery

- Live task board groups work by attention, running, ready, and archived states, with project/group filters and task search (#271)

## 0.14.4 - 2026-10-14

- Terminal file links validate file existence before becoming clickable, ignoring dotted prose and nonexistent paths.
- Terminal file links no longer mistake bare website addresses for local files.
- Task headers show the owning project in main and detached windows (#274)
- Terminal-mode tasks receive transcript-based titles while preserving manual names (#275)
- Wrapped terminal file links open persistent tabs, including read-only files outside the workspace (#273)

## 0.14.3 - 2026-10-14

- Terminal file drops target only the originating window and visible terminal, with scale-aware hit testing and reliable listener cleanup (#276)
- Task draft selectors use compact controls; model search has a rounded field without redundant headings
- New task composer combines harness and model selection in one dropdown with a harness sidebar and searchable models
- Task drafts use a stable prompt/cloud switch, a tighter composer, and compact workspace details
- New tasks open as drafts with workspace selection below the composer; sending the first message starts work in an isolated worktree, the project repository, or any existing folder
- Existing-directory tasks preserve shared files on archive/delete and hide Git controls in non-Git folders

## 0.14.2 - 2026-10-12

- Claude defaults to Opus 5.5 for new model selections; Opus 5 remains available

- Terminal file paths open in the editor at their line and column, resolving relative paths from the shell directory and reporting missing files

- Project groups organize the sidebar with flat sections, a group filter, global project search, and cross-group attention alerts.

- Cloud imports run in the background with named sidebar tasks, progress, and retry, freeing the New Task dialog immediately.

## 0.14.1 - 2026-10-07

- Cloud imports keep the session title as the task name and show loading placeholders plus selected-session import progress.

- Prefetch cloud sessions when New Task opens and reuse the picker when switching between Local and Cloud.

- Replace native dropdowns with a styled, keyboard-accessible Select component.

- Cloud sessions are searchable and selectable directly in New Task, with one-click local import through the Claude CLI and no manual terminal steps

- Model selector includes Claude Opus 5.5 and GPT-6.1 Sol alongside GPT-6 Astra

## 0.14.0 - 2026-10-02

- Claude cloud sessions can continue locally in a new task with imported history and an independently verified worktree branch

## 0.13.2 - 2026-10-01

- macOS app declares microphone access for voice input in terminal applications such as Claude Code

## 0.13.1 - 2026-09-21

- Terminal output uses bounded parser backpressure while preserving window-to-window replay; generated-file events are filtered and background typechecks share an app-wide four-process limit

## 0.13.0 - 2026-09-18

- Refresh Claude and Codex model options: Claude picker leads with the Claude 5 family (`claude-opus-5` default, plus `claude-fable-5-1`, `claude-sonnet-5`, previous-gen `claude-opus-4-8`, `claude-haiku-4-5`); Codex leads with GPT-6 Astra (`gpt-6-astra` default, plus `gpt-5.6-sol`/`gpt-5.6-terra`/`gpt-5.6-luna` and `gpt-5.5`). Dropped `gpt-5.4`, `gpt-5.4-mini` (retired 2026-08-31) and `gpt-5.3-codex`. Codex turn default also bumped to `gpt-6-astra`
- Shift+Enter in terminals (including the agent terminal view) sends ESC+CR instead of submitting, so agent TUIs like Claude Code insert a newline. Matches the sequence `/terminal-setup` configures for VS Code / iTerm2; inert in a plain shell
- RPC turn failures now surface the JSON-RPC error `data` payload, not just the generic `message` - e.g. Grok's `Internal error` now reads `Internal error: API error (status 402 Payment Required): Grok Build usage balance exhausted`
- Grok models are discovered dynamically via `grok models` (static fallback `grok-4.6` / `grok-4.5`); Grok 1.0 moved the default to `grok-4.6`
- Grok CLI support via ACP (`grok agent stdio`): streamed reasoning and text, tool cards with per-card diffs, interactive permission approvals, resume, and usage/cost. The Codex app-server RPC path was generalized into a protocol-agnostic `Agent::rpc_*` seam (`spawn_rpc_session` + a shared JSON-RPC transport in `agent/rpc.rs`) that both Codex and Grok flow through, so no parallel path was cloned. Plan mode, reasoning-effort selection, and attachments are deferred for Grok (not exposed over ACP yet)
- Clone GitHub repo dialog: row clicks now select a repo instead of cloning immediately and stamp the repo URL into the search input; the local filter normalizes URL queries to the `owner/repo` slug so the list stays narrowed after selection. An explicit Clone button at the bottom-right stays disabled until both a repo (or URL/slug query) and a destination folder are set. Destination folder moved below the result list. While cloning, the picker stays visible (controls disabled) and a compact `max-h-[10rem]` terminal-style preview box appears above the footer streaming git's `--progress` stderr (newest line at the top, capped at 200 lines) via a new `clone-progress` Tauri event from `clone_repo_with_progress` in `github.rs`; the Clone button reads "Cloning..." while git is running
- Fix `Clone failed: git clone failed: … the repository exists.` for users without SSH set up. GitHub clones now go over HTTPS (`https://github.com/<owner>/<repo>.git`) so `gh auth login`'s credential helper supplies the OAuth token instead of relying on user SSH keys. The unused `resolve_repo_clone_urls` + its `gh repo view` roundtrip are gone. A failed clone now also `fs::remove_dir_all`s the partial worktree git left behind, so retrying doesn't immediately hit "Destination already exists"
- Clone GitHub repo dialog no longer scrolls vertically when the destination folder's autocomplete dropdown opens. Overriding the base `Dialog`'s `overflow-y-auto` with `!overflow-visible` lets the absolute-positioned `PathAutocomplete` list pop out below the dialog instead of clipping (which was the trigger that forced the dialog into a scroll container). `PathAutocomplete`'s dropdown also tightened from `max-h-56` to `max-h-40` so it stays compact when there are many sibling folders
- Clone GitHub repo dialog: don't re-fetch the picked repo from GitHub after selecting it — the search input is stamped to the repo URL but the debounced remote lookup short-circuits when the query equals the picked repo's URL or slug. Selected row now uses the same surface as hover (no accent ring), keeping the check icon as the sole "this one's picked" affordance
- Fix `Clone failed: Failed to parse gh repo view output: missing field starCount`. `gh repo view --json` emits `stargazerCount`, not `starCount`; `RemoteRepo.star_count` now accepts both via `#[serde(default, alias = "stargazerCount")]`
- Clone GitHub repo dialog: the inline spinner inside the search input is gone, replaced with shimmer rows in the result list while remote search is in flight; local filter is tokenized and ranked (exact repo-name > prefix > substring > owner > description) so multi-word queries match and best hits surface first
- Clone GitHub repo dialog redesigned for a macOS command-palette feel: roomier modal padding, properly inset search field (icon + text spacing), padded scroll list with rounded hover/selected rows, vertically centred repo rows, stronger name/secondary-text hierarchy, and breathier footer shortcut groups. `Dialog` gained an optional `class` prop for per-modal chrome overrides
- Clone GitHub repo dialog repo suggestions now show the owner's avatar — the organization's logo for org repos, the user's profile photo for personal repos (`/user/repos` now surfaces `owner.avatar_url` / `owner.type`) — falling back to a building icon when no avatar is available
- Clone GitHub repo dialog footer no longer shows the Backspace shortcut hint; empty search no longer closes the dialog on Backspace (use Esc)
- Add **Clone from GitHub** on the first-screen empty state (no projects yet) and **Clone GitHub repo...** in the sidebar `+` menu — both open the same dialog: typeahead over your GitHub repos (sourced via `gh api /user/repos`), destination folder picker, then clone and register the project in one flow. Falls back to a "paste a Git URL" input when `gh` is missing or unauthenticated.
- Start button tooltip now reads "Start project (F5)" instead of inlining the raw start command, so a long `pnpm tauri dev --config ... --features ...` no longer overflows or wraps the OS tooltip. The full command is still visible in project Settings
- `classify_envelope` rustdoc wraps XML/path samples in text-markdown fences so `cargo test --doc` does not compile them as Rust (indented `///` blocks are doctests by default)
- Saving `.gitignore` or `.git/info/exclude` triggers a full refresh of cached file-tree listings for the task so ignored/dimmed state updates immediately (not only the ignore file’s parent folder)
- File tree directory listing uses `read_dir` instead of the ignore walker so `.gitignore` / `.ignore` rules no longer hide entries (ignored items stay visible and dimmed only)
- File tree rows for gitignored paths use reduced opacity (`git check-ignore` batched per directory listing), matching the usual editor convention for ignored vs tracked files
- Running PTY terminals now repaint when you flip dark ↔ light mode. xterm v6's WebGL renderer caches its texture atlas, glyph cache, and rectangle-batch buffers per renderer instance, so setting `term.options.theme` updated the option object but the canvas kept painting the palette baked in at construction — old terminals stayed dark in light mode and new terminals stayed light when switching back. The appearance subscriber now disposes the WebGL addon and reloads a fresh instance after writing the new theme, so xterm runs `setRenderer → _fullRefresh` and every visible cell repaints in the new colors. DOM-renderer callers (BtsLogPane, the inert `Terminal.tsx` log view) were unaffected and stay on the simpler subscribe path.
- Terminal panel chrome now flips with the theme: the outer container was baking in `bg-[#0a0a0a]` so the empty state and any gaps around the xterm canvas stayed black even after switching to light mode. Replaced with `bg-surface-0` so it tracks the active theme like the rest of the panel.
- Side question (`/btw`) for Claude sessions: ask an ephemeral question without polluting the transcript. Type `/btw <question>` in the composer (auto-completes from the slash-command palette), or - while the agent is streaming and you've scrolled to the bottom of the chat - click the small "Ask sideways /btw" pill that takes the place of the scroll-to-bottom button (same screen real estate, swapped by context). Q/A are not persisted to `output_lines` and never re-enter conversation history on resume; `synthetic` fallbacks are badged distinctly. Wires through a new `ask_side_question` Tauri command on top of the existing control-request plumbing.
- Mid-loop API errors (e.g. ConnectionRefused after tools already ran) now surface a `Continue` button instead of `Retry`. It sends `continue` to the resumed session so Claude picks up from the persisted tool results instead of redoing the whole turn from the original prompt. `Retry in new session` is hidden in this case since it would discard the in-flight progress. Fresh-failure turns (no assistant content yet) keep the original Retry / Retry-in-new-session pair
- Cmd+Alt+Left/Right now cycles between sessions in the current task when viewing a session (wraps at edges). The shortcut still cycles editor tabs when a file is open, mirroring Ctrl+Tab's view-aware behavior
- File edits detected by the worktree watcher now trigger a debounced local git refresh, so status/commits/branch state update automatically as you change code without hitting GitHub
- Local git refresh now uses non-locking read-only git commands, so viewing status no longer rewrites `.git/index` and self-triggers endless `git-local-changed` watcher loops
- Successful in-chat `gh pr create/reopen/close/ready/merge` commands now invalidate GitHub overview immediately, so PR state updates without waiting for process exit or background refresh
- Selected tasks now refresh GitHub overview at session end when an agent likely changed remote state, and dev builds show a live GitHub debug panel with cache/fetch activity
- Session-created pull requests now trigger a scoped GitHub overview refresh when the task is already tracking remote state, so the PR badge/link appears without a manual refresh
- GitHub sidebar/PR/Actions refresh now uses cached Rust-side snapshots with scope-based invalidation, so local git changes stop fan-out refreshing GitHub and Actions/PR data refresh only when their remote state actually changes
- Claude Code sessions now offer a UI / Terminal toggle: Terminal runs `claude --resume <id>` in a real PTY so you get the unmodified TUI, while still tailing `~/.claude/projects/.../<session>.jsonl` so history, fork, branch, and search keep working with no data gap. The mode is sticky per session, with a Settings default under General → Claude Code, and survives app restarts. Ctrl+D / `/exit` / crash exposes a one-click Reconnect
- Skip the "Do you trust this folder?" Claude TUI prompt for new task worktrees. Verun creates the worktree, picks the branch, and is the one running `claude` in it - the prompt is pure friction in our context. Before spawning the PTY we merge `projects[<worktree>].hasTrustDialogAccepted = true` and `hasCompletedProjectOnboarding = true` into `~/.claude.json` (atomic temp + rename, mutex-serialized to avoid clobbering concurrent spawns, idempotent so re-opens are no-ops, refuses to overwrite a corrupt config so user settings stay safe). Claude has no CLI flag for this; the JSON merge is the only path
- Slash commands run in terminal mode now show in the UI chat as a clean `/<name> <args>` line (e.g. `/adapt wassup`) instead of being dropped or leaking as raw XML. Skill bodies and bare `<local-command-stdout>` post-execution envelopes are still hidden since the model needs them but the user doesn't.
- Filter Claude Code's local-command envelopes (`<local-command-caveat>`, `<command-name>`, `<local-command-stdout>`, etc.) out of the UI chat. The TUI injects them as fake `user` messages so its model can see what slash commands the human ran in terminal mode (`/model`, `/exit`, `/clear`, ...) - they're scaffolding for the model, not user-facing content. They were leaking into UI mode as raw XML + ANSI escapes whenever the user toggled back. Filter at the JSONL parse layer (matches at start of message text only, so real user messages that happen to discuss the syntax still render)
- Terminal-mode Claude sessions now honor the per-session model pick. The spawn command threads `sessions.model` through as `claude --model <name>` (alias like "sonnet"/"opus" or full id like "claude-sonnet-4-6"), matching the SDK-backed UI mode. Empty/unset model falls back to the user's Claude default
- Centered "Starting Claude Code…" spinner now overlays the terminal between the moment the PTY is requested and Claude printing its first frame, so the user gets feedback during the boot gap instead of seeing an empty xterm. Hides on the first non-empty `pty-output` event matching the terminal id (ignores empty keepalives and unrelated terminals)
- Toggling a fresh Claude session to terminal mode now spawns the TUI immediately instead of leaving the user in chat mode. Backend spawns plain `claude` (no `--resume` / no `--session-id`, since `--session-id` is actually a resume-an-existing-session flag despite the misleading help text) and watches `~/.claude/projects/<encoded-cwd>/` for the new `<uuid>.jsonl` Claude writes when the user sends their first turn. On discovery the watcher persists the UUID as the session's `resume_session_id`, emits `session-resume-id` (so the rest of the app instantly sees the session as resumable), and starts the normal transcript tail. Subsequent reopens use the existing `--resume` path. `canUseTerminalView` no longer requires a resume id - any Claude session is eligible
- Move the UI / Terminal toggle into the Claude session tab as a tiny 2-segment icon control next to the cost (chat icon for UI, terminal icon for Terminal). Both segments are always visible so it reads as a toggle at a glance, with the active mode highlighted in accent. Tooltips are now jargon-free ("UI view" / "Terminal view"). The previous full-row pill above the chat is gone. Renders for any Claude session - including fresh ones with no resume id yet, so a brand-new task can opt in to terminal mode before the first message is sent (the actual swap to the PTY is gated by `canUseTerminalView` in TaskPanel and only happens once the resume id arrives, but the user's intent is captured immediately). On inactive session tabs the control collapses to zero width via a 200ms ease-out transition (max-width + opacity, with `-ml-1.5` cancelling the parent's gap so there's no phantom space) so changing the selected session slides the tab width smoothly instead of snapping. Respects `prefers-reduced-motion`. Clicking the toggle is a per-session override only - the global default is changed exclusively via Settings → General → Claude Code, so a one-off toggle on a single session doesn't quietly retrain what every future session opens as
- Switching between two terminal-mode Claude sessions in the same task now actually shows each session's own PTY instead of leaving the visible terminal stuck on whichever one mounted first. The view re-keys on `selectedSessionId` so it remounts on switch. The PTY itself stays alive across switches and across UI ↔ Terminal toggles - `claude_terminal_open` is idempotent per session so the second mount rejoins the existing handle, and ShellTerminal reattaches the existing xterm via the terminals registry. Real cleanup still happens at session close (`close_all_for_task`) and on PTY exit (`drop_if_stale`)
- Claude Code terminal sessions now capture pasted images: the JSONL transcript tail decodes `image` content blocks, writes the bytes to the blob store, and persists the user message as a `verun_user_message` line with attachment refs - so when you toggle back to UI view the chat shows the same image bubble you'd get from the in-app composer. Refcount tracking + GC keep storage bounded
- Fix Terminal toggle staying disabled after the first message: the resume_session_id was written to the DB but no Tauri event was emitted, so the live `Session` object's `resumeSessionId` stayed null until the session was reloaded. A new `session-resume-id` event now fires alongside every `SetResumeSessionId` write (Claude immediate, Codex turn-end, Codex thread/start, clear_session), and the frontend store updates the session in place
- Drag-and-drop now works in the Claude Code terminal view: drop one or more files anywhere over the terminal area and the absolute paths are typed into the PTY (single-quoted with POSIX escaping for spaces and quotes), so Claude's TUI picks them up the same way it would from a native terminal. Drops are forwarded directly via the `tauri://drag-drop` event with no bbox hit-test, so subsequent drops keep working after layout shifts (the previous version compared Tauri's physical-pixel position against `getBoundingClientRect`'s CSS pixels and silently dropped events after the first one). MessageInput is unmounted in terminal mode, so there's no competing drop target to disambiguate
- Cmd+V now pastes images into the Claude terminal view by letting xterm.js's native paste flow forward the bracketed-paste sequence to the PTY untouched (new `disableCmdVIntercept` prop on `ShellTerminal`). Claude Code's TUI polls NSPasteboard itself when it sees the paste sequence and renders the image as `[Image #1]`, matching its behavior in Apple Terminal. The previous approach saved the clipboard image to a temp file and typed the path - this turned out to be unnecessary because Claude Code reads the OS clipboard directly
- Fix garbled text in every PTY view (Claude terminal, shell terminals, bootstrap scaffold log): the reader was decoding each `read()` chunk with `String::from_utf8_lossy` independently, so any multi-byte codepoint that straddled a 4 KiB read boundary (😄 = 4 bytes, — = 3 bytes, … = 3 bytes - all common in Claude TUI output) got split into U+FFFD replacement characters. The `???` and `??` blobs and stray-letter artifacts users saw mid-frame were those replacement chars; later cell-position writes downstream of the corrupt chars then mis-rendered. Reader now keeps a partial-UTF-8 buffer across reads, emits only the longest valid prefix, and holds the trailing partial bytes for the next chunk. Genuinely invalid bytes still get replaced per the standard. Also swapped `WebglAddon` for `@xterm/addon-canvas` and dropped `customGlyphs` + `rescaleOverlappingGlyphs` while debugging - canvas + simpler config is a fine default; the UTF-8 fix is the actual root cause
- Changes pane: full overhaul. Three sections (Conflicts / Staged Changes / Changes), inline stage/unstage/discard/open-file actions, commit composer with smart-commit, amend, and Commit & Push, conflict-resolve dialog (ours / theirs / stage as-is), and corrected status taxonomy across Rust and TypeScript. Optimistic section-membership patches keep interactions snappy; the watcher reconciles. Preserves the commit draft on failed commit; binary staged/unstaged diffs short-circuit instead of rendering garbled UTF-8; Stage All and smart-commit fallback refuse when conflict markers are present; Amend is disabled while conflicts exist
- Auto-allow `git push --force-with-lease` and `--force-if-includes` in Normal trust (the safe variants used after rebase). Bare `--force` / `-f` and `--delete` still require approval
- Auto-allow Read/Glob/Grep/LSP under `~/.claude` (skill caches, plugin assets, settings) so Claude can load its own skills without prompting
- Task right-click menu now has Start App / Stop App, mirroring the toolbar's start-command toggle so you can run/kill a task's dev server without opening it. Disabled while the setup hook is running; if no start command is configured the entry becomes "Set Up Start Command..." and jumps straight to project settings
- Fix the git toolbar dropdown ("Commit & Push", "Merge PR", etc.) becoming unclickable while a session was generating a response. Each file/git event during streaming triggered `refreshTaskGit`, which wrote fresh `status`/`commits`/`branchStatus` objects via `produce`. The dropdown's action factories returned new `GitAction` objects on every reactive read, so `<For each={secondaryActions()}>` saw new references and tore down + recreated every menu row, racing the user's mid-flight click. Action factories are now `createMemo` with stable references (label-based equals where the label can switch), and dynamic message bodies are computed inside the click handler so cached objects don't go stale

## 0.12.0 — 2026-06-08

### Better Multi-Window Workflow

- Keyboard shortcuts now behave consistently in both the main window and detached task windows, including starting a new session, quick open, search, tab navigation, and fix-in-new-session flows
- Detached task windows now feel complete: save-conflict prompts appear correctly, Problems/LSP diagnostics show up there, and unread indicators stay in sync when you are already watching a task in another window

### Smarter Follow-Ups And Notifications

- Scheduled wakeups now reliably resume a session with the follow-up prompt when the timer expires, and those wakeups render clearly in chat instead of looking like a normal user message
- Side questions can keep running in the background if you close the panel, with clearer in-app states for "asking" and "answer ready"
- Desktop notifications now use the session name when available, so it is easier to tell which conversation needs attention

### Updated Model Support

- Claude session creation now surfaces Claude Opus 4.8 at the top of the model list
- Codex model selection has been refreshed to the current GPT-5.5-era coding models, and new Codex sessions now default to GPT-5.5

### Safer Project Setup

- Creating a task no longer edits a committed `.mcp.json` in your repo; Verun keeps its per-task MCP wiring in app data instead

## 0.11.0 — 2026-05-12

### Activity monitor

- Activity chip in the window's title-bar area shows total RAM and CPU% at a glance. Click it to open a per-task breakdown listing each running task's RAM, CPU, and branch. Verun walks its own process tree and attributes the session agent, LSP, and terminals back to each task, so you can see which task is hot rather than just "Verun is using X memory"

### Claude Code: UI ↔ Terminal toggle

- Each Claude session now has a UI / Terminal toggle in the session tab. UI mode is the familiar chat view; Terminal mode runs `claude --resume <id>` in a real PTY so you get the unmodified TUI. Verun keeps tailing the session's history file in both modes, so fork, branch, and search keep working with no data gap. Mode is sticky per session, survives restarts, and has a global default under Settings → General → Claude Code. Ctrl+D / `/exit` / crash exposes a one-click Reconnect
- Fresh Claude sessions can opt into Terminal mode before sending the first message - Verun watches for the new session file Claude writes on first turn and routes subsequent reopens through `--resume`
- Drag-and-drop in the Terminal view: drop one or more files anywhere over the terminal and their absolute paths are typed into the PTY (POSIX-quoted), so Claude's TUI picks them up the same as a native terminal
- Cmd+V pastes images into the Terminal view through xterm.js's bracketed paste, so Claude's TUI reads them from the OS clipboard and renders `[Image #1]` - same behavior as Apple Terminal
- Pasted images in the Claude terminal also show up in the UI chat: the transcript tail decodes image blocks and persists them as user-message attachments, so toggling back to UI mode shows the same image bubble
- Slash commands run in the Terminal (`/model`, `/clear`, `/exit`, ...) now show in the UI chat as a clean `/<name> <args>` line instead of leaking through as raw XML + ANSI escapes when you toggle back to UI mode
- Switching between two Terminal-mode Claude sessions in the same task now shows each session's own PTY (previously the visible terminal stayed on whichever mounted first). PTYs stay alive across switches and UI ↔ Terminal toggles, with real cleanup at session close
- Skip the "Do you trust this folder?" prompt that Claude's TUI shows on first launch in a new worktree - Verun created the worktree and is the one running `claude`, so the prompt is pure friction
- Terminal-mode sessions honor the per-session model pick
- A centered "Starting Claude Code…" spinner overlays the terminal during the boot gap so you see feedback instead of an empty xterm
- Fix: the Terminal toggle no longer stays disabled after a fresh session's first message - the new resume id is now broadcast to the UI as soon as Claude writes it

### Side questions for Claude

- Ask an ephemeral question without polluting the transcript: type `/btw <question>` in the composer (auto-completes from the slash-command palette), or - while the agent is streaming and you've scrolled to the bottom - click the "Ask sideways /btw" pill that takes the scroll-to-bottom button's place. Q/A is not persisted to history and never re-enters the conversation on resume

### File tree and .gitignore

- Gitignored paths now stay visible but appear dimmed, matching the usual editor convention - instead of being hidden entirely
- Editing `.gitignore` or `.git/info/exclude` immediately refreshes the whole task's file-tree dimming (previously only the parent folder of the ignore file was updated)

### Git status and PR refresh

- Editing files in a task's worktree now triggers an automatic, debounced local git refresh, so status / commits / branch state update as you code, without hitting GitHub
- Successful `gh pr create/reopen/close/ready/merge` commands from chat refresh the GitHub overview instantly instead of waiting for the next background poll
- The selected task refreshes GitHub overview at session end when an agent likely changed remote state. Dev builds also show a live GitHub debug panel with cache/fetch activity
- Local git refreshes use read-only commands that don't rewrite `.git/index`, so viewing status no longer self-triggers watcher loops
- GitHub sidebar/PR/Actions data is now cached in Rust with scope-based invalidation, so local git changes stop fan-out refreshing remote state and Actions/PR data refresh only when it actually changed

### Shortcuts

- Cmd+Alt+Left/Right cycles between sessions in the current task when viewing a session (wraps at edges); still cycles editor tabs when a file is open

### Reliability

- Mid-loop API errors (e.g. ConnectionRefused after tools have already run) now offer a `Continue` button that resumes from persisted tool results instead of redoing the whole turn from the original prompt. Fresh-failure turns keep the Retry pair
- Fixed garbled text in all PTY views (Claude terminal, shell terminals, bootstrap log): multi-byte glyphs (😄, —, …) that spanned a read boundary were being split into replacement characters. The reader now buffers partial UTF-8 across reads so glyphs stay intact
- Running terminals now repaint correctly when you flip dark ↔ light mode (xterm's WebGL renderer was caching the original palette)
- Terminal panel chrome now tracks the active theme instead of staying black in light mode
- Release builds no longer fail under pnpm 11, which removed `onlyBuiltDependencies` and now hard-errors (`ERR_PNPM_IGNORED_BUILDS`) on unapproved dependency build scripts; a `pnpm-workspace.yaml` now allows `esbuild`'s build script
- Windows release builds no longer fail in WiX `light.exe`: the MSI bundle target is dropped (the release only ships the NSIS installer), so the bundled LSP `node_modules` tree no longer chokes the MSI packager

### Polish

- The Start button tooltip reads "Start project (F5)" instead of inlining the raw start command, so a long `pnpm tauri dev --config ... --features ...` no longer overflows the OS tooltip. The full command is still visible in project Settings

## 0.10.0 — 2026-04-28

### Bootstrap a new project without leaving Verun

- The sidebar `+` button now offers "Bootstrap a new project..." alongside "Add existing project...". Pick your frontend, backend, database, ORM, auth, runtime, addons, examples, and package manager from a visual builder, watch the equivalent [Better-T-Stack](https://better-t-stack.dev) CLI command update live (one-click copy), and scaffold straight into a parent folder of your choice
- Sensible defaults pre-filled (TanStack Router + Hono + Bun + tRPC + SQLite + Drizzle + Better-Auth + Turborepo) and every option shows an official brand icon with a short description
- Incompatible combinations are outlined in red with a personalized reason. One click on the card applies the auto-fix that flips the dependent fields, no confirmation step or hunting for what to change. Compatible picks auto-pair for you. Validation is verified against the live CLI across 83 representative configurations so disabled cards match exactly what the CLI would reject
- Folder picker: type a name that doesn't exist and an inline `+ Create "<name>"` row appears, one click creates the directory and applies the path. Per-row folder icons, scroll-into-view on arrow-key navigation
- `⌘↵` submits; scaffold progress streams live in an inline terminal with elapsed time; cancel kills the process and cleans up the partial directory. On failure the last 40 log lines stay visible with a Retry button
- Your last config is remembered across sessions and completed projects hand off to the existing Add Project dialog with `.verun.json` hooks pre-filled

### Storage

- New Settings → Storage panel: configurable retention TTL and disk cap, "Run cleanup now" button, and a breakdown modal showing referenced vs unreferenced bytes
- Image and file attachments now use a deduplicated, content-addressed store under the hood, so identical pastes don't bloat your disk and old attachments are garbage-collected automatically
- Existing attachments migrate to the new store on first launch, no action required

### Performance

- Long-running sessions now open in tens of milliseconds instead of seconds. Verun loads the latest 250 messages on first paint and lazy-loads older history as you scroll up. Your scroll position stays anchored across loads so reading old messages doesn't jump
- Switching tasks no longer leaks messages or stale UI from the previous task into the new one
- New-task creation no longer fails with "Too many open files" on accounts with many existing tasks

### Shortcuts and navigation

- Cmd+Alt+Down / Cmd+Alt+Up move between tasks in the sidebar (wraps at the edges), complementing the existing Cmd+Number jumps

### Fixes

- Returning to the app no longer steals focus from the terminal back to the task composer. Shell terminal cursor now renders as a hollow outline when unfocused so it's obvious whether keystrokes will land in the PTY
- Full Auto trust level no longer prompts on commands with exotic shell syntax (heredocs with embedded scripts, etc.). Normal mode still requires approval on those commands
- Fixed armed steps silently dropping image attachments when the session became idle, so the agent only saw the text. Attachments now arrive intact

### Polish

- Empty-state: when no projects exist, the sidebar hides and the "Add Project" + "Bootstrap new" actions live side-by-side in the main area
- Brand icons across the bootstrap dialog now respect your theme (white-on-white and black-on-black marks fixed), and the icon set has expanded (Better-Auth, MCP, Neon, Fumadocs added; Next.js mark replaced with the official Vercel "N")
- MCP server (in-app host): exposes Verun task state to Claude Code via JSON-RPC 2.0 over a Unix socket at `<app_data>/mcp.sock`. First slice ships `verun_list_tasks` (pagination + scope filter); per-connection identity handshake (`{"task_id":"..."}`) tells the host which task is calling so default-scope queries return only sibling tasks within the caller's project. Spec version `2025-11-25`. Unix-only feature (macOS + Linux); Windows builds skip the in-app host and the relay binary is a no-op stub
- New `verun-mcp-relay` binary: thin per-session stdio<->Unix-socket forwarder Claude Code launches as its MCP server. Reads `VERUN_TASK_ID` + `VERUN_MCP_SOCKET` from env, writes the identity frame, then ndjson-pipes between stdin/stdout and the in-app host. Stdin EOF half-closes the socket so in-flight responses still drain
- `create_task` writes `<worktree>/.mcp.json` so Claude Code auto-discovers the Verun MCP server on launch — `command` points at the sibling `verun-mcp-relay` binary, `env` carries `VERUN_TASK_ID` and the socket path. Existing `.mcp.json` files (e.g. project-level entries committed to the repo) are merged: only the `verun` entry is overwritten, every other server survives. Failure is non-fatal; task creation continues and the task just runs without the in-app MCP. Skipped on Windows (Unix domain sockets only)
- `verun_read_task_output` MCP tool: read the most recent agent output from a sibling task. Tail by byte budget (default 16 KiB, 1 KiB-64 KiB clamp) with cursor-based pagination for older history; defaults to the latest session for the task, or pass `session_id` to target a specific one (must belong to the named task). Returns chronological lines plus task/session metadata so an agent can reason about what its sibling is doing
- `verun_send_message` MCP tool: deliver a user-style prompt to a sibling task's running agent. Goes to the latest session by default or an explicit `session_id` (cross-task validation rejects mismatches). The tool routes through an in-app action worker that holds the Tauri runtime state, so the message lands via the same path as a UI-typed message - persistent agents reuse their stdin, non-persistent agents respawn. Returns once the message has been queued; agents observe responses via verun_read_task_output
- `verun_spawn_task` MCP tool: create a new sibling task with its own worktree, branch, and first agent session. Defaults to the caller's project, claude agent, and project base branch; `project_id` / `base_branch` / `agent_type` (claude|codex|cursor|gemini|opencode, anything else is rejected) override per-call. Optional `initial_message` is delivered to the new agent immediately after boot so a calling agent can hand off work in a single round-trip. Returns task_id, generated branch, session_id, agent type, and whether the initial_message was delivered
- `verun_app_start` / `verun_app_stop` / `verun_app_logs` MCP tools: control a task's project start command (Dev Server) without leaving the agent. `app_start` is idempotent - if a Dev Server PTY is already alive for the task it returns the existing terminal_id with `already_running=true` instead of spawning a duplicate. `app_stop` returns `stopped=false` when nothing was running so it's safe to call speculatively. `app_logs` tails the start command's buffered terminal output (default 16 KiB, 1 KiB-64 KiB clamp) for boot verification, framework warnings, or post-crash stack traces. All three default to the caller's task and reject unknown task_ids with E_INVALID_PARAMS
- `verun-mcp-relay` is now bundled into `Verun.app/Contents/MacOS/` for production builds via Tauri's `externalBin` sidecar mechanism. A small `scripts/copy-relay-sidecar.mjs` runs in `beforeBuildCommand` to drop an empty placeholder at the path tauri-build validates, then runs again in `beforeBundleCommand` to overwrite it with the cargo-built `target/release/verun-mcp-relay` so the real executable lands in the .app. Release `Verun.app` installs now have a working in-app MCP server out of the box; production parity with the dev workflow
- Pre-approve 6 safe MCP tools (`verun_app_logs`, `verun_list_tasks`, `verun_list_sessions`, `verun_app_start`, `verun_app_stop`, `verun_app_restart`) in `.claude/settings.local.json::permissions.allow` so sibling agents don't prompt on every call. Read-only and worktree-scoped lifecycle operations stay frictionless. Mutating tools (`verun_send_message`, `verun_create_task`, `verun_create_session`) remain gated
- `verun_list_sessions` MCP tool: list a task's sessions so an agent can pick a specific `session_id` for `verun_read_task_output` or `verun_send_message`. Defaults to the caller's task and running sessions only; pass `include_closed=true` for closed ones. Returns a trimmed projection (id, name, status, agent, model, started_at, ended_at, parent_session_id, forked_at_message_uuid, total_cost) without internal token columns
- `verun_create_session` MCP tool: start a fresh agent session inside an existing task (same worktree, same branch) so an agent can spin up a clean conversation thread without losing the task's working state. Defaults to the caller's task and inherits the agent_type of the task's most recent session (falling back to the project default). Optional `model` override; optional `initial_message` is delivered to the new session immediately after creation. Routes through the same action worker as `verun_send_message`/`verun_spawn_task` so it lands on the runtime state correctly
- Helpful errors for session lookups: `verun_read_task_output` and `verun_send_message` now point agents at `verun_list_sessions` when a `session_id` doesn't exist, and at `verun_create_session` when a task has no sessions yet. Cross-task session_id mismatches now name both task IDs and suggest the correct argument to pass
- Fix terminal pane showing a blank dev server when started while terminal is already open. Reactive store updates in `spawnTerminal` are now batched so `ShellTerminal` mounts with the correct active state immediately instead of starting hidden, preventing xterm.js from initializing with 0×0 dimensions

## 0.9.0 - 2026-04-23

### Codex (OpenAI) support lands

- First-class Codex sessions with live plan mode, structured approvals, and token usage parity with Claude
- Codex plans stream into the same Plan Review overlay (approve / request changes) and persist to `.verun/plans/` so reopening the session restores them
- Questions from Codex (`requestUserInput`) now render in the same Ask-a-Question UI Claude uses, with a pick list and optional description, instead of being auto-denied
- Patch, exec, file-change, command-execution, and permission prompts are routed through the same approval UI as Claude (allow / deny)
- Turn diffs render as a collapsible diff block that updates live as Codex edits files
- Interrupts keep the underlying process alive across aborts, so the next send reuses it instead of respawning
- Per-turn token breakdown (input / output / cache-read) now shows on the usage badge instead of reading zero
- Fixes: file-change badges show the correct Add / Update / Delete label; assistant replies no longer double-render at end of turn; aborts no longer leave the session wedged on "busy"; plan mode no longer renders nothing; aborts before the turn has started no longer flip the UI to idle while the real turn keeps running

### GitHub Actions tab

- New Actions tab in the right sidebar shows live Actions runs for the current branch: per-workflow grouping, expandable jobs, queued / running / success / failure / cancelled / skipped status icons, and 10s polling while any run is active
- One-click "Fix in this session" or "Fix in new session" sends the agent a structured failure summary (failing step + annotated errors with file:line:col) and the `gh run view --log-failed` command it can run for full logs
- Re-run and cancel workflows from the UI; the toolbar CI chip now opens the tab instead of a dropdown
- Expanded job logs render as a flat timestamp-prefixed list that auto-scrolls to the first error; the "N err" counter is itself the scroll-to-first-error trigger. Toolbar adds line wrap, copy, and fullscreen

### Light mode polish

- Code editor, diff editor, search panel, rename widget, and hover tooltips now follow the active theme in light mode instead of baking in One Dark colors (active line, gutter, selection, tooltips, syntax highlighting)
- Diff editor's collapsed "X unchanged lines" pill flips with the theme
- Hook textareas (Settings and Add Project), Cmd+P file picker, `>` command palette, and breadcrumb dropdown now match the active theme palette

### Model picker (Cmd+T)

- Cmd+T on a selected task opens a centered picker to start a new session with a chosen agent and model (arrow keys + Enter, type to filter)
- Models within each provider are ordered by most-recently-used across all sessions, capped at 4 with a "Show N more" expander; the active model is pinned to the top with a "Current" badge
- "Fix in new session" in the Actions tab uses the same picker so you pick the model before the fix prompt is sent

### Editor & navigation

- Find References (Shift+F12 / context menu) now opens a VS Code-style peek overlay anchored at the cursor - references grouped by file, keyboard-navigate with Arrow / Home / End / Enter, Escape to close
- Opening a file in a gitignored folder (`node_modules`, `dist`, `.next`, etc.) no longer auto-reveals it in the file tree - auto-open flows (Find References, Go to Definition, tab switching, global search) stay focused on source files; manual reveal still works
- File tree treats symlinked directories as directories so they expand on click (broken symlinks stay non-expandable)

### Terminals in detached windows

- Opening a task in a detached window no longer loses its running terminals: a per-PTY 256KB ring buffer replays scrollback into xterm so TUIs like vim and Claude Code redraw correctly
- Terminal panel open/closed state persists per task, so detached windows inherit the same visibility
- Closing a detached window re-syncs terminals in the main window, so PTYs spawned or closed in the other window reflect correctly

### Sessions & tabs

- `+` menu now surfaces closed sessions under a "Recent" section - click one to restore it as a tab with full transcript replay (#100)
- `+` button sticks to the left edge while the tab bar scrolls horizontally (#100)
- Cmd+Enter while the agent is running (steer) now reliably sends your new message after the abort completes, instead of silently being dropped

### Performance

- Task switching stays responsive across large workspaces: diagnostics and source-control lists are virtualized, chat block rebuilds are cached, and full-list scans in the file tree, tabs, and sidebar are avoided

### Smaller changes

- Hook and start-command inputs autocomplete `$VERUN_*` env vars - typing `$` surfaces `$VERUN_REPO_PATH` and `$VERUN_PORT_0..9` with descriptions
- Import/Export `.verun.json` now lets you pick the location: the main repo or any task's worktree
- Trust level changes apply mid-run: editing the policy during an in-flight turn takes effect on the next tool-approval check
- "Add Project" from the empty TaskPanel now opens the Add Project dialog (hooks + start command) like Sidebar and Cmd+O, instead of jumping straight to New Task
- Notifications: clicking a banner navigates to the source task/session; the Notification Center clears when the app regains focus; dev builds no longer emit notifications (they were appearing as Terminal.app and swallowing click data)
- Fix "No coding agent CLIs found" toast firing at startup on macOS when agents are installed via nvm / homebrew / `~/.local/bin` - PATH reload now completes before agent detection runs

## 0.8.1 — 2026-04-20

### Changes

- Sidebar task switching feels instant: output lines are cached per session after the first load so switching away and back no longer re-fetches and re-parses the full NDJSON transcript; steps now load in parallel with the chat view instead of blocking it; file tree skips the worktree walk when the root is already cached
- Task naming (Haiku) now runs with `--strict-mcp-config` so large MCP server setups don't bloat context and cause failures
- Fix Windows build: gate `libc::kill` (SIGTERM) behind `#[cfg(unix)]` - Windows falls through to SIGKILL

## 0.8.0 — 2026-04-20

- Make Verun feel like home: a new Appearance settings tab with light, dark, and system mode; theme presets plus a fully custom palette (HSV picker for accent, surface, and foreground); bundled UI and code fonts (Inter, JetBrains Mono, Fira Code, Cascadia Code) on top of any system font; independent UI and code font sizes; Compact / Normal / Comfortable density that scales the whole UI; terminal cursor blink; and reduced motion. The default accent is a mode-tuned teal, and text on accent backgrounds auto-flips between black and white based on perceived luminance so primary buttons stay readable on any color you pick.
- Tool policy selector: renamed levels to "Ask every time" / "Auto-approve safe" / "Full auto" with clearer example subtitles; popover gets a section header, check icon on the selected row, and safety-ordered layout; chip label now reads `auto-safe` / `ask` / `full auto` instead of `Normal` / `Supervised` / `Auto`
- Usage popover redesigned: prominent cost header, grouped rate-limit cards (active overage highlighted in red), aligned token grid with split cached-read/cached-write rows, and M/B token formatting past 1M (e.g. `24.7M` instead of `24657.1k`)
- Shared `formatCost` / `formatTokens` helpers extracted to `src/lib/format.ts` and reused across `ChatView` + `MessageInput`
- Fix new session opening twice in the source window: `createSession` now dedups against the cross-window `session-created` broadcast (regression from #143)
- Branch names replaced from animal-based to programming-humor themed; stack detection merges noun pools for Rust, Go, Python, JS/TS, and Java (monorepo-aware)
- Fix archive/delete killing running sessions on other tasks - the kill loop now scopes to session ids belonging to the target task instead of iterating every active process (#169)
- Plan/Think/Fast toggles and plan-review banner now scoped per session instead of per task — entering plan mode in one session no longer leaks into siblings (#155)
- Plan/Think/Fast toggles no longer disabled while the agent is running, so mode changes can take effect on queued steps and steers
- Composer model selector no longer disabled while the agent is running; the new selection applies to subsequent sends (manual, armed auto-send, or queued step)
- Next Steps: click a step to edit inline (textarea + per-step mode toggles + model selector); removed the separate pencil icon and the edit-via-composer round-trip
- Next Steps: armed state shown as an accent left-border; fire/arm/delete actions revealed on row hover to reduce visual noise
- Next Steps: arm toggle now uses action-button semantics — armed step shows Pause (click to pause), disarmed shows Play (click to play)
- Next Steps: fire button sits as the leftmost icon of the right-hand hover cluster (no longer prefixing the message) and is revealed only on hover
- Next Steps: armed indicator is now an inset box-shadow instead of a left border, so armed rows keep the same horizontal alignment as disarmed ones
- Next Steps: row contents vertically centered in view mode; buttons in edit mode no longer blur-save the textarea (WebKit fix)
- ModelSelector: added `fixedPosition` option so the popover escapes overflow-clipping containers (used by inline step editing)
- Composer: when the agent is running, the Enter button now uses a `ListPlus` icon to match its actual behaviour (add next step) instead of the send arrow
- Next Steps: first idle step hides the arm/play button (redundant with the send button) and keeps its icons visible without hover; arm button no longer uses accent colour in the armed state
- Next Steps: remove button uses an `X` icon instead of a trash bin, reflecting "dismiss from queue" semantics rather than permanent delete
- Next Steps: "Next Steps" header sticks to the top of the list when scrolling so it remains visible as additional steps scroll past
- Opening the New Task dialog after adding a project now works from every entry point (empty-state button no longer skips it)
- Sidebar task tiles show unread/attention state as a pulsing left-edge strip (amber for attention, blue for unread) instead of a trailing dot
- Cmd+1…9 now focuses the existing window when the target task is already open in a separate window (matching sidebar click behavior); sidebar tiles display the shortcut, which swaps to the archive button on hover (#142)
- Detached task windows now hydrate the projects + agents stores on mount, so the new-session menu lists installed agents and the Start button picks up the project's start command (#166)
- Archiving a task closes its detached window instantly: the sidebar updates optimistically, `task-removed` fires before the destroy hook runs, and the destroy hook + last-commit-message capture finish in the background (#138)
- `open_task_window` now unminimizes and shows the window before focusing, so Cmd+1…9 (and sidebar clicks) reliably bring detached windows forward on macOS even when minimized (#142)
- Cross-window task state stays in sync: new sessions and closed sessions started in one window now broadcast `session-created` / `session-removed` so other windows update without a reload, plus a visibility-change backstop refreshes sessions for every loaded task (#143)
- Fix newly created task occasionally disappearing from sidebar after setup - the `task-created` event now carries the source window label so the originating window skips its own reload, avoiding a race with the async DB write queue (#135)
- Graceful shutdown for aborted claude sessions: close stdin, wait 5s, SIGTERM, wait 5s, then SIGKILL - prevents losing the last assistant message on `--resume` when the CLI is mid-write of its session JSONL
- Strip `CLAUDECODE` from the spawned CLI's env and set `CLAUDE_CODE_ENTRYPOINT=verun` so nested-detection and telemetry are correct
- Stream parser skips non-JSON stdout lines (e.g. `[SandboxDebug]`) instead of surfacing them as raw output
- Stream loop now parses each NDJSON line once instead of up to three times
- New `interrupt_session` IPC: cancel the current turn over stdin without killing the process
- New `get_session_context_usage` IPC: ask the running CLI for current context-window usage
- Claude sessions now reuse a single persistent CLI process across all turns in a session (matches claude-agent-sdk-python): eliminates the 2-3s CLI boot cost on every message and fixes the armed-step race where a queued send would collide with the dying CLI's final JSONL write
- Fix loading indicator sticking on after turn end: persistent-agent stream loop now emits `session-status: idle` from `turn_end` (the monitor's post-exit idle emission never fires for processes that stay alive across turns)
- Abort on Claude sessions is now a single `control_request interrupt` write to stdin - the process stays alive for the next message, so there's no graceful-shutdown delay and no "Stopping..." spinner
- New `prewarm_session` IPC + `TaskPanel` hook: opening a Claude session spawns the CLI in the background so the first message is instant. No-op for non-persistent agents (Codex, Gemini, Cursor, OpenCode)
- `close_session` / `clear_session` / app-quit now shut down any live persistent CLI before DB writes or exit, so switching tasks or quitting doesn't leak orphan processes
- New `Agent` trait methods (`persists_across_turns`, `abort_strategy`, `encode_stream_user_message`, `encode_stream_interrupt`): call sites stay agent-agnostic, any future agent opts into persistent sessions by flipping one flag
- Plan viewer "Request changes..." input now forwards the typed feedback as the tool-deny message so Claude sees it as the refusal reason and continues the same turn; the plan UI dismisses immediately instead of sticking around waiting for a second message
- Fix persistent-session mode/model race: fast-path `set_permission_mode` / `set_model` now waits for the CLI's `control_response` ACK before writing the user message, so plan mode (and model switches) take effect before Claude reads the prompt - previously the CLI could process the message in the old mode
- Composer stays visible alongside the persisted "Plan ready" banner, and is dismissed automatically when the user sends a fresh message via the main composer - previously a stale plan file from a prior session could hide the composer and block follow-ups
- Fix API/auth errors on Claude sessions rendering as plain text: persistent-agent `turn_end` now propagates the provider error through `session-status`, restoring the red inline banner with Retry / Retry in new session
- Provider errors (auth, overload, prompt-too-long) now render as a single persistent block inside the transcript instead of duplicating across an assistant bubble + system bubble + bottom banner. The block stays visible across follow-up turns, carries Retry / Retry in new session, and exposes the raw CLI JSON behind a "Show details" toggle (copyable)
- Workspace file search (Cmd+Shift+F): new right-panel "Search" tab that searches file contents across the active task's worktree - embedded ripgrep (grep-regex + grep-searcher) with parallel walk, 150ms debounce, per-keystroke cancellation, batched streaming results, case/whole-word/regex toggles, and include/exclude globs; respects `.gitignore` and caps at 1000 matches / 500 files
- Workspace search: Cmd+Shift+F seeds the query from the current editor selection (first line, trimmed) and auto-runs the search
- Workspace search: opening a markdown or SVG result now lands in edit mode so the matched line is visible immediately
- Right panel tabs redesigned as icon-only buttons (Files / Search / Source Control) matching Cursor / VS Code
- Discover Claude skills by reading `SKILL.md` frontmatter from `~/.claude/skills/`, `~/.claude/plugins/cache/**/skills/`, and the project's `.claude/skills/` directly, instead of scraping `claude skills list` output. Fixes empty `/` palette after the CLI changed its human-readable bullet format, and surfaces project-scoped skills when a project root is supplied
- Also scan `.claude/commands/*.md` (project, global, and plugin) so user-authored slash commands like `bump-version` appear in the `/` palette
- Pushed skill discovery onto the `Agent` trait; each agent (Claude, Codex, Gemini, Cursor, OpenCode) owns its own `discover_skills` impl (default empty). `list_agent_skills` IPC now takes `agentKind` + `scanRoot`, so the `/` palette shows the correct set per session's agent
- Two-tier skill cache on the frontend: coarse `(agent, projectRoot)` for instant palette open, background refresh keyed by `(taskId, agent)` when the composer prime fires, so the palette always reflects the task's actual worktree without showing a spinner

## 0.7.3 — 2026-04-17

- Creating a new session now focuses it even when a file tab is open
- Codex: don't persist `thread_id` until the first turn completes, so cancelling a fresh session before it replies doesn't break the next message with "no rollout found"
- Parse Codex `file_change` and `file_read` events as tool blocks

## 0.7.2 — 2026-04-17

### Changes

- Move db init into async spawn to prevent startup crash on macOS
- Chat search position no longer jumps to last match when new agent messages arrive
- File browser now shows .env and other gitignored files
- Quick open now boosts project-scoped recent files, including ignored files like `.env` when recently opened, without indexing build output or `node_modules`
- Store `last_pushed_sha` on tasks (migration 18) so unpushed commit count no longer depends on the remote tracking branch existing - fixes Archive button showing as Push after merging a PR with deleted remote branch

## 0.7.1 — 2026-04-17

- Claude Opus 4.7 model option with minimum CLI version gate (v2.1.111+); shows update dialog on older versions
- Agent detection now exposes CLI version to frontend via `cliVersion` field
- Reduce session startup delay: parallelize pre-spawn DB queries, fix DB pool race condition at app launch, defer title generation so the main session gets a 3s head start, show "Initializing session..." during Claude CLI init, move PATH capture to a background thread

## 0.7.0 - 2026-04-15

### Changes

- Session input textarea now shrinks back to default height after sending a message
- Persist last open session per task across navigation and restarts via localStorage

- Gemini CLI agent: `gemini --output-format stream-json --yolo`, plan mode, model selection, resume, attachments; stream parser handles `message`, `tool_use`, `tool_result`, and `result` event types
- New session menu agent order matches new task dropdown (default agent first, then alphabetical); accepts `defaultAgent` prop from TaskPanel
- Provider error messages shown inline in chat with Retry / Retry in new session buttons; retries preserve model, plan/thinking/fast modes
- Worktree path shown after task name in header - click to copy to clipboard with info toast

- Model search bar in ModelSelector and NewSessionMenu submenus for agents with >10 models - filters by label/id, auto-focuses, clears on close

- Per-session model selection: model is now stored on the session (not the task), `updateSessionModel` IPC command added, `/model` command and model selector both update the session's model
- Model selector layout: description rendered below model name, scrollable dropdown with max-height, wider overlay
- Claude model list updated to full IDs matching Claude Code: `claude-opus-4-6`, `claude-sonnet-4-6`, `claude-haiku-4-5`
- Codex model list updated to match Codex CLI: `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.3-codex`, `gpt-5.3-codex-spark`, `gpt-5.2-codex`, `gpt-5.2`
- Cursor static fallback model list corrected: added `auto`, removed fabricated model IDs
- OpenCode model list no longer shows provider name as description hint

- Fix setup script opening a terminal in the wrong task when the user navigates away before the hook starts - terminal panel now only auto-shows if the task is still selected
- Fix clicking a notification not selecting the source task - visibility change was clearing the nav map before the click handler could consume it
- Fix step edit highlight persisting when switching tasks - clear editing state on session change
- Fix clicking arrow button while editing a step adding a duplicate instead of saving the edit - edit controls now render regardless of session running state
- Fix primary git action icon not updating when switching tasks - use Dynamic component for reactive icon rendering
- Show provider errors inline in chat with the actual error message and Retry / Retry in new session buttons - error message is extracted from the Claude CLI result event and propagated through SessionStatusEvent
- Fix single-line text selection invisible in code editor - active line highlight now suppresses when text is selected so drawSelection's selection layer is visible
- Rewrote bash policy engine to use AST-based shell parsing (yash-syntax) instead of substring matching - handles compound commands, subshells, combined flags, and wrapper programs (env, sudo, bash -c)
- Normal mode now blocks destructive git ops: branch delete, worktree remove/prune, stash drop/clear, tag delete, remote remove, reflog expire, gc --prune, filter-branch, update-ref -d, push --force-with-lease
- Normal mode now blocks gh repo/release delete and detects dangerous commands inside shell re-invocations
- `git worktree prune/remove` and `rm` targeting `.verun` directories are now hard-blocked regardless of trust level - Verun manages worktree lifecycle, not Claude
- Policy engine now strips `git -C <path>` flags to detect cross-repo worktree attacks
- Fix archiving a task from the GitActions replacement button not closing the task panel - deselection now happens inside `archiveTask` so all callers get it
- Fix slow pasting of long text in session composer - disable spellcheck/autocorrect overhead, use Range API for large pastes (>10KB) while keeping `execCommand` + native undo for normal-sized pastes
- Fix slow pasting of long text in shell terminals - use `term.paste()` for bracketed paste support and rAF-batch `pty-output` writes to prevent render storms
- Cmd+F / Ctrl+F search in shell terminals - highlights matches, Enter/Shift+Enter to navigate, Escape to dismiss
- Demo mode: set `VITE_DEMO_MODE=true` to populate the app with dummy projects, tasks, sessions, and a realistic chat conversation for screenshots
- Fix message role corruption when switching between tasks - clear stale output data before reloading and use reactive Switch/Match for block type rendering so reconcile merges can't produce wrong role display
- Fix "delete branch with merge" failing because `gh pr merge --delete-branch` tries to checkout main, which conflicts with the main worktree - now deletes the remote branch separately after merge
- New session "+" button opens a cascading menu: pick an agent, then optionally pick a model from its submenu — session stores `agent_type` and `model` (migration 15), overriding the task's default when set; `send_message` prefers session-level agent type over task-level
- Dynamic per-agent model lists: Cursor uses `agent --list-models`, OpenCode uses `opencode models`, fetched at agent detection time and cached; model selector shows the session's agent models when the session has a per-session agent override
- Multi-agent foundation: new `AgentKind` enum (Claude, Codex, Cursor) with CLI abstraction, `agent_type` column on tasks (migration 13), agent-aware session spawning, `check_agent` and `list_available_agents` IPC commands, per-agent icons and display names in the UI, and capability flags (streaming, resume, plan mode, model selection, effort, skills, attachments, fork) so the frontend can adapt to each agent's feature set
- OpenCode agent backend: `opencode run --format json` with plan mode (`--agent plan`), model selection (`--model provider/model`), and session resume (`--session <id>`)
- Agent picker dropdown in New Task dialog: shows all detected agents with install hints for non-installed ones, sorted by project default first; persists per-project default agent in DB (migration 14)
- Agent type moved from tasks to sessions - each session owns its agent, tasks are agent-agnostic (migration 16 backfills existing sessions from their task's agent type, defaulting to Claude)
- Pre-parsed output items (`verun_items`) persisted in Rust so frontend reload skips agent-specific re-parsing
- Fix forked sessions missing `agent_type` and `model` columns in DB insert
- Cursor word-by-word streaming via `--stream-partial-output` flag
- Cursor tool calls (`tool_call` events) and thinking deltas now displayed in chat
- Token usage extraction for all providers: Cursor (camelCase `usage` in `result`), OpenCode (`part.tokens` + `part.cost` in `step_finish`), Codex (`usage` in `turn.completed`)
- OpenCode event parsing: `text`, `tool_use`, `step_start`/`step_finish` events with session ID capture for resume
- Removed all agent-specific NDJSON parsing from frontend - Rust `verun_items` is the single source of truth
- Cache token tracking (read/write) for all providers that report it: Claude, Cursor, Codex, OpenCode - shown inline in turn tooltips and session usage popover
- OpenCode now shows `tokens.total` (cumulative context) instead of the fixed-overhead `input` field
- Decoupled agent abstractions: `extract_resume_id` on Agent trait replaces hardcoded 3-way branch in stream.rs, snapshot/fork JSONL ops gated on `uses_claude_jsonl()`, fork preserves parent session's agent type instead of hardcoding Claude
- Renamed `claude_session_id` to `resume_session_id` across DB (migration 17), Rust, and TypeScript
- Renamed `ClaudeSkill`/`list_claude_skills` to `AgentSkill`/`list_agent_skills`, removed dead `check_claude` command
- Centralized agent icons into `src/lib/agents.ts`, removing duplicate icon maps from 4 components
- "Question from Claude" label now shows the session's actual agent name
- Plan/Think/Fast toggles hidden when the session's agent doesn't support those capabilities
- `checkCli` on startup checks all agents, not just Claude

## 0.6.0 — 2026-04-14

- Plan approval prompt no longer appears falsely when navigating back to a task with plan mode toggled on but no plan generated
- CMD+P now correctly focuses an already-open file tab even when the session view is active
- Git action messages (rebase, PR creation) now use the project's configured base branch instead of letting Claude default to main
- Git actions show "Archive" as the primary action when a PR is merged, replacing the empty button area
- Scroll-to-bottom button appears in the bottom-right corner of the session when scrolled up
- Hide copy and fork buttons on the currently streaming assistant message - completed turns still show their buttons
- Fix messages rendering with the wrong role (user as agent, agent as user) when switching between sessions/tasks with similar output lengths - ChatView block rebuild now tracks session ID, not just item count
- Plan review overlay now stays within the session pane instead of overflowing behind the sidebar and right panel
- Clicking a project header no longer collapses other empty projects — removed stale "selected project" gating that hid the "+ New task" hint on non-selected empty projects
- Clicking a macOS notification now navigates directly to the relevant task and session - migrated from `mac-notification-sys` to `tauri-plugin-notifications` (Choochmeque), which uses `UNUserNotificationCenter` via Swift FFI for native click callbacks via `onNotificationClicked`; JS-side Map tracks notification IDs to task/session pairs for navigation on click; session selection uses a `pendingSessionNav` signal consumed after session loading completes, preventing a race where the effect defaulted to the first session
- Notification permission toast "Enable" button now properly persists the enabled preference and guards `onDismiss` from racing with the enable callback
- Task and session unread indicators now only appear when a session finishes (status → idle/error), not after every streamed chunk or tool call
- Update notification converted from a top bar to a dismissible bottom-right toast; dismissing during a download hides the toast without cancelling the download, and the restart prompt re-appears automatically once the download completes
- Normal trust level now auto-allows non-destructive `git push` — only `git push --force`, `-f`, and `--delete` still require approval
- Fork a session from a past assistant message: hover any assistant reply to fork in this task (rewinds the chat, keeps current code), or fork to a new task with the worktree restored to the code as it was at that message (true counterfactual) or seeded from the parent's current code
- Per-turn worktree snapshots taken at every assistant turn end via git plumbing (commit-tree against a temporary index), anchored under `refs/verun/snapshots/` so they survive `git gc`
- Replaced vtsls with tsgo (`@typescript/native-preview`) as the bundled language server. Per-task LSP RSS drops from ~3 GB to ~70-300 MB on a real monorepo. Source-file diagnostics now flow through a pull→push translation shim in `src/lib/lsp.ts` because tsgo only supports `textDocument/diagnostic` (pull) for source files; the Problems panel store gets a parallel input channel for the synthesized notifications.
- Project-wide Problems panel population via debounced `tsgo --noEmit` shellout. New `tsgo_check` Rust module walks every `tsconfig.json` in the worktree (skipping `node_modules`, hidden dirs, and build output like `dist`/`.next`/`.turbo`), spawns `tsgo --noEmit --pretty false -p <config>` against each with concurrency bounded to 4, and aggregates the deduped results into a single Tauri event. Triggered once on LSP start and re-fired 3s after `file-tree-changed` events on `.ts/.tsx/.js/.jsx` files. Files currently open in an editor stay owned by the LSP shim — the project-wide check skips them so it can't overwrite a more responsive in-flight result. Known limitation: tsgo does not yet support tsserver language-service plugins, so projects using Next.js's `"plugins": [{"name": "next"}]` (or Apollo, styled-components, etc.) will see spurious errors for types those plugins synthesize in-memory. Running `pnpm build` once materializes Next.js's `.next/types/` files and resolves most of its false positives until tsgo ships plugin support.
- Dev builds now use a separate bundle identifier (`com.softwaresavants.verun.dev`) and product name ("Verun Dev"), so dev and released apps have isolated SQLite databases and app data dirs — no more "migration N was previously applied but is missing" panics when running a released build after a newer dev session. Run dev with `pnpm tauri dev --config src-tauri/tauri.dev.conf.json` (or `make dev`).
- Diffs now open exclusively as full-size tabs in the main editor panel — clicking a file in the Changes pane opens a side-by-side diff (backed by `@codemirror/merge`) with syntax highlighting, search, and folding, instead of expanding an inline diff in the sidebar. Double-click pins the tab. Works for both working-tree changes and files inside any branch commit; toggleable inline view; tabs persist across reloads. The old inline diff renderer (custom hunk view, expand-context buttons, word-wrap and hide-whitespace toggles) has been removed.

## 0.5.0 — 2026-04-13

### Changes

- Add project dialog now always applies the user's edits to hooks, fixing a bug where clearing pre-populated fields from .verun.json had no effect
- Auto-detect section and "Or configure manually" label are hidden when .verun.json already provides hooks
- Persist `claude_session_id` eagerly from the `system.init` event at stream start instead of only after process exit - prevents session context loss on crashes, aborts, or abnormal exits
- Markdown images now render in chat, plan review, file preview, and file mention popups - local image paths are resolved to Tauri asset:// URLs via `convertFileSrc`
- File links in markdown are now clickable - relative paths open in Verun's file viewer instead of the browser, especially useful in plan review where links were previously inert

## 0.4.4 — 2026-04-12

### Changes

- Right-clicking a text selection in the editor now preserves the selection if the click lands inside it, so "Copy" from the context menu works instead of collapsing the cursor
- Editor context menu actions (Cut/Copy/Paste/Select All) now refocus the editor after dismissal so the selection stays visually active and keyboard shortcuts keep working
- File tree "Copy Absolute Path" now reads the worktree path synchronously from the store, fixing a silent clipboard failure caused by losing user-activation across an await
- Update banner now reflects checking / up-to-date / error states so "Check for Updates…" gives visible feedback instead of silently doing nothing when already on the latest version
- User message image attachments now render as small thumbnails above the chat bubble instead of inside it
- Click any image attachment thumbnail (in chat history or in the composer preview row) to open it full-screen, with one-click Copy to clipboard and Download to disk
- Image attachments are kept as raw `Uint8Array` bytes in the frontend (rendered through blob URLs instead of base64 `data:` URLs); the new copy and save commands use Tauri's raw-binary IPC instead of shipping a base64 string
- File editor background now matches the session chat background (`--surface-0`), and the surface palette is exposed as CSS variables so a future light theme can swap them at runtime without rebuilding
- Right pane (Changes/Files) background now matches the left sidebar (`--surface-1`) instead of blending into the editor
- Task top bar redesigned: smaller title, editor button collapsed to an icon-only control with a picker caret, git actions promoted from inside the Changes pane so they're always reachable, and the terminal toggle now uses an actual terminal icon with an active-state tint
- Top-bar controls share a `toolbar-btn` / `toolbar-chrome` UnoCSS shortcut and use a 1px `white/8` ring instead of borders, so future controls plug into the same chrome
- Tab bar redesigned: pill-shaped session/file tabs replaced with flat slabs that share a baseline with the editor panel, plus button collapsed to an icon and pinned to the start of the row, "+ New" label removed, scrollbar hidden, and the active tab gets a rounded `surface-0` body framed by an inset `white/8` outline that breaks into the editor panel below
- Editor/chat panel below the tab bar now has its own rounded `surface-0` chrome with `white/8` borders on three sides, framing the active tab as a continuous "tab pane"
- Session tabs render the official Claude mark from simple-icons (`#D97757`); unread non-running sessions get a slow accent pulse instead of a dot
- Breadcrumb bar in the file viewer no longer paints its own grey background — it now sits on the editor's `surface-0`
- Left sidebar redesigned: redundant "PROJECTS" header removed, project rows turned into uppercase section labels with a per-project colored chip (deterministic 18-color palette hashed from project id), task tiles got a single inset accent strip on selection (replacing the previous border + tinted bg + radius hacks), the archive button absolute-positioned so the title row uses the full width, and the footer collapsed from two rows of icon+label into a compact icon-only strip
- Hover transitions stripped from dense list elements (tabs, sidebar rows, file tree) — feedback is now instant instead of fading over 150ms
- Shared `ContextMenu` component (and `ContextMenuItem` type) replaces five hand-rolled context menu blocks across Sidebar, TaskPanel (file tabs), CodeEditor, FileTree, and ProblemsPanel; supports `icon`, `shortcut`, `danger`, `disabled`, and `separator` items, all sharing the new `surface-2` + `white/8` ring chrome
- Problems pane redesigned: lucide severity icons (`XCircle`/`AlertTriangle`/`Info`) replace ASCII chars, error/warning counts in file headers are now color-tinted, hover surfaces unified to `surface-2`, severity icons aligned with the file icon column, and the context menu uses the shared component
- File tree: active (currently-open) file gets the same inset accent strip as the selected sidebar task, selected and active rows share `surface-2` instead of stacking two different greys, folder icons toned down from accent green to `text-text-dim`, and the indent step tightened from 16px to 12px
- Top-bar git divider/section now hides when there's nothing to ship (no PR, no commits, no dirty files) — no more orphaned divider pair
- Top-bar control gap bumped from `gap-1` to `gap-2` so the editor / Start / Terminal cluster has breathing room
- Changes pane redesigned: header rows merged into a single h-9 strip with stats on the left and view toggles on the right, borders unified to `white/8`, open file row now uses `surface-2` plus an inset accent strip (matching the file tree's open file and the sidebar's selected task), selected commit and "Uncommitted changes" tile use the same accent-strip pattern instead of the heavy `bg-accent-muted`, file rows now follow VS Code's source-control style (file type icon on the left, status letter `M`/`A`/`D`/`R`/`U` on the right with the status color, no font-mono path), `transition-colors` removed from rows, and the uncommitted-changes circle no longer flashes amber
- Shell PATH capture upgraded from `-lc` to `-lic` so `.zshrc` (where nvm/fnm/asdf/mise live) is sourced — claude, the language server, git, and gh now see the user's nvm-default node version instead of an outdated system one
- New `env_path` module with a background watcher that reloads PATH when the integrated terminal goes idle after a user-committed command (tmux-style: tracks the last PTY output byte and waits for 500ms of silence after a `\n`/`\r` from the user). Window focus also triggers a debounced reload (≥30s) to catch installs done in an external terminal. Both auto-paths funnel through the same `reload_env_path` IPC command, so a manual escape hatch is one wire away

## 0.4.3 — 2026-04-12

### Changes

- Right sidepane (Changes/Files) now defaults to a narrower width and is drag-resizable like the left sidebar, with width persisted across launches
- Merged editor hover into a single tooltip — diagnostic message on top, type info below — instead of stacking the LSP type popup on top of the error popup
- "Ask agent to fix" button in the diagnostic hover — prefills the message input with a templated request referencing the current file, switches to the session tab, and focuses the input; sending is left manual
- LSP server start failures, `window/showMessage` errors, and unexpected vtsls process exits now surface as 10s dismissible toasts instead of being silent
- Reload open file tabs from disk when Verun regains focus; toast for dirty tabs that diverged externally, and prompt to overwrite or discard at save time
- Instant hover feedback on list rows and tiles — removed the 150ms fade
- Escape key closes any open context menu, dropdown, or popover
- Fix CMD+Number task selection order to match the sidebar when multiple projects are open (iterate projects then tasks within each, instead of flat insertion order)
- Draft message, attachments, mode switches (plan/thinking/fast), and last selected task now persist across app restarts
- Switched bundled LSP from typescript-language-server to vtsls for project-wide diagnostics support
- Problems panel — collapsible section at the bottom of the Changes/Files pane showing project-wide TypeScript diagnostics via `enableProjectDiagnostics`, grouped by file with resizable height
- Click any problem to jump to the exact line and column in the editor
- Command palette (CMD+Shift+P) with restart TypeScript server, open settings, open archived, and start dev server
- File tree and open file tabs highlight red for files with errors, yellow for warnings
- Folders in the file tree highlight when any descendant file has errors
- Find in session (Cmd+F) — search through chat messages with match highlighting and navigation
- Fix project-wide diagnostics not loading — transport-level handling of vtsls `workspace/configuration` requests so `enableProjectDiagnostics` takes effect during initialization, not after
- Fix diagnostics batch crash when first problems arrive for a task
- Problems panel skips gitignored files — uses `git check-ignore` to respect `.gitignore`, `.git/info/exclude`, and global ignore patterns
- @mentioned files render as inline badges in the input and sent messages — hover to preview with syntax highlighting, click to open in the editor
- Media viewer — images, video, and audio files open natively from the file tree with proper rendering instead of failing as binary
- Markdown preview — `.md` files render as styled WYSIWYG with a preview/edit toggle to switch between rendered output and the code editor
- SVG viewer — `.svg` files render visually with a preview/edit toggle for the XML source
- Hover previews on @mentioned files now support media (images, video, audio), rendered markdown, and SVG visual previews
- Cursor position, selection, and scroll position are preserved when switching between file tabs
- Undo/redo history persists across tab switches — Cmd+Z works on the full edit history after switching back
- Breadcrumb path bar at the top of the editor — click any segment to see sibling files/folders and jump to them
- Open tabs, active file, and MRU stack persist to localStorage per task — survives app restart
- Editor auto-focuses when switching tabs so the cursor is visible and keyboard input works immediately
- Fix closing a dirty tab without saving showing stale edits when reopened
- Multi-window support — pop out any task into its own window via double-click, right-click "Open in New Window", or Cmd+Shift+N to create a new task in a dedicated window (setup hooks in task windows coming later)

## 0.4.2 — 2026-04-11

### Changes

- Clean DMG installer — removed stray .VolumeIcon.icns file, resized window for better icon centering
- Setup hooks now stream live output into an xterm.js terminal tab instead of showing a blind spinner — see exactly what your hook is doing as it runs
- Hook terminal tabs appear first in the terminal panel with status indicators (spinner while running, green check on success, red alert on failure)
- Stop a running setup hook mid-execution with the new Stop button in the setup banner
- Re-run failed or completed setup hooks from the banner or terminal tab
- Manual hook execution via new run_hook/stop_hook IPC commands for both setup and destroy hooks
- PTY exit events now include the process exit code for richer status reporting
- Start/Stop button in the task header to run the start command in a read-only "Dev Server" terminal tab (always first tab)
- Start command terminals detect when the process exits (Ctrl+C, crash) and transition to stopped state — input is blocked after exit
- Auto-start toggle in project settings and add-project dialog (off by default) — when enabled, the start command runs automatically for new tasks
- Adding a project via manual config now auto-opens the new task dialog so you can start working immediately
- Fix deleting a project not clearing the selected task/session when the open task belonged to that project
- Rename tasks from the right-click context menu
- Auto-name tasks on every new message while the name is still blank, not just the first message
- Add project dialog pre-populates hook fields from .verun.json when one exists in the repo

## 0.4.1 — 2026-04-11

### Changes

- Static release filenames — download URLs no longer change between versions
- Cmd+hover underline in code editor — holding Cmd while hovering over a symbol shows a VS Code-style underline and pointer cursor, signaling it's clickable for go-to-definition

## 0.4.0 — 2026-04-10

### Changes

- Auto-update — checks for updates on launch, shows a non-intrusive banner with download progress and one-click restart; also available via Verun > Check for Updates menu item; CI pipeline now generates signed updater artifacts and latest.json for all platforms
- Steps — plan follow-up messages in a step list above the input. Enter adds a paused step while Claude is working, Shift+Enter adds an armed step (auto-sends on idle). Cmd+Enter fires the next step when idle or redirects when running. Steps persist across sessions and app restarts. Drag to reorder, click to arm/disarm.
- Unread indicator on session tabs — accent dot appears when a non-selected session receives new output, cleared on selection
- Fix merge PR showing error toast when main branch is checked out in another worktree
- Archive tasks instead of deleting — stops sessions and closes terminals but keeps the worktree, branch, and DB records; archived tasks live on a separate Archived page accessible from the sidebar footer; spinner shows on the task row while archiving is in progress; CMD+number only counts active tasks
- Per-language file icons — TypeScript, JavaScript, React, Rust, Python, Go, Java, Ruby, PHP, C/C++, Swift, Kotlin, C#, Lua, Shell, HTML, CSS, Sass, Vue, Svelte, JSON, TOML, YAML, Markdown, and more — with official brand colors, shown in file tree, tabs, quick open, and file mentions
- Context menus on file tree and file tabs now work — clicks were being swallowed by Solid's event delegation before the handler could fire
- Tab bar auto-scrolls to the active file tab when opening a file
- Reveal file in tree — opening a file expands its parent directories, scrolls the file tree to it, and briefly highlights the row
- Base branch selector moved from sidebar context menu to project settings page for discoverability
- LSP always installed — moved language server install to postinstall hook so it runs on every `pnpm install` (local and CI), not just during production builds
- Token and cost usage display — per-turn cost + tokens shown next to duration on assistant messages, cumulative session cost in tab pills, and usage chip in the input toolbar with popover showing session stats and subscription reset timer
- Autodetect prompt rewritten — covers .env.example fallback, destroy hook for env file preservation, orchestrator passthrough config, inter-service URL rewriting, and explicit all-service port mapping
- OS notifications — macOS desktop notifications when tasks complete, fail, or need approval; suppressed when the task is already in view; toggle in Settings
- Unread / attention-required indicators on sidebar tasks — amber pulsing dot when a tool approval is pending, accent dot when new output arrives on a background task; cleared on task selection
- Non-blocking setup hooks — worktree creation returns instantly, setup hook runs in background so the chat UI appears immediately
- Message queuing during setup — type and send your first prompt while the hook runs, it auto-sends on completion
- Setup progress banner — slim inline indicator replaces the old full-screen spinner, with error state on failure
- Quick Open (CMD+P) — fuzzy file finder for jumping to files in the worktree, virtualized for large repos
- LSP integration — bundled typescript-language-server for autocomplete, diagnostics, hover, go-to-definition (F12 / CMD+Click), find references (Shift+F12), rename (F2), and format (Shift+Alt+F)
- LSP auto-restart — language server restarts when node_modules changes (e.g. after pnpm install)
- VS Code-style search panel — floating top-right widget with toggle buttons (Aa/W/.*), match counter, expand/collapse replace row
- File tree viewer — gitignore-aware directory browser with lazy loading, virtualized rendering, filesystem watching, and context menus
- Code editor — CodeMirror 6 with One Dark syntax highlighting, code folding, 15+ language modes, context menu with LSP actions
- Right panel tabs — Changes and Files tabs in the collapsible right panel
- Unified tab bar — sessions and editor file tabs share one tab bar in the main area; clicking a session shows chat, clicking a file shows the editor
- Per-task editor tabs — each task has its own set of open files; switching tasks preserves editor state
- Preview tabs — single-click opens a transient tab (italic) that gets replaced; double-click, editing, or saving pins it
- MRU tab switching — Ctrl+Tab goes to the last used tab, not the next in order
- Editor content caching — switching between tabs is instant with no loading flicker
- Editor tab management — open/close/reopen tabs, unsaved changes confirmation, tab context menu (Close, Close Others, Close All, Copy Path), CMD+W close, CMD+Shift+T reopen
- File tree context menu — open, copy path, reveal in Finder, refresh, collapse/expand
- CMD+E to toggle between Changes and Files panel
- Fix `.verun` folder location — worktrees now created inside the project directory, not the parent
- Project lifecycle hooks — setup hook runs after worktree creation, destroy hook before deletion, start command auto-runs in terminal
- Per-task port allocation — 10 unique ports (VERUN_PORT_0–9) and VERUN_REPO_PATH injected into all processes
- Auto-detect with Claude — analyzes project structure, detects env files, monorepo ports, and generates hooks
- `.verun.json` config file — shareable project config for hooks, auto-loaded when adding a project
- Settings page redesign — sidebar nav with General + per-project sections for hook configuration
- Project creation dialog — configure hooks on add, with auto-detect option
- Import/Export buttons — sync hooks between DB and `.verun.json` for team sharing
- Auto-expanding code textareas for hook editors with shell-like styling
- Keyboard shortcuts in settings — CMD+S to save, CMD+Enter in fields, CMD+Number to switch sections
- Hooks auto-applied from `.verun.json` when Claude session completes
- Fix Option+Arrow producing garbled characters instead of word navigation in terminal
- Turn duration — shows how long each turn took next to the copy button on hover

## 0.3.0 — 2026-04-08

### Changes

- Fix scroll jump when interrupting a turn
- Resolve user's login shell PATH at startup so bundled .app can find claude, git, etc.
- Cross-platform support for Windows, Linux, and macOS
- Platform-specific tauri config with macOS overlay titlebar override
- Keyboard shortcuts use Ctrl on Windows/Linux, Cmd on macOS
- Platform-adaptive clipboard, file manager, and shell commands
- Cross-platform terminal fonts and xterm options
- Conditional drag regions for macOS overlay titlebar
- Fix window drag using data-tauri-drag-region attribute
- Fix double-click maximize bouncing
- Multi-platform release builds: macOS ARM/Intel DMG, Windows .exe, Linux AppImage

## 0.2.1 — 2026-04-08

### Changes

- macOS code signing and notarization for GitHub releases

## 0.2.0 — 2026-04-08

### Changes

- Integrated terminal with PTY backend and per-task shell sessions
- Branch commits panel — view and diff individual commits
- Git actions overhaul with PR caching and commit count awareness
- Thinking and fast mode toggles, per-task input state
- Model selection scoped per task instead of per session
- Fix release workflow changelog extraction

## 0.1.1 — 2026-04-08

### Changes

- Automated GitHub release workflow — builds macOS ARM on push when VERSION changes
- `/bump-version` command to update version across all project files
- Settings: configurable defaults for word wrap and hide whitespace in diffs
- Sticky file headers when scrolling through expanded diffs
- Smart git action buttons — hide Push, Create PR, Merge PR, Review based on actual state
- Filter out directories from file changes list
- Conflict resolution uses rebase instead of merge

## 0.1.0 — 2026-04-07

Initial release of Verun — parallel Claude Code session orchestrator for macOS.

### Core
- Project management with git repo integration
- Task system with isolated git worktrees and auto-generated branch names
- Resumable Claude Code CLI sessions with multiple sessions per task
- Real-time streaming output with stdout/stderr buffering

### Chat & AI
- Full chat UI with Claude Agent SDK streaming
- Model selection (Opus, Sonnet, Haiku) per session or global
- Slash command support forwarded to Claude CLI
- Plan mode for reviewing and approving implementation plans
- Tool approval system with configurable trust levels (Normal, Supervised, Full Auto)
- Interactive question handling (AskUserQuestion)
- Thinking block display with collapsible sections

### Code Changes
- Git status with inline unified diffs and syntax highlighting
- Expandable diff context (load above/below)
- Word wrap and hide-whitespace toggles with configurable defaults
- Sticky file headers when scrolling through diffs
- Smart git actions: Commit, Push, Create PR, Merge PR, Review
- GitHub PR status, CI checks display, and direct links
- Conflict resolution via rebase

### UI
- Native macOS app with transparent titlebar
- Customizable accent color themes
- Resizable sidebar with project/task tree
- Terminal rendering via xterm.js
- Splash screen to prevent unstyled content flash
- Toast notifications
- Keyboard shortcuts for common actions
- Links open in system browser

### Infrastructure
- Tauri v2 with Rust backend
- SQLite persistence with async write queue
- Pre-commit hooks with full test suite (110 Rust tests, 18 frontend tests)
- Clippy-clean, type-checked frontend
