import { Component, Show, createSignal, createEffect, onCleanup } from 'solid-js'
import { Loader2, Smartphone, Copy, Check } from 'lucide-solid'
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
      setQr(result)
    } catch (e) {
      addToast(`Pairing failed: ${e}`, 'error')
      props.onClose()
    } finally {
      setLoading(false)
    }
  }

  createEffect(() => {
    if (props.open && !qr()) startPairing()
  })

  createEffect(() => {
    const current = qr()
    if (!current) return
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
    if (!current) return
    let stopped = false
    const id = setInterval(async () => {
      if (stopped) return
      try {
        const device = await ipc.companionPollPairing(current.pairSessionId)
        if (device) {
          stopped = true
          addToast(`Paired with ${device.name}`, 'success')
          props.onPaired?.()
          setQr(null)
          props.onClose()
        }
      } catch (e) {
        // Silent on transient errors; the user can cancel manually.
        // A 410 (expired) bubbles up; surface it once.
        const msg = String(e)
        if (msg.includes('expired') || msg.includes('not_found')) {
          stopped = true
          addToast(`Pairing expired`, 'error')
          setQr(null)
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
    if (current) {
      try { await ipc.companionCancelPairing(current.pairSessionId) } catch {}
    }
    setQr(null)
    setCopied(false)
    props.onClose()
  }

  const copyUrl = async () => {
    const current = qr()
    if (!current) return
    await navigator.clipboard.writeText(current.url)
    setCopied(true)
    setTimeout(() => setCopied(false), 1500)
  }

  return (
    <Dialog open={props.open} onClose={handleClose} width="24rem">
      <div class="flex items-center gap-2 mb-4">
        <Smartphone size={16} class="text-accent" />
        <h2 class="text-sm font-semibold text-text-primary">Pair a phone</h2>
      </div>

      <Show when={!loading() && qr()} fallback={
        <div class="flex items-center justify-center py-12">
          <Loader2 size={24} class="text-text-dim animate-spin" />
        </div>
      }>
        <div class="text-xs text-text-dim mb-3">
          Scan with the Verun mobile app. The code expires in {remaining()}s.
        </div>

        <div class="flex items-center justify-center bg-white rounded-lg p-3 mb-4 ring-1 ring-white/10">
          <div
            class="w-64 h-64"
            innerHTML={qr()!.svg}
          />
        </div>

        <button
          class="w-full flex items-center justify-center gap-2 px-3 py-1.5 rounded-lg text-xs bg-surface-2 ring-1 ring-white/8 hover:ring-accent/40 text-text-muted hover:text-text-secondary transition-colors mb-1"
          onClick={copyUrl}
        >
          <Show when={copied()} fallback={<Copy size={12} />}>
            <Check size={12} class="text-accent" />
          </Show>
          {copied() ? 'Copied' : 'Copy pairing URL'}
        </button>
      </Show>
    </Dialog>
  )
}
