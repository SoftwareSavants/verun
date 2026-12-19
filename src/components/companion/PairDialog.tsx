import { Component, Show, createSignal, createEffect, on, onCleanup } from 'solid-js'
import { Loader2, Smartphone, Copy, Check, X } from 'lucide-solid'
import { Dialog } from '../Dialog'
import * as ipc from '../../lib/ipc'
import { addToast } from '../../store/ui'

interface Props {
  open: boolean
  onClose: () => void
  onPaired?: () => void
}

export const PairDialog: Component<Props> = (props) => {
  const [qr, setQr] = createSignal<ipc.CompanionQr | null>(null)
  const [loading, setLoading] = createSignal(false)
  const [copied, setCopied] = createSignal(false)
  const [remaining, setRemaining] = createSignal(0)

  const startPairing = async () => {
    setLoading(true)
    try {
      const result = await ipc.companionStartPairing()
      if (!props.open) {
        void ipc.companionCancelPairing(result.pairSessionId).catch(() => {})
        return
      }
      setQr(result)
    } catch (e) {
      addToast(`Pairing failed: ${e}`, 'error')
      props.onClose()
    } finally {
      setLoading(false)
    }
  }

  // Only start a pairing session when `open` transitions to true, and clear on close.
  createEffect(
    on(
      () => props.open,
      (isOpen) => {
        if (isOpen) {
          void startPairing()
        } else {
          setQr(null)
          setCopied(false)
        }
      },
    ),
  )

  createEffect(() => {
    const current = qr()
    if (!current || !props.open) return
    const tick = () => {
      const left = Math.max(0, Math.ceil((current.expiresAt - Date.now()) / 1000))
      setRemaining(left)
    }
    tick()
    const id = setInterval(tick, 1000)
    onCleanup(() => clearInterval(id))
  })

  // Poll the relay until the phone completes the handshake; the desktop
  // call returns null until msg1 lands. Stop on success, expiry, or close.
  createEffect(() => {
    const current = qr()
    if (!current || !props.open) return
    let stopped = false
    const id = setInterval(async () => {
      if (stopped) return
      try {
        const device = await ipc.companionPollPairing(current.pairSessionId)
        if (device) {
          stopped = true
          addToast(`Paired with ${device.name}`, 'success')
          props.onPaired?.()
          props.onClose()
        }
      } catch (e) {
        const msg = String(e)
        if (msg.includes('expired') || msg.includes('not_found')) {
          stopped = true
          addToast('Pairing expired', 'error')
          props.onClose()
        }
      }
    }, 1500)
    onCleanup(() => {
      stopped = true
      clearInterval(id)
    })
  })

  const handleClose = async () => {
    const current = qr()
    props.onClose()
    if (current) {
      try {
        await ipc.companionCancelPairing(current.pairSessionId)
      } catch {
        /* ignore */
      }
    }
  }

  const copyUrl = async () => {
    const current = qr()
    if (!current) return
    await navigator.clipboard.writeText(current.url)
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  const formattedRemaining = () => {
    const s = remaining()
    const m = Math.floor(s / 60)
    const sec = s % 60
    return `${m}:${sec.toString().padStart(2, '0')}`
  }

  return (
    <Dialog open={props.open} onClose={handleClose} width="22rem">
      <div class="flex items-center justify-between mb-3">
        <div class="flex items-center gap-2">
          <Smartphone size={15} class="text-accent" />
          <h2 class="text-sm font-semibold text-text-primary">Pair a phone</h2>
        </div>
        <button
          onClick={handleClose}
          class="p-1 rounded-md text-text-dim hover:text-text-primary hover:bg-surface-3 transition-colors"
          aria-label="Close"
        >
          <X size={14} />
        </button>
      </div>

      <Show
        when={!loading() && qr()}
        fallback={
          <div class="flex flex-col items-center justify-center py-16 gap-2">
            <Loader2 size={22} class="text-text-dim animate-spin" />
            <span class="text-xs text-text-dim">Generating pairing code…</span>
          </div>
        }
      >
        <p class="text-xs text-text-dim mb-4 leading-relaxed">
          Scan with the Verun mobile app. Expires in{' '}
          <span class="font-mono text-text-secondary">{formattedRemaining()}</span>.
        </p>

        <div class="flex items-center justify-center mb-4">
          <div class="bg-white rounded-xl p-4 ring-1 ring-border shadow-sm">
            <div
              class="w-52 h-52 [&>svg]:w-full [&>svg]:h-full [&>svg]:block"
              innerHTML={qr()!.svg}
            />
          </div>
        </div>

        <button
          class="w-full flex items-center justify-center gap-2 px-3 py-2 rounded-lg text-xs font-medium bg-surface-1 border border-border hover:border-border-active text-text-secondary hover:text-text-primary transition-colors"
          onClick={copyUrl}
        >
          <Show when={copied()} fallback={<Copy size={13} />}>
            <Check size={13} class="text-accent" />
          </Show>
          {copied() ? 'Copied pairing URL' : 'Copy pairing URL'}
        </button>
      </Show>
    </Dialog>
  )
}
