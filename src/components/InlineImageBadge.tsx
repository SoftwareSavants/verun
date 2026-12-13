import { Component, Show, createSignal } from 'solid-js'
import { Portal } from 'solid-js/web'
import { BlobImage } from './BlobImage'
import type { AttachmentRef } from '../types'

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

export const ImageHoverPreview: Component<{
  attachment: AttachmentRef
  index: number
  rect: DOMRect
}> = (props) => {
  const posStyle = () => {
    const pad = 10
    const previewW = 280
    const left = Math.max(pad, Math.min(window.innerWidth - previewW - pad, props.rect.left))
    const showBelow = props.rect.top < 250
    return showBelow
      ? { top: `${props.rect.bottom + 8}px`, left: `${left}px` }
      : { bottom: `${window.innerHeight - props.rect.top + 8}px`, left: `${left}px` }
  }

  return (
    <Portal>
      <div
        class="fixed z-[95] pointer-events-none w-[280px] rounded-xl bg-surface-2 ring-1 ring-outline/15 shadow-2xl overflow-hidden"
        style={posStyle()}
      >
        <div class="p-1.5 bg-surface-0/70 flex items-center justify-center">
          <BlobImage
            hash={props.attachment.hash}
            mimeType={props.attachment.mimeType}
            alt={props.attachment.name}
            class="max-w-full max-h-52 object-contain rounded-lg"
          />
        </div>
        <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 text-[11px] bg-surface-1 border-t-1 border-t-solid border-t-border-subtle">
          <span class="font-medium text-text-primary truncate">
            Image #{props.index} · {props.attachment.name}
          </span>
          <Show when={props.attachment.size > 0}>
            <span class="text-text-dim tabular-nums shrink-0">{formatBytes(props.attachment.size)}</span>
          </Show>
        </div>
      </div>
    </Portal>
  )
}

export const InlineImageBadge: Component<{
  attachment: AttachmentRef
  index: number
  onClick?: () => void
}> = (props) => {
  const [hoverRect, setHoverRect] = createSignal<DOMRect | null>(null)
  let el!: HTMLButtonElement

  return (
    <>
      <button
        ref={el}
        type="button"
        class="inline-flex items-center gap-1.5 h-[22px] pl-[3px] pr-1.5 mx-0.5 rounded-md bg-surface-2/90 hover:bg-surface-3 ring-1 ring-outline/12 text-xs text-text-primary align-[-4px] transition-colors cursor-pointer select-none"
        onClick={(e) => {
          e.stopPropagation()
          setHoverRect(null)
          props.onClick?.()
        }}
        onMouseEnter={() => setHoverRect(el.getBoundingClientRect())}
        onMouseLeave={() => setHoverRect(null)}
        title={`${props.attachment.name} — click to inspect`}
      >
        <BlobImage
          hash={props.attachment.hash}
          mimeType={props.attachment.mimeType}
          alt={props.attachment.name}
          class="w-4 h-4 rounded-[4px] object-cover shrink-0"
        />
        <span class="font-medium leading-none">Image #{props.index}</span>
      </button>
      <Show when={hoverRect()}>
        {(rect) => <ImageHoverPreview attachment={props.attachment} index={props.index} rect={rect()} />}
      </Show>
    </>
  )
}
