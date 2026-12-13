import { Component, createResource, JSX, Show } from 'solid-js'
import { getBlobObjectUrl, peekBlobObjectUrl } from '../lib/blobCache'

interface Props {
  hash: string
  mimeType: string
  class?: string
  alt?: string
  onClick?: JSX.EventHandlerUnion<HTMLImageElement, MouseEvent>
}

export const BlobImage: Component<Props> = (props) => {
  const [url] = createResource(
    () => [props.hash, props.mimeType] as const,
    ([hash, mime]) => {
      const cached = peekBlobObjectUrl(hash)
      return cached ? Promise.resolve(cached) : getBlobObjectUrl(hash, mime)
    },
  )
  return (
    <Show when={url()} fallback={<div class={props.class} style={{ background: 'rgba(255,255,255,0.04)' }} />}>
      <img src={url()} alt={props.alt ?? ''} class={props.class} onClick={props.onClick} />
    </Show>
  )
}
