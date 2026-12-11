import { Component, createSignal, createEffect, on, onCleanup, Show } from 'solid-js'
import { Dialog } from './Dialog'
import { CodeTextarea } from './CodeTextarea'
import { PathAutocomplete } from './PathAutocomplete'
import { Select } from './Select'
import { Toggle } from './Toggle'
import { ChevronDown, ChevronRight, Loader2, Sparkles } from 'lucide-solid'
import { addProject, updateHooks } from '../store/projects'
import { createTask } from '../store/tasks'
import { sendMessage, setSessions, setOutputItems } from '../store/sessions'
import { addToast, setSelectedProjectId, setSelectedTaskId, setSelectedSessionIdForTask, setShowSettings } from '../store/ui'
import { groupState, moveProject } from '../store/projectGroups'
import { AUTODETECT_PROMPT } from '../lib/autodetect-prompt'
import { toastError } from '../lib/accountErrors'
import { produce } from 'solid-js/store'
import * as ipc from '../lib/ipc'
import type { Project } from '../types'

const LAST_DIR_KEY = 'verun:lastProjectDir'

function loadInitialFolder(): string {
  try {
    const saved = localStorage.getItem(LAST_DIR_KEY)
    if (saved) return saved.endsWith('/') ? saved : `${saved}/`
  } catch { /* ignore */ }
  return '~/'
}

function saveParentDir(repoPath: string) {
  try {
    const clean = repoPath.replace(/\/+$/, '')
    const idx = clean.lastIndexOf('/')
    if (idx > 0) {
      localStorage.setItem(LAST_DIR_KEY, `${clean.slice(0, idx)}/`)
    }
  } catch { /* ignore */ }
}

function normalizeRepoPath(raw: string): string {
  const trimmed = raw.trim()
  if (trimmed === '/' || trimmed === '~' || trimmed === '~/') return trimmed
  return trimmed.replace(/\/+$/, '')
}

interface Props {
  open: boolean
  repoPath: string | null
  existingProject?: Project | null
  onClose: () => void
  onAdded: (projectId: string) => void
}

export const AddProjectDialog: Component<Props> = (props) => {
  const [folderPath, setFolderPath] = createSignal('')
  const [setupHook, setSetupHook] = createSignal('')
  const [destroyHook, setDestroyHook] = createSignal('')
  const [startCommand, setStartCommand] = createSignal('')
  const [autoStart, setAutoStart] = createSignal(false)
  const [selectedGroup, setSelectedGroup] = createSignal('ungrouped')
  const [showDestroy, setShowDestroy] = createSignal(false)
  const [adding, setAdding] = createSignal(false)
  const [autoDetecting, setAutoDetecting] = createSignal(false)
  const [hasConfig, setHasConfig] = createSignal(false)

  // Seed inputs whenever the dialog opens or its target path/project changes.
  createEffect(on(() => [props.open, props.repoPath, props.existingProject] as const, ([open, repoPath, existing]) => {
    if (!open) return
    if (existing) {
      setFolderPath(existing.repoPath)
      setSetupHook(existing.setupHook || '')
      setDestroyHook(existing.destroyHook || '')
      setStartCommand(existing.startCommand || '')
      setAutoStart(!!existing.autoStart)
      setShowDestroy(!!existing.destroyHook)
      setHasConfig(!!(existing.setupHook || existing.destroyHook || existing.startCommand))
    } else {
      setFolderPath(repoPath ?? loadInitialFolder())
      setSetupHook('')
      setDestroyHook('')
      setStartCommand('')
      setAutoStart(false)
      setSelectedGroup('ungrouped')
      setShowDestroy(false)
      setHasConfig(false)
    }
  }))

  const effectivePath = () => {
    if (props.existingProject) return props.existingProject.repoPath
    const p = normalizeRepoPath(folderPath())
    if (!p || p === '~' || p === '~/') return null
    return p
  }

  // Pre-populate scripts from .verun.json when pointing at a folder (debounced while typing).
  createEffect(on(effectivePath, (path) => {
    if (!props.open || !path) {
      setHasConfig(false)
      return
    }
    let cancelled = false
    const timer = setTimeout(() => {
      ipc.readTextFile(`${path}/.verun.json`).then((content) => {
        if (cancelled) return
        try {
          const config = JSON.parse(content)
          const hasAny = !!(config.hooks?.setup || config.hooks?.destroy || config.startCommand)
          if (config.hooks?.setup) setSetupHook(config.hooks.setup)
          if (config.hooks?.destroy) {
            setDestroyHook(config.hooks.destroy)
            setShowDestroy(true)
          }
          if (config.startCommand) setStartCommand(config.startCommand)
          setHasConfig(hasAny)
        } catch {
          setHasConfig(false)
        }
      }).catch(() => {
        if (!cancelled && !props.existingProject) setHasConfig(false)
      })
    }, props.existingProject ? 0 : 120)
    onCleanup(() => {
      cancelled = true
      clearTimeout(timer)
    })
  }))

  const projectName = () => {
    if (props.existingProject) return props.existingProject.name
    const p = effectivePath()
    if (!p) return ''
    const parts = p.split('/')
    return parts[parts.length - 1] || ''
  }

  const handleAutoDetect = async () => {
    const path = effectivePath()
    if (!path) return
    setAutoDetecting(true)
    try {
      const project = props.existingProject ?? await addProject(path)
      if (!props.existingProject) {
        saveParentDir(project.repoPath)
        if (selectedGroup() !== 'ungrouped') {
          try { moveProject(project.id, selectedGroup()) } catch { /* ignore */ }
        }
      }
      setSelectedProjectId(project.id)

      const { task, session } = await createTask(project.id)
      setSessions(produce((s: any[]) => s.push(session)))
      setOutputItems(session.id, [])

      setSelectedTaskId(task.id)
      setSelectedSessionIdForTask(task.id, session.id)
      setShowSettings(false)
      handleClose()

      const prompt = AUTODETECT_PROMPT
        .replace('{REPO_PATH}', project.repoPath)
        .replace('{PROJECT_NAME}', project.name)
      if (await sendMessage(session.id, prompt)) {
        addToast('Hooks will be saved automatically when analysis completes', 'success')
      }
    } catch (e) {
      toastError(e)
    } finally {
      setAutoDetecting(false)
    }
  }

  const handleAdd = async () => {
    const path = effectivePath()
    if (!path) return
    setAdding(true)
    try {
      const project = props.existingProject ?? await addProject(path)
      if (!props.existingProject) {
        saveParentDir(project.repoPath)
        if (selectedGroup() !== 'ungrouped') {
          try { moveProject(project.id, selectedGroup()) } catch { /* ignore */ }
        }
      }
      await updateHooks(project.id, setupHook(), destroyHook(), startCommand(), autoStart())
      addToast(
        props.existingProject ? `Saved scripts for ${project.name}` : `Added ${project.name}`,
        'success',
      )
      props.onAdded(project.id)
      handleClose()
    } catch (e) {
      addToast(String(e), 'error')
    } finally {
      setAdding(false)
    }
  }

  const handleClose = () => {
    setFolderPath('')
    setSetupHook('')
    setDestroyHook('')
    setStartCommand('')
    setAutoStart(false)
    setSelectedGroup('ungrouped')
    setShowDestroy(false)
    setHasConfig(false)
    props.onClose()
  }

  return (
    <Dialog open={props.open} onClose={handleClose} width="30rem">
      <div class="mb-4">
        <h2 class="text-base font-semibold text-text-primary">
          {props.existingProject ? `Set up ${props.existingProject.name}` : 'Add Project'}
        </h2>
        <Show
          when={props.existingProject}
          fallback={
            <p class="text-[11px] text-text-dim mt-0.5">
              Pick a git folder and optionally configure startup scripts in one step.
            </p>
          }
        >
          <p class="text-xs text-text-dim mt-0.5 truncate font-mono" title={effectivePath() ?? ''}>
            {effectivePath()}
          </p>
        </Show>
      </div>

      {/* Fast keyboard folder picker (replaces slow Finder first-step) */}
      <Show when={!props.existingProject}>
        <div class="mb-4">
          <div class="flex items-center justify-between mb-1">
            <label class="block text-xs text-text-muted">Folder</label>
            <Show when={projectName()}>
              <span class="text-[11px] text-text-dim font-mono truncate max-w-52">{projectName()}</span>
            </Show>
          </div>
          <PathAutocomplete
            value={folderPath()}
            onChange={setFolderPath}
            placeholder="~/path/to/repo"
            allowCreate={false}
            autoFocus
          />
        </div>
      </Show>

      {/* Optional group assignment when the user has project groups */}
      <Show when={!props.existingProject && groupState().groups.length > 0}>
        <div class="mb-4">
          <Select
            label="Group"
            value={selectedGroup()}
            onChange={setSelectedGroup}
            options={[
              { value: 'ungrouped', label: 'Ungrouped' },
              ...groupState().groups.map((g) => ({ value: g.id, label: g.name })),
            ]}
          />
        </div>
      </Show>

      {/* Scripts & startup — compact single-step section */}
      <div class="space-y-3 pt-3 border-t-1 border-t-solid border-t-outline/8">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0">
            <span class="text-xs font-medium text-text-secondary">Scripts</span>
            <Show when={hasConfig()}>
              <span class="text-[10px] px-1.5 py-0.5 rounded bg-accent/15 text-accent font-medium">
                .verun.json
              </span>
            </Show>
          </div>
          <Show when={!hasConfig()}>
            <button
              type="button"
              class="flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-accent bg-accent/10 hover:bg-accent/20 transition-colors disabled:opacity-40 shrink-0"
              onClick={handleAutoDetect}
              disabled={autoDetecting() || !effectivePath()}
              title="Creates a task that analyzes your repo and generates scripts automatically"
            >
              <Show when={autoDetecting()} fallback={<Sparkles size={11} />}>
                <Loader2 size={11} class="animate-spin" />
              </Show>
              Detect
            </button>
          </Show>
        </div>

        <div>
          <label class="block text-xs text-text-muted mb-1">Start command</label>
          <CodeTextarea
            value={startCommand()}
            onInput={setStartCommand}
            onSave={handleAdd}
            placeholder="pnpm dev"
            minRows={1}
            maxRows={3}
          />
          <div class="flex items-center justify-between mt-1.5">
            <span class="text-[11px] text-text-dim">Auto-start on new tasks</span>
            <Toggle checked={autoStart()} onChange={setAutoStart} />
          </div>
        </div>

        <div>
          <label class="block text-xs text-text-muted mb-1">Setup script</label>
          <CodeTextarea
            value={setupHook()}
            onInput={setSetupHook}
            onSave={handleAdd}
            placeholder='cp "$VERUN_REPO_PATH/.env" .env && pnpm install'
            minRows={2}
            maxRows={5}
          />
        </div>

        <div>
          <button
            type="button"
            class="flex items-center gap-1 text-[11px] text-text-dim hover:text-text-secondary transition-colors"
            onClick={() => setShowDestroy(!showDestroy())}
          >
            <Show when={showDestroy()} fallback={<ChevronRight size={12} />}>
              <ChevronDown size={12} />
            </Show>
            Destroy script
          </button>
          <Show when={showDestroy()}>
            <div class="mt-1.5">
              <CodeTextarea
                value={destroyHook()}
                onInput={setDestroyHook}
                onSave={handleAdd}
                placeholder="cleanup commands before deleting worktree"
                minRows={1}
                maxRows={4}
              />
            </div>
          </Show>
        </div>
      </div>

      <div class="flex justify-end gap-2 mt-5">
        <button class="btn-ghost text-xs" onClick={handleClose}>Cancel</button>
        <button
          class="btn-primary text-xs px-4 py-1.5 disabled:opacity-40"
          onClick={handleAdd}
          disabled={adding() || !effectivePath()}
        >
          <Show when={adding()} fallback={props.existingProject ? 'Save' : 'Add Project'}>
            <Loader2 size={12} class="animate-spin mr-1" />
            {props.existingProject ? 'Saving...' : 'Adding...'}
          </Show>
        </button>
      </div>
    </Dialog>
  )
}
