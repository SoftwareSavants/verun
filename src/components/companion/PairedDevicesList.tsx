import { Component, For, Show, createResource, createSignal } from 'solid-js'
import { Trash2, Smartphone, Loader2 } from 'lucide-solid'
import * as ipc from '../../lib/ipc'
import { addToast } from '../../store/ui'

interface Props {
  refreshToken: number
  onRevoked?: () => void
}

export const PairedDevicesList: Component<Props> = (props) => {
  const [devices, { refetch }] = createResource(
    () => props.refreshToken,
    () => ipc.companionListDevices(),
  )
  const [confirmingId, setConfirmingId] = createSignal<string | null>(null)
  const [revokingId, setRevokingId] = createSignal<string | null>(null)

  const revoke = async (id: string, name: string) => {
    setRevokingId(id)
    try {
      await ipc.companionRevokeDevice(id)
      await refetch()
      props.onRevoked?.()
      addToast(`Revoked ${name}`, 'success')
    } catch (e) {
      addToast(String(e), 'error')
    } finally {
      setRevokingId(null)
      setConfirmingId(null)
    }
  }

  const formatRelative = (ts: number) => {
    const diff = Date.now() - ts
    const mins = Math.floor(diff / 60_000)
    if (mins < 1) return 'just now'
    if (mins < 60) return `${mins}m ago`
    const hrs = Math.floor(mins / 60)
    if (hrs < 24) return `${hrs}h ago`
    const days = Math.floor(hrs / 24)
    return `${days}d ago`
  }

  return (
    <Show when={!devices.loading} fallback={
      <div class="flex items-center gap-2 text-xs text-text-dim py-3">
        <Loader2 size={12} class="animate-spin" />
        Loading paired devices...
      </div>
    }>
      <Show when={(devices() ?? []).length > 0} fallback={
        <div class="text-xs text-text-dim py-3">No paired devices yet.</div>
      }>
        <ul class="space-y-1.5">
          <For each={devices()}>
            {(d) => (
              <li class="flex items-center gap-3 px-3 py-2 rounded-lg bg-surface-2 ring-1 ring-white/5">
                <Smartphone size={14} class="text-text-dim shrink-0" />
                <div class="flex-1 min-w-0">
                  <div class="text-xs text-text-primary truncate">{d.name}</div>
                  <div class="text-[10px] text-text-dim">
                    {d.platform} &middot; paired {formatRelative(d.pairedAt)}
                  </div>
                </div>
                <Show
                  when={confirmingId() === d.id}
                  fallback={
                    <button
                      class="p-1.5 rounded-md text-text-dim hover:text-red-400 hover:bg-surface-3 transition-colors"
                      onClick={() => setConfirmingId(d.id)}
                      title="Revoke pairing"
                    >
                      <Trash2 size={12} />
                    </button>
                  }
                >
                  <div class="flex items-center gap-1">
                    <button
                      class="px-2 py-1 rounded-md text-[10px] uppercase tracking-wider bg-red-500/15 text-red-400 ring-1 ring-red-500/30 hover:bg-red-500/25 transition-colors disabled:opacity-50"
                      onClick={() => revoke(d.id, d.name)}
                      disabled={revokingId() === d.id}
                    >
                      <Show when={revokingId() === d.id} fallback={<>Confirm revoke</>}>
                        <Loader2 size={10} class="animate-spin inline" />
                      </Show>
                    </button>
                    <button
                      class="px-2 py-1 rounded-md text-[10px] uppercase tracking-wider text-text-dim hover:text-text-secondary"
                      onClick={() => setConfirmingId(null)}
                    >
                      Cancel
                    </button>
                  </div>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </Show>
  )
}
