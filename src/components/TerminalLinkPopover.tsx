import { Component, Show, createSignal, onCleanup } from 'solid-js'
import { Copy, ExternalLink, FileText, FolderOpen } from 'lucide-solid'
import { openUrl } from '@tauri-apps/plugin-opener'
import { editorFilePath } from '../lib/editorFilePath'
import * as ipc from '../lib/ipc'
import { copyToClipboard } from '../lib/clipboard'
import { openTerminalFile } from '../lib/openTerminalFile'
import type { FileLink } from '../lib/terminalFileLinks'
import { taskById } from '../store/tasks'
import { addToast } from '../store/ui'
import { Popover } from './Popover'

export type HoveredTerminalLink =
  | { kind: 'web'; uri: string }
  | { kind: 'file'; link: FileLink }

export type TerminalLinkPopoverState =
  | { terminalId: string; kind: 'web'; uri: string; x: number; y: number }
  | { terminalId: string; kind: 'file'; link: FileLink; x: number; y: number }

const hoveredLinks = new Map<string, HoveredTerminalLink>()

export function setHoveredTerminalLink(terminalId: string, link: HoveredTerminalLink | null) {
  if (link) hoveredLinks.set(terminalId, link)
  else hoveredLinks.delete(terminalId)
}

export function getHoveredTerminalLink(terminalId: string): HoveredTerminalLink | null {
  return hoveredLinks.get(terminalId) ?? null
}

const [activeLink, setActiveLink] = createSignal<TerminalLinkPopoverState | null>(null)

export function showTerminalLinkPopover(next: TerminalLinkPopoverState) {
  setActiveLink(next)
}

export function closeTerminalLinkPopover(terminalId?: string) {
  if (!terminalId || activeLink()?.terminalId === terminalId) {
    setActiveLink(null)
  }
}

export function formatTerminalFileLabel(link: FileLink): string {
  return link.line > 1 ? `${link.path}:${link.line}` : link.path
}

export async function revealTerminalFileLink(terminalId: string, link: FileLink) {
  try {
    const { taskId, relativePath } = await ipc.resolveTerminalFile(terminalId, link.path)
    const wt = taskById(taskId)?.worktreePath
    const target = wt ? editorFilePath(wt, relativePath) : link.path
    await ipc.revealInFinder(target)
  } catch (error) {
    addToast(error instanceof Error ? error.message : String(error), 'error')
  }
}

const ITEM_CLS =
  'w-full flex items-center gap-2 text-left px-2.5 py-1.5 text-[11px] text-text-secondary hover:bg-surface-3 hover:text-text-primary transition-colors'

/**
 * Compact action popover opened at the cursor when plain-clicking a URL or
 * file path inside a terminal. Kept reactive via a module signal keyed by
 * `terminalId` so it continues working across xterm tab rejoins.
 */
export const TerminalLinkPopover: Component<{ terminalId: string }> = (props) => {
  const current = () => {
    const state = activeLink()
    return state && state.terminalId === props.terminalId ? state : null
  }

  onCleanup(() => closeTerminalLinkPopover(props.terminalId))

  const close = () => closeTerminalLinkPopover(props.terminalId)

  const copyText = (text: string, toast: string) => {
    void copyToClipboard(text)
      .then(() => addToast(toast, 'info'))
      .catch(() => {})
    close()
  }

  const revealFile = async (terminalId: string, link: FileLink) => {
    close()
    await revealTerminalFileLink(terminalId, link)
  }

  return (
    <Popover
      open={current() !== null}
      pos={current() ? { x: current()!.x, y: current()!.y } : undefined}
      onClose={close}
      class="py-1 min-w-44 max-w-72"
    >
      <Show when={current()}>
        {(item) => {
          const state = item()
          if (state.kind === 'web') {
            return (
              <>
                <div
                  class="px-2.5 py-1 text-[10px] font-mono text-text-dim truncate border-b-1 border-b-solid border-b-outline/8 mb-0.5"
                  title={state.uri}
                >
                  {state.uri}
                </div>
                <button
                  type="button"
                  class={ITEM_CLS}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => {
                    void openUrl(state.uri)
                    close()
                  }}
                >
                  <ExternalLink size={12} class="shrink-0 text-text-dim" />
                  <span class="flex-1 truncate">Open</span>
                </button>
                <button
                  type="button"
                  class={ITEM_CLS}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => copyText(state.uri, 'Link copied')}
                >
                  <Copy size={12} class="shrink-0 text-text-dim" />
                  <span class="flex-1 truncate">Copy link</span>
                </button>
              </>
            )
          }

          const label = formatTerminalFileLabel(state.link)
          return (
            <>
              <div
                class="px-2.5 py-1 text-[10px] font-mono text-text-dim truncate border-b-1 border-b-solid border-b-outline/8 mb-0.5"
                title={label}
              >
                {label}
              </div>
              <button
                type="button"
                class={ITEM_CLS}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  void openTerminalFile(state.terminalId, state.link)
                  close()
                }}
              >
                <FileText size={12} class="shrink-0 text-text-dim" />
                <span class="flex-1 truncate">Open file</span>
              </button>
              <button
                type="button"
                class={ITEM_CLS}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => void revealFile(state.terminalId, state.link)}
              >
                <FolderOpen size={12} class="shrink-0 text-text-dim" />
                <span class="flex-1 truncate">Reveal in Finder</span>
              </button>
              <button
                type="button"
                class={ITEM_CLS}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => copyText(label, 'Path copied')}
              >
                <Copy size={12} class="shrink-0 text-text-dim" />
                <span class="flex-1 truncate">Copy path</span>
              </button>
            </>
          )
        }}
      </Show>
    </Popover>
  )
}
