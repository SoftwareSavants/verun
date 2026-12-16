import { Component, Show } from 'solid-js'

interface Props {
  enabled: boolean
  connected: boolean
  class?: string
}

export const ConnectionChip: Component<Props> = (props) => {
  const label = () => {
    if (!props.enabled) return 'Off'
    if (!props.connected) return 'Connecting'
    return 'Connected'
  }

  const tone = () => {
    if (!props.enabled) return 'bg-surface-2 text-text-dim ring-white/8'
    if (!props.connected) return 'bg-amber-500/10 text-amber-400 ring-amber-500/20'
    return 'bg-green-500/10 text-green-400 ring-green-500/20'
  }

  return (
    <span
      class={`inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md text-[10px] uppercase tracking-wider ring-1 ${tone()} ${props.class ?? ''}`}
      data-testid="companion-connection-chip"
    >
      <Show when={props.enabled}>
        <span
          class={`w-1.5 h-1.5 rounded-full ${props.connected ? 'bg-green-400' : 'bg-amber-400 animate-pulse'}`}
        />
      </Show>
      {label()}
    </span>
  )
}
