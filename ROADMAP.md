# Roadmap

Where Verun is headed. Priorities shift as we learn - this is a living document, not a contract.

Track progress and discuss priorities in [Issues](https://github.com/SoftwareSavants/verun/issues) and [Discussions](https://github.com/SoftwareSavants/verun/discussions).

## Up next

- **Multi-agent support** - run Codex, Antigravity, and other coding agents alongside Claude Code
- **CLI parity** - full support for skills, slash commands, CLAUDE.md, AGENTS.md, and memory
- [X] **Code review on diffs** - leave comments directly on changed lines
- [X] **Idle LSP eviction** - stop language servers for inactive tasks to free memory, restart on focus

## Planned

- [X] **Start command terminal + MCP integration** - surface errors from the project start command terminal and expose them via MCP so Claude can read logs, diagnose failures, and interact with the running process
- [X] **Better plan mode** - edit the plan, comment on its sections, and see what changed between versions
- **Customizable keybindings** - rebind any shortcut
- **Error recovery** - guided messages instead of raw technical errors
- **Editor picker** - "Open in..." submenu for VS Code, Cursor, Zed, and others
- **Scrollbar diagnostics** - show errors and warnings in the editor scrollbar gutter

## Exploring

Bigger bets we're thinking about but haven't committed to.

- [X] Mobile companion app
- [X] Voice mode (inside Verun and system-wide on macOS)
- Integrations (Linear, GitHub Issues, etc.)

## Accessibility

Ongoing work, not a single milestone.

- ARIA labels and focus management
- Keyboard-navigable UI
- Help panel and shortcut overlay
- Full accessibility audit

---

Have an idea? [Open an issue](https://github.com/SoftwareSavants/verun/issues/new) or start a [discussion](https://github.com/SoftwareSavants/verun/discussions/new).
