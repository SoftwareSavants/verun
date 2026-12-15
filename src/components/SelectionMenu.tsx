import { Component } from 'solid-js'
import { ContextMenu } from './ContextMenu'
import type { GlobalContextMenuState } from '../lib/globalContextMenu'

interface Props {
  pos: GlobalContextMenuState | null
  onClose: () => void
}

export const SelectionMenu: Component<Props> = (props) => (
  <ContextMenu
    open={!!props.pos && props.pos.items.length > 0}
    pos={props.pos ? { x: props.pos.x, y: props.pos.y } : undefined}
    items={props.pos?.items ?? []}
    onClose={props.onClose}
    minWidth="min-w-44"
  />
)
