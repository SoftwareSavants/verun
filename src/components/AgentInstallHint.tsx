import { Component, Show, createSignal } from 'solid-js'
import { Check, Copy, ExternalLink, RefreshCw } from 'lucide-solid'
import { openUrl } from '@tauri-apps/plugin-opener'
import { agentIcon } from '../lib/agents'
import * as ipc from '../lib/ipc'
import type { AgentInfo } from '../types'
import SvgIcon from './SvgIcon'

interface Props {
  agent: AgentInfo
  variant?: 'panel' | 'inline'
}

/**
 * Install instructions for an agent CLI that isn't detected on PATH yet:
 * shows the copyable install command, docs link, and a Re-check action.
 */
export const AgentInstallHint: Component<Props> = (props) => {
  const [copied, setCopied] = createSignal(false)
  const [checking, setChecking] = createSignal(false)

  const copyCommand = async () => {
    if (!props.agent.installHint) return
    try {
      await navigator.clipboard.writeText(props.agent.installHint)
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    } catch { /* clipboard unavailable */ }
  }

  const recheck = async () => {
    setChecking(true)
    try {
      await ipc.refreshAgents()
    } catch { /* best effort */ } finally {
      setTimeout(() => setChecking(false), 400)
    }
  }

  const openDocs = () => {
    if (!props.agent.docsUrl) return
    void openUrl(props.agent.docsUrl).catch(() => {})
  }

  return (
    <Show
      when={props.variant === 'inline'}
      fallback={
        <div class="flex-1 flex flex-col justify-center px-5 py-4 gap-3">
          <div class="flex items-center gap-2">
            <SvgIcon svg={agentIcon(props.agent.id)} size={15} class="opacity-70 shrink-0" />
            <span class="text-xs font-medium text-text-primary">{props.agent.name}</span>
            <span class="text-[10px] px-1.5 py-0.5 rounded bg-surface-2 ring-1 ring-outline/8 text-text-dim">
              Not installed
            </span>
          </div>
          <p class="text-[11px] text-text-muted leading-relaxed">
            Install the {props.agent.name} CLI to start sessions with it in Verun.
          </p>
          <Show when={props.agent.installHint}>
            <div class="flex items-center gap-1.5 rounded-md bg-surface-0 ring-1 ring-outline/10 px-2.5 py-2">
              <code class="flex-1 min-w-0 text-[11px] font-mono text-text-secondary break-all select-text">
                {props.agent.installHint}
              </code>
              <button
                type="button"
                aria-label={`Copy ${props.agent.name} install command`}
                title="Copy install command"
                class="shrink-0 p-1 rounded text-text-dim hover:text-text-primary hover:bg-surface-2 transition-colors"
                onClick={() => void copyCommand()}
              >
                <Show when={copied()} fallback={<Copy size={12} />}>
                  <Check size={12} class="text-accent" />
                </Show>
              </button>
            </div>
          </Show>
          <div class="flex items-center gap-2 pt-0.5">
            <button
              type="button"
              class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md text-[11px] font-medium bg-surface-2 text-text-secondary hover:bg-surface-3 hover:text-text-primary transition-colors"
              onClick={() => void recheck()}
            >
              <RefreshCw size={11} class={checking() ? 'animate-spin' : ''} />
              Re-check
            </button>
            <Show when={props.agent.docsUrl}>
              <button
                type="button"
                class="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-[11px] text-text-muted hover:text-text-primary hover:bg-surface-2 transition-colors"
                onClick={openDocs}
              >
                Docs
                <ExternalLink size={10} />
              </button>
            </Show>
          </div>
        </div>
      }
    >
      <div class="rounded-lg bg-surface-1 ring-1 ring-outline/8 px-3 py-2.5 flex items-center justify-between gap-3">
        <div class="min-w-0 flex-1">
          <Show
            when={props.agent.installHint}
            fallback={<span class="text-xs text-text-dim">Install the {props.agent.name} CLI to configure accounts.</span>}
          >
            <code class="block text-xs font-mono text-text-secondary break-all select-text">
              {props.agent.installHint}
            </code>
          </Show>
        </div>
        <div class="flex items-center gap-1 shrink-0">
          <Show when={props.agent.installHint}>
            <button
              type="button"
              aria-label={`Copy ${props.agent.name} install command`}
              title="Copy install command"
              class="px-2 py-1 rounded-md text-xs text-text-muted hover:text-text-secondary hover:bg-surface-3 transition-colors inline-flex items-center gap-1"
              onClick={() => void copyCommand()}
            >
              <Show when={copied()} fallback={<Copy size={11} />}>
                <Check size={11} class="text-accent" />
              </Show>
              {copied() ? 'Copied' : 'Copy'}
            </button>
          </Show>
          <Show when={props.agent.docsUrl}>
            <button
              type="button"
              class="px-2 py-1 rounded-md text-xs text-text-muted hover:text-text-secondary hover:bg-surface-3 transition-colors inline-flex items-center gap-1"
              onClick={openDocs}
            >
              Docs
              <ExternalLink size={10} />
            </button>
          </Show>
          <button
            type="button"
            class="px-2 py-1 rounded-md text-xs text-text-muted hover:text-text-secondary hover:bg-surface-3 transition-colors inline-flex items-center gap-1"
            onClick={() => void recheck()}
          >
            <RefreshCw size={11} class={checking() ? 'animate-spin' : ''} />
            Re-check
          </button>
        </div>
      </div>
    </Show>
  )
}
