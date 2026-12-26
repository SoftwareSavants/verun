import {
  Copy,
  Quote,
  Scissors,
  ClipboardPaste,
  ExternalLink,
  Link2,
  FileCode,
  FolderOpen,
  Code,
  CheckSquare,
} from 'lucide-solid'
import { openUrl } from '@tauri-apps/plugin-opener'
import type { ContextMenuItem } from '../components/ContextMenu'
import { openFile, setPendingGoToLine } from '../store/editorView'
import { addToast, selectedTaskId, setChatPrefillRequest } from '../store/ui'
import { tasks } from '../store/tasks'
import * as ipc from './ipc'
import { copyToClipboard } from './clipboard'
import { isMac } from './platform'
import { editorFilePath } from './editorFilePath'

export interface GlobalContextMenuState {
  x: number
  y: number
  items: ContextMenuItem[]
}

export interface GlobalContextMenuDeps {
  openUrl: (url: string) => void | Promise<void>
  openFile: (taskId: string, relativePath: string, line?: number, column?: number) => void
  revealInFinder: (absPath: string) => void | Promise<void>
  copyText: (text: string, toastMessage?: string) => void | Promise<void>
  quoteText: (text: string) => void
  readClipboard: () => Promise<string>
  getActiveTaskId: () => string | null
  getWorktreePath: (taskId: string) => string | undefined
}

/**
 * Formats selected or copied AI text as a markdown blockquote followed by a
 * blank line so the user can immediately type their reply underneath.
 */
export function formatQuotedReply(raw: string): string {
  const trimmed = raw.replace(/\r\n?/g, '\n').trim()
  if (!trimmed) return ''
  const quoted = trimmed
    .split('\n')
    .map((line) => (line.trim().length > 0 ? `> ${line}` : '>'))
    .join('\n')
  return `${quoted}\n\n`
}

const MOD = isMac ? '⌘' : 'Ctrl+'
const URL_RE = /^https?:\/\/\S+$/i
const EDITABLE_INPUT_TYPES = new Set([
  '',
  'text',
  'search',
  'url',
  'email',
  'tel',
  'password',
  'number',
])

function isEditableInput(el: HTMLElement): el is HTMLInputElement | HTMLTextAreaElement {
  if (el.tagName === 'TEXTAREA') return true
  if (el.tagName === 'INPUT') {
    const type = ((el as HTMLInputElement).type || 'text').toLowerCase()
    return EDITABLE_INPUT_TYPES.has(type)
  }
  return false
}

function isExternalHref(rawHref: string): boolean {
  return (
    rawHref.startsWith('http://') ||
    rawHref.startsWith('https://') ||
    rawHref.startsWith('mailto:')
  )
}

function insertIntoInput(el: HTMLInputElement | HTMLTextAreaElement, text: string) {
  const start = el.selectionStart ?? el.value.length
  const end = el.selectionEnd ?? el.value.length
  const next = el.value.slice(0, start) + text + el.value.slice(end)
  const proto =
    el.tagName === 'TEXTAREA'
      ? window.HTMLTextAreaElement.prototype
      : window.HTMLInputElement.prototype
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set
  if (setter) setter.call(el, next)
  else el.value = next
  const caret = start + text.length
  try {
    el.setSelectionRange(caret, caret)
  } catch {
    // Some input types (e.g. number/email) disallow setSelectionRange
  }
  el.dispatchEvent(new Event('input', { bubbles: true }))
  el.focus()
}

export function defaultGlobalContextMenuDeps(): GlobalContextMenuDeps {
  return {
    openUrl: (url) => {
      void openUrl(url).catch(() => {})
    },
    openFile: (taskId, relativePath, line, column) => {
      ipc
        .resolveWorktreeFilePath(taskId, relativePath)
        .then(() => {
          const name = relativePath.split('/').pop() || relativePath
          openFile(taskId, relativePath, name)
          if (line) setPendingGoToLine({ taskId, relativePath, line, column: column ?? 1 })
        })
        .catch(() => {})
    },
    revealInFinder: (absPath) => {
      void ipc.revealInFinder(absPath).catch(() => {})
    },
    copyText: (text, toastMessage) => {
      void copyToClipboard(text)
        .then(() => {
          if (toastMessage) addToast(toastMessage, 'info')
        })
        .catch(() => {})
    },
    quoteText: (text) => {
      const quoted = formatQuotedReply(text)
      if (!quoted) return
      window.getSelection()?.removeAllRanges()
      setChatPrefillRequest({ text: quoted, mode: 'append' })
    },
    readClipboard: async () => {
      try {
        return await navigator.clipboard.readText()
      } catch {
        return await ipc.readClipboard()
      }
    },
    getActiveTaskId: () => selectedTaskId(),
    getWorktreePath: (taskId) => tasks.find((t) => t.id === taskId)?.worktreePath || undefined,
  }
}

export function resolveGlobalContextMenu(
  e: MouseEvent,
  deps: GlobalContextMenuDeps,
): GlobalContextMenuState | null {
  if (e.defaultPrevented) return null
  const target = e.target as HTMLElement | null
  if (!target) return null
  if (
    target.closest('[data-context-menu]') ||
    target.closest('.cm-editor') ||
    target.closest('.code-editor-wrapper')
  ) {
    return null
  }

  const pos = { x: e.clientX, y: e.clientY }

  // 1. Standard text inputs and textareas (dialogs, search, settings, rename)
  if (isEditableInput(target)) {
    const start = target.selectionStart ?? 0
    const end = target.selectionEnd ?? 0
    const selectedText = target.value.slice(start, end)
    const hasSelection = selectedText.length > 0
    const editable = !target.readOnly && !target.disabled
    const items: ContextMenuItem[] = [
      {
        label: 'Cut',
        icon: Scissors,
        shortcut: `${MOD}X`,
        disabled: !hasSelection || !editable,
        action: () => {
          void deps.copyText(selectedText)
          insertIntoInput(target, '')
        },
      },
      {
        label: 'Copy',
        icon: Copy,
        shortcut: `${MOD}C`,
        disabled: !hasSelection,
        action: () => {
          void deps.copyText(selectedText)
        },
      },
      {
        label: 'Paste',
        icon: ClipboardPaste,
        shortcut: `${MOD}V`,
        disabled: !editable,
        action: () => {
          void deps.readClipboard().then((text) => {
            if (text) insertIntoInput(target, text)
          })
        },
      },
      { separator: true },
      {
        label: 'Select All',
        icon: CheckSquare,
        shortcut: `${MOD}A`,
        disabled: target.value.length === 0,
        action: () => {
          target.focus()
          target.select()
        },
      },
    ]
    return { ...pos, items }
  }

  const selection = window.getSelection()?.toString().trim() ?? ''
  const inChat = !!target.closest('[data-chat-scroll]')

  // 2. Anchor links (web URLs, mailto, or file links in rendered markdown)
  const anchor = target.closest<HTMLAnchorElement>('a[href]')
  if (anchor) {
    const rawHref = anchor.getAttribute('href')?.trim() ?? ''
    if (rawHref && !rawHref.startsWith('#')) {
      const items: ContextMenuItem[] = []
      const isFileLink = anchor.hasAttribute('data-file-link') || !isExternalHref(rawHref)
      const taskId = deps.getActiveTaskId()

      if (isFileLink && taskId) {
        const cleanPath = rawHref.replace(/^\.\//, '')
        const line = Number(anchor.getAttribute('data-line')) || undefined
        const column = Number(anchor.getAttribute('data-column')) || undefined
        const displayPath = line ? `${cleanPath}:${line}` : cleanPath
        const worktreePath = deps.getWorktreePath(taskId)

        items.push({
          label: 'Open File',
          icon: FileCode,
          action: () => deps.openFile(taskId, cleanPath, line, column),
        })
        if (worktreePath) {
          items.push({
            label: 'Reveal in Finder',
            icon: FolderOpen,
            action: () => {
              void deps.revealInFinder(editorFilePath(worktreePath, cleanPath))
            },
          })
        }
        items.push({
          label: 'Copy Path',
          icon: Copy,
          action: () => {
            void deps.copyText(displayPath, 'Path copied')
          },
        })
        if (selection && selection !== displayPath && selection !== cleanPath) {
          items.push({ separator: true })
          items.push({
            label: 'Copy',
            icon: Copy,
            shortcut: `${MOD}C`,
            action: () => {
              void deps.copyText(selection, 'Copied')
            },
          })
          if (inChat) {
            items.push({
              label: 'Quote',
              icon: Quote,
              action: () => deps.quoteText(selection),
            })
          }
        }
        return { ...pos, items }
      }

      // External URL / mailto link
      const resolvedUrl = isExternalHref(rawHref) ? rawHref : anchor.href
      const linkText = (selection || anchor.textContent || '').trim()
      items.push({
        label: 'Open Link',
        icon: ExternalLink,
        action: () => {
          void deps.openUrl(resolvedUrl)
        },
      })
      items.push({
        label: 'Copy Link',
        icon: Link2,
        action: () => {
          void deps.copyText(resolvedUrl, 'Link copied')
        },
      })
      if (linkText && linkText !== resolvedUrl) {
        items.push({
          label: 'Copy Text',
          icon: Copy,
          action: () => {
            void deps.copyText(linkText, 'Copied')
          },
        })
      }
      if (inChat && selection) {
        items.push({
          label: 'Quote',
          icon: Quote,
          action: () => deps.quoteText(selection),
        })
      }
      return { ...pos, items }
    }
  }

  // 3. Code blocks (`[data-code-block]` or `<pre>`)
  const codeBlock = target.closest('[data-code-block]') ?? target.closest('pre')
  if (codeBlock) {
    const pre = codeBlock.tagName === 'PRE' ? codeBlock : codeBlock.querySelector('pre')
    const codeText = (pre?.textContent ?? '').trimEnd()
    const items: ContextMenuItem[] = []
    if (selection) {
      items.push({
        label: 'Copy',
        icon: Copy,
        shortcut: `${MOD}C`,
        action: () => {
          void deps.copyText(selection, 'Copied')
        },
      })
      if (inChat) {
        items.push({
          label: 'Quote',
          icon: Quote,
          action: () => deps.quoteText(selection),
        })
      }
    }
    if (codeText) {
      items.push({
        label: 'Copy Code',
        icon: Code,
        action: () => {
          void deps.copyText(codeText, 'Code copied')
        },
      })
    }
    if (items.length > 0) return { ...pos, items }
  }

  // 4. External images (`<img src="http(s)://...">`)
  const img = target.closest<HTMLImageElement>('img[src]')
  if (img && URL_RE.test(img.src)) {
    const items: ContextMenuItem[] = [
      {
        label: 'Open Image',
        icon: ExternalLink,
        action: () => {
          void deps.openUrl(img.src)
        },
      },
      {
        label: 'Copy Image URL',
        icon: Link2,
        action: () => {
          void deps.copyText(img.src, 'Image URL copied')
        },
      },
    ]
    return { ...pos, items }
  }

  // 5. Text selection anywhere in the window
  if (selection) {
    const items: ContextMenuItem[] = []
    if (URL_RE.test(selection)) {
      items.push({
        label: 'Open Link',
        icon: ExternalLink,
        action: () => {
          void deps.openUrl(selection)
        },
      })
    }
    items.push({
      label: 'Copy',
      icon: Copy,
      shortcut: `${MOD}C`,
      action: () => {
        void deps.copyText(selection, 'Copied')
      },
    })
    if (inChat) {
      items.push({
        label: 'Quote',
        icon: Quote,
        action: () => deps.quoteText(selection),
      })
    }
    return { ...pos, items }
  }

  // 6. Right-clicking inside rendered assistant markdown without selection
  const prose = target.closest<HTMLElement>('.prose-verun')
  if (prose) {
    const text = (prose.innerText || prose.textContent || '').trim()
    if (text) {
      const items: ContextMenuItem[] = [
        {
          label: 'Copy Message',
          icon: Copy,
          action: () => {
            void deps.copyText(text, 'Message copied')
          },
        },
      ]
      if (inChat) {
        items.push({
          label: 'Quote Message',
          icon: Quote,
          action: () => deps.quoteText(text),
        })
      }
      return { ...pos, items }
    }
  }

  return null
}
