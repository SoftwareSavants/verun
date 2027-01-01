import { Component, Show, createSignal, onCleanup, onMount } from 'solid-js'
import { listen } from '@tauri-apps/api/event'
import { KeyRound, QrCode, Smartphone } from 'lucide-solid'
import * as ipc from '../../lib/ipc'
import { addToast } from '../../store/ui'
import { Toggle } from '../Toggle'
import { ConnectionChip } from './ConnectionChip'
import { PairDialog } from './PairDialog'
import { PairedDevicesList } from './PairedDevicesList'
import { RotateKeysDialog } from './RotateKeysDialog'

export const CompanionSettings: Component = () => {
  const [status, setStatus] = createSignal<ipc.CompanionStatus | null>(null)
  const [relayUrl, setRelayUrl] = createSignal('')
  const [savingUrl, setSavingUrl] = createSignal(false)
  const [pairOpen, setPairOpen] = createSignal(false)
  const [rotateOpen, setRotateOpen] = createSignal(false)
  const [refreshToken, setRefreshToken] = createSignal(0)

  const loadStatus = async () => {
    try {
      const s = await ipc.companionGetStatus()
      setStatus(s)
      setRelayUrl(s.relayUrl)
    } catch {
      /* ignore when companion state is unavailable */
    }
  }

  onMount(() => {
    void loadStatus()
    let unlisten: (() => void) | undefined
    void listen<ipc.CompanionStatus>('companion-status', (ev) => {
      setStatus(ev.payload)
    }).then((fn) => {
      unlisten = fn
    })
    onCleanup(() => unlisten?.())
  })

  const toggleEnabled = async (enabled: boolean) => {
    try {
      await ipc.companionSetEnabled(enabled)
      await loadStatus()
    } catch (e) {
      addToast(String(e), 'error')
    }
  }

  const saveRelayUrl = async () => {
    const trimmed = relayUrl().trim()
    if (!trimmed) return
    setSavingUrl(true)
    try {
      await ipc.companionSetRelayUrl(trimmed)
      addToast('Relay URL updated', 'success')
    } catch (e) {
      addToast(String(e), 'error')
    } finally {
      setSavingUrl(false)
    }
  }

  return (
    <div class="space-y-6">
      <div class="flex items-center justify-between">
        <div>
          <div class="flex items-center gap-2">
            <span class="text-sm text-text-primary">Enable mobile companion</span>
            <Show when={status()}>
              {(s) => <ConnectionChip enabled={s().enabled} connected={s().connected} />}
            </Show>
          </div>
          <div class="text-xs text-text-dim mt-0.5">
            Connect to the Verun mobile app over your local network or a relay, end-to-end encrypted
          </div>
        </div>
        <Toggle checked={status()?.enabled ?? false} onChange={toggleEnabled} />
      </div>

      <div>
        <div class="text-xs font-medium text-text-secondary mb-1.5">Relay URL</div>
        <div class="flex items-center gap-2">
          <input
            type="text"
            value={relayUrl()}
            onInput={(e) => setRelayUrl(e.currentTarget.value)}
            placeholder="https://relay.verun.dev"
            class="flex-1 px-2.5 py-1.5 rounded-lg text-xs bg-surface-2 text-text-primary border border-border focus:border-accent outline-none font-mono"
          />
          <button
            class="px-3 py-1.5 rounded-lg text-xs bg-surface-2 text-text-secondary border border-border hover:border-border-active disabled:opacity-50"
            onClick={saveRelayUrl}
            disabled={savingUrl() || relayUrl().trim() === (status()?.relayUrl ?? '')}
          >
            Save
          </button>
        </div>
      </div>

      <div>
        <div class="flex items-center justify-between mb-2">
          <div class="flex items-center gap-1.5 text-xs font-medium text-text-secondary">
            <Smartphone size={13} />
            <span>Paired devices</span>
          </div>
          <div class="flex items-center gap-2">
            <button
              class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs bg-surface-2 text-text-muted hover:text-text-primary border border-border hover:border-border-active transition-colors"
              onClick={() => setRotateOpen(true)}
            >
              <KeyRound size={12} />
              Rotate keys
            </button>
            <button
              class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-xs bg-accent/15 text-accent border border-accent/30 hover:bg-accent/25 transition-colors"
              onClick={() => setPairOpen(true)}
            >
              <QrCode size={12} />
              Pair phone
            </button>
          </div>
        </div>

        <PairedDevicesList
          refreshToken={refreshToken()}
          onRevoked={() => void loadStatus()}
        />
      </div>

      <Show when={status()?.deviceId}>
        {(id) => (
          <div class="text-[11px] text-text-dim font-mono">
            Desktop ID: {id()}
          </div>
        )}
      </Show>

      <PairDialog
        open={pairOpen()}
        onClose={() => setPairOpen(false)}
        onPaired={() => {
          setRefreshToken((n) => n + 1)
          if (!status()?.enabled) {
            void toggleEnabled(true)
          } else {
            void loadStatus()
          }
        }}
      />

      <RotateKeysDialog
        open={rotateOpen()}
        onClose={() => setRotateOpen(false)}
        onRotated={() => void loadStatus()}
      />
    </div>
  )
}
