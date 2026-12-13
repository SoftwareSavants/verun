import { Component, Show, createSignal, onCleanup, onMount } from 'solid-js'
import { listen } from '@tauri-apps/api/event'
import { Loader2, Mic } from 'lucide-solid'
import { voiceState, voiceLevel, showVoiceFloatingPill } from '../store/voice'
import * as ipc from '../lib/ipc'
import type { VoiceLevelEvent, VoiceState, VoiceStateEvent } from '../types/voice'

const PillContent: Component<{ state: VoiceState; level: number; external?: boolean }> = (props) => {
  const barHeight = (scale: number) => {
    const h = Math.max(4, Math.min(16, Math.round(4 + props.level * 14 * scale)))
    return `${h}px`
  }

  return (
    <div
      class="flex items-center gap-2.5 px-3.5 py-2 rounded-full bg-surface-1/95 text-text-primary ring-1 ring-white/15 shadow-2xl backdrop-blur-md select-none pointer-events-none"
      role="status"
      aria-live="polite"
    >
      <Show
        when={props.state === 'recording'}
        fallback={<Loader2 size={13} class="animate-spin text-accent shrink-0" />}
      >
        <Mic size={13} class="text-status-error shrink-0" />
        <div class="flex items-center gap-0.5 h-4">
          <span class="w-0.5 rounded-full bg-accent transition-all duration-75" style={{ height: barHeight(0.75) }} />
          <span class="w-0.5 rounded-full bg-accent transition-all duration-75" style={{ height: barHeight(1.15) }} />
          <span class="w-0.5 rounded-full bg-accent transition-all duration-75" style={{ height: barHeight(0.85) }} />
        </div>
      </Show>
      <span class="text-xs font-medium tracking-tight text-text-secondary whitespace-nowrap">
        {props.state === 'recording' ? 'Listening…' : 'Transcribing…'}
      </span>
    </div>
  )
}

/**
 * Floating pill mounted inside Verun windows when dictating outside a chat
 * composer (e.g. inside a terminal, Settings, DiffEditor comment, or dialog).
 */
export const VoiceFloatingPill: Component = () => (
  <Show when={showVoiceFloatingPill()}>
    <div class="fixed bottom-6 left-1/2 -translate-x-1/2 z-[120] pointer-events-none">
      <PillContent state={voiceState()} level={voiceLevel()} />
    </div>
  </Show>
)

/**
 * Standalone transparent window (`index.html?windowType=voice-hud`) shown by
 * Rust while dictating outside Verun into another macOS app.
 */
export const VoiceHudWindow: Component = () => {
  const [state, setState] = createSignal<VoiceState>('recording')
  const [level, setLevel] = createSignal(0)

  onMount(() => {
    document.documentElement.style.background = 'transparent'
    document.body.style.background = 'transparent'
    const splash = document.getElementById('splash')
    if (splash) splash.remove()

    let sawEvent = false
    const unlisteners: Array<() => void> = []
    void listen<VoiceStateEvent>('voice-state', (e) => {
      sawEvent = true
      setState(e.payload.state)
      if (e.payload.state !== 'recording') setLevel(0)
    }).then(fn => unlisteners.push(fn))
    void listen<VoiceLevelEvent>('voice-level', (e) => {
      setLevel(e.payload.level)
    }).then(fn => unlisteners.push(fn))

    // Sync initial state in case the first voice-state event fired while the
    // HUD webview was still booting.
    void ipc.voiceStatus().then((s) => {
      if (!sawEvent) setState(s.state)
    }).catch(() => {})

    onCleanup(() => {
      for (const u of unlisteners) u()
    })
  })

  return (
    <div class="w-screen h-screen flex items-center justify-center bg-transparent overflow-hidden">
      <Show when={state() !== 'idle'}>
        <PillContent state={state()} level={level()} external />
      </Show>
    </div>
  )
}
