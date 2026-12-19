import { WebLinksAddon } from '@xterm/addon-web-links'
import { openUrl } from '@tauri-apps/plugin-opener'
import { modPressed } from './platform'

/**
 * URLs in a terminal open immediately on Cmd/Ctrl-click; a plain click opens a
 * small action popover at the cursor (Open / Copy link) via `onPlainClick`.
 */
export function openWebLink(
  e: MouseEvent,
  uri: string,
  onPlainClick?: (e: MouseEvent, uri: string) => void,
) {
  if (modPressed(e)) {
    void openUrl(uri)
  } else {
    onPlainClick?.(e, uri)
  }
}

export const createWebLinksAddon = (
  onPlainClick?: (e: MouseEvent, uri: string) => void,
) => new WebLinksAddon((e, uri) => openWebLink(e, uri, onPlainClick))
