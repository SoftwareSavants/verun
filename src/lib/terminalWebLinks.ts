import { WebLinksAddon } from '@xterm/addon-web-links'
import { openUrl } from '@tauri-apps/plugin-opener'
import { modPressed } from './platform'

export interface WebLinkHooks {
  hover?: (e: MouseEvent, uri: string) => void
  leave?: (e: MouseEvent, uri: string) => void
  hasSelection?: () => boolean
}

/**
 * Plain clicks on terminal URLs do nothing so clicking/selecting text is never
 * interrupted. Cmd/Ctrl-click opens the link action popover via `onModClick`
 * (or falls back to opening directly when no callback is provided).
 */
export function openWebLink(
  e: MouseEvent,
  uri: string,
  onModClick?: (e: MouseEvent, uri: string) => void,
  hasSelection?: () => boolean,
) {
  if (e.button !== 0 || !modPressed(e) || hasSelection?.()) return
  if (onModClick) {
    onModClick(e, uri)
  } else {
    void openUrl(uri)
  }
}

export const createWebLinksAddon = (
  onModClick?: (e: MouseEvent, uri: string) => void,
  hooks?: WebLinkHooks,
) => new WebLinksAddon(
  (e, uri) => openWebLink(e, uri, onModClick, hooks?.hasSelection),
  hooks ? { hover: hooks.hover, leave: hooks.leave } : undefined,
)
