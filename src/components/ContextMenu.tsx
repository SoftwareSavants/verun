import { Component, For, Show, createEffect, createMemo, createSignal, on, onCleanup } from 'solid-js'
import { Check } from 'lucide-solid'
import { Popover } from './Popover'
import { clsx } from 'clsx'
import * as ipc from '../lib/ipc'
import type { NativeContextMenuItem } from '../lib/ipc'
import { isMac } from '../lib/platform'
import { appearance, resolveMode } from '../lib/theme'

export type ContextMenuItem =
  | {
      label: string
      icon?: Component<{ size: number; class?: string }>
      shortcut?: string
      action: () => void
      danger?: boolean
      disabled?: boolean
      checked?: boolean
    }
  | { separator: true }
  | { heading: string }

type ActionItem = Extract<ContextMenuItem, { label: string }>

interface Props {
  open: boolean
  pos?: { x: number; y: number }
  placement?: 'below' | 'above'
  items: ContextMenuItem[]
  onClose: () => void
  minWidth?: string
}

export function canUseNativeContextMenu(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window && isMac
}

/**
 * Converts `ContextMenuItem[]` into a normalized native IPC payload (stripping
 * leading, trailing, and consecutive separators) plus a lookup map from action
 * id back to the callback.
 */
export function serializeNativeMenuItems(items: ContextMenuItem[]): {
  nativeItems: NativeContextMenuItem[]
  actionMap: Map<number, () => void>
} {
  const nativeItems: NativeContextMenuItem[] = []
  const actionMap = new Map<number, () => void>()
  let nextId = 0

  for (const item of items) {
    if ('separator' in item) {
      if (nativeItems.length === 0 || nativeItems[nativeItems.length - 1].kind === 'separator') {
        continue
      }
      nativeItems.push({ kind: 'separator' })
    } else if ('heading' in item) {
      nativeItems.push({ kind: 'heading', label: item.heading })
    } else {
      const id = nextId++
      actionMap.set(id, item.action)
      nativeItems.push({
        kind: 'action',
        id,
        label: item.label,
        shortcut: item.shortcut,
        disabled: !!item.disabled,
        danger: !!item.danger,
        checked: !!item.checked,
      })
    }
  }

  while (nativeItems.length > 0 && nativeItems[nativeItems.length - 1].kind === 'separator') {
    nativeItems.pop()
  }

  return { nativeItems, actionMap }
}

function normalizeDisplayItems(items: ContextMenuItem[]): ContextMenuItem[] {
  const out: ContextMenuItem[] = []
  for (const item of items) {
    if ('separator' in item && (out.length === 0 || 'separator' in out[out.length - 1])) continue
    out.push(item)
  }
  while (out.length > 0 && 'separator' in out[out.length - 1]) out.pop()
  return out
}

export const ContextMenu: Component<Props> = (props) => {
  const useNative = () => canUseNativeContextMenu()
  let nativeSeq = 0

  // Native macOS NSMenu path: zero HTML DOM, instant native AppKit menu.
  createEffect(on(() => props.open, (isOpen) => {
    if (!isOpen || !useNative()) return
    const seq = ++nativeSeq
    let cancelled = false
    onCleanup(() => { cancelled = true })

    const { nativeItems, actionMap } = serializeNativeMenuItems(props.items)
    if (actionMap.size === 0) {
      props.onClose()
      return
    }

    const pos = props.pos
    const placement = props.placement
    const theme = resolveMode(appearance().mode)

    void ipc.showContextMenu({
      items: nativeItems,
      x: pos?.x,
      y: pos?.y,
      placement,
      theme,
    })
      .then((selectedId) => {
        if (cancelled || seq !== nativeSeq) return
        try {
          if (selectedId !== null && selectedId !== undefined) {
            actionMap.get(selectedId)?.()
          }
        } finally {
          props.onClose()
        }
      })
      .catch(() => {
        if (cancelled || seq !== nativeSeq) return
        props.onClose()
      })
  }))

  // Fallback HTML menu (non-macOS / tests): instant 0ms popup with full
  // keyboard navigation and macOS-like proportions.
  const displayItems = createMemo(() => normalizeDisplayItems(props.items))
  const hasAnyChecked = createMemo(() =>
    displayItems().some((item) => 'label' in item && item.checked),
  )
  const [activeIndex, setActiveIndex] = createSignal(-1)

  const enabledIndices = createMemo(() => {
    const res: number[] = []
    const list = displayItems()
    for (let i = 0; i < list.length; i++) {
      const it = list[i]
      if ('label' in it && !it.disabled) res.push(i)
    }
    return res
  })

  createEffect(() => {
    if (!props.open || useNative()) {
      setActiveIndex(-1)
      return
    }
    setActiveIndex(-1)
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229) return
      const enabled = enabledIndices()
      if (enabled.length === 0) return

      if (e.key === 'ArrowDown') {
        e.preventDefault()
        e.stopPropagation()
        const cur = activeIndex()
        const pos = enabled.indexOf(cur)
        setActiveIndex(pos < 0 ? enabled[0] : enabled[(pos + 1) % enabled.length])
      } else if (e.key === 'ArrowUp') {
        e.preventDefault()
        e.stopPropagation()
        const cur = activeIndex()
        const pos = enabled.indexOf(cur)
        setActiveIndex(pos < 0 ? enabled[enabled.length - 1] : enabled[(pos - 1 + enabled.length) % enabled.length])
      } else if (e.key === 'Home') {
        e.preventDefault()
        e.stopPropagation()
        setActiveIndex(enabled[0])
      } else if (e.key === 'End') {
        e.preventDefault()
        e.stopPropagation()
        setActiveIndex(enabled[enabled.length - 1])
      } else if (e.key === 'Enter' || e.key === ' ') {
        const cur = activeIndex()
        if (cur < 0) return
        const item = displayItems()[cur]
        if (item && 'label' in item && !item.disabled) {
          e.preventDefault()
          e.stopPropagation()
          try {
            item.action()
          } finally {
            props.onClose()
          }
        }
      }
    }
    window.addEventListener('keydown', onKeyDown, true)
    onCleanup(() => window.removeEventListener('keydown', onKeyDown, true))
  })

  return (
    <Show when={!useNative()}>
      <Popover
        open={props.open}
        onClose={props.onClose}
        pos={props.pos}
        placement={props.placement}
        animate={false}
        role="menu"
        class={`p-1 rounded-lg backdrop-blur-xl ring-outline/12 shadow-[0_10px_30px_rgba(0,0,0,0.28)] ${props.minWidth ?? 'min-w-40'}`}
      >
        <For each={displayItems()}>
          {(item, idx) => (
            <Show
              when={!('separator' in item) && !('heading' in item)}
              fallback={'heading' in item
                ? <div class="px-2 pt-1.5 pb-0.5 text-[11px] font-semibold text-text-dim select-none">{item.heading}</div>
                : <div role="separator" class="my-1 mx-2 h-px bg-outline/10" />}
            >
              {(() => {
                const action = item as ActionItem
                const Icon = action.icon
                const isActive = () => activeIndex() === idx()
                return (
                  <button
                    type="button"
                    role="menuitem"
                    class={clsx(
                      'w-full flex items-center gap-2 text-left px-2 py-1 rounded-[5px] text-[12px] leading-[1.35] select-none disabled:opacity-35 disabled:pointer-events-none',
                      action.danger
                        ? isActive()
                          ? 'bg-status-error/15 text-status-error'
                          : 'text-status-error'
                        : isActive()
                          ? 'bg-accent text-accent-foreground'
                          : 'text-text-primary',
                    )}
                    disabled={action.disabled}
                    onMouseEnter={() => { if (!action.disabled) setActiveIndex(idx()) }}
                    onMouseLeave={() => { if (activeIndex() === idx()) setActiveIndex(-1) }}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      try {
                        action.action()
                      } finally {
                        props.onClose()
                      }
                    }}
                  >
                    <Show when={hasAnyChecked()}>
                      <span class="w-3 shrink-0 flex items-center justify-center">
                        <Show when={action.checked}>
                          <Check size={11} />
                        </Show>
                      </span>
                    </Show>
                    <Show when={Icon && !action.checked}>
                      {Icon && <Icon size={13} class="shrink-0 opacity-80" />}
                    </Show>
                    <span class="flex-1 truncate">{action.label}</span>
                    <Show when={action.shortcut}>
                      <span
                        class={clsx(
                          'ml-5 text-[11px] shrink-0 tracking-wide',
                          isActive() && !action.danger ? 'text-accent-foreground/80' : 'text-text-dim',
                        )}
                      >
                        {action.shortcut}
                      </span>
                    </Show>
                  </button>
                )
              })()}
            </Show>
          )}
        </For>
      </Popover>
    </Show>
  )
}
