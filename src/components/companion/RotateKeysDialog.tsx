import { Component, Show, createSignal } from 'solid-js'
import { KeyRound, Loader2, AlertTriangle } from 'lucide-solid'
import { Dialog } from '../Dialog'
import * as ipc from '../../lib/ipc'
import { addToast } from '../../store/ui'

interface Props {
  open: boolean
  onClose: () => void
  onRotated?: () => void
}

export const RotateKeysDialog: Component<Props> = (props) => {
  const [busy, setBusy] = createSignal(false)

  const rotate = async () => {
    setBusy(true)
    try {
      await ipc.companionRotateIdentity()
      addToast('Identity rotated', 'success')
      props.onRotated?.()
      props.onClose()
    } catch (e) {
      addToast(`Rotation failed: ${e}`, 'error')
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={props.open} onClose={props.onClose} width="22rem">
      <div class="flex items-center gap-2 mb-3">
        <KeyRound size={16} class="text-accent" />
        <h2 class="text-sm font-semibold text-text-primary">Rotate identity keys</h2>
      </div>

      <div class="flex items-start gap-2 p-3 mb-4 rounded-lg bg-amber-500/10 ring-1 ring-amber-500/20 text-xs text-amber-300">
        <AlertTriangle size={14} class="shrink-0 mt-0.5" />
        <div>
          The relay will accept the new key for 48 hours, after which the old
          one is rejected. Pair every active phone again before then.
        </div>
      </div>

      <div class="flex items-center justify-end gap-2">
        <button
          class="px-3 py-1.5 rounded-lg text-xs text-text-muted hover:text-text-primary"
          onClick={props.onClose}
          disabled={busy()}
        >
          Cancel
        </button>
        <button
          class="flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs bg-accent/15 text-accent ring-1 ring-accent/30 hover:bg-accent/25 transition-colors disabled:opacity-50"
          onClick={rotate}
          disabled={busy()}
        >
          <Show when={busy()}>
            <Loader2 size={12} class="animate-spin" />
          </Show>
          Rotate keys
        </button>
      </div>
    </Dialog>
  )
}
