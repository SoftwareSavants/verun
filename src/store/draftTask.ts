import { produce } from 'solid-js/store'
import type { AccountSelection, AgentType, AttachmentRef } from '../types'
import * as ipc from '../lib/ipc'
import { setTasks } from './tasks'
import { clearDraft, saveDraftAttachments, saveDraftMessage } from './sessionDrafts'
import { setSessions, setOutputItems, sendMessage, updateSessionModel } from './sessions'
import { isSetupRunning, queueMessage, setupFailed } from './setup'
import { sessionViewMode, setSessionViewMode, claudeDefaultViewMode } from './sessionViewMode'
import { firstPromptTarget, setPendingTerminalPrompt } from '../lib/terminalMode'
import { selectedTaskId, setSelectedTaskId, setSelectedProjectId, setSelectedSessionIdForTask, setShowArchived, addToast } from './ui'

export interface DraftTaskInput {
  projectId: string
  baseBranch: string
  agentType: AgentType
  model?: string
  directory?: string
  /** The account the task's first session runs on. The project's when left out. */
  account?: AccountSelection
  message: string
  attachments?: AttachmentRef[]
  /** Claude only: chat or terminal for this task's first session. Default view when left out. */
  viewMode?: 'ui' | 'terminal'
}

export async function startDraftTask(input: DraftTaskInput) {
  const previousSelection = selectedTaskId()
  const { task, session } = await ipc.createTask(input.projectId, input.baseBranch, input.agentType, input.directory, input.account)
  setTasks(prev => [task, ...prev.filter(t => t.id !== task.id)])
  setSessions(produce(s => { if (!s.some(row => row.id === session.id)) s.push(session) }))
  setOutputItems(session.id, [])
  if (input.model) updateSessionModel(session.id, input.model)
  // Retain the prompt and attachments if setup or the agent fails to start.
  saveDraftMessage(session.id, input.message)
  if (input.attachments?.length) saveDraftAttachments(session.id, input.attachments)
  const selectTask = () => {
    if (selectedTaskId() !== previousSelection) return
    setSelectedProjectId(task.projectId)
    setSelectedTaskId(task.id)
    setSelectedSessionIdForTask(task.id, session.id)
    setShowArchived(false)
  }
  if (input.viewMode && input.viewMode !== claudeDefaultViewMode()) setSessionViewMode(session.id, input.viewMode)
  if (setupFailed(task.id)) { selectTask(); return }
  // Terminal view: the terminal starts Claude with the prompt when it opens.
  if (firstPromptTarget(input.agentType, sessionViewMode(session.id)) === 'terminal') {
    setPendingTerminalPrompt(session.id, input.message)
    clearDraft(session.id)
    selectTask()
    return
  }
  if (isSetupRunning(task.id)) {
    queueMessage(task.id, { sessionId: session.id, message: input.message, attachments: input.attachments, model: input.model })
    clearDraft(session.id)
    selectTask()
    return
  }
  try {
    // false: the session's account stopped the send and sendMessage has said so
    // with its toast. The agent did not start, so the prompt stays, as when it
    // fails below.
    if (await sendMessage(session.id, input.message, input.attachments, input.model)) {
      clearDraft(session.id)
    }
  } catch (error) {
    // Creation succeeded: never create a duplicate task when sending fails.
    addToast(`Task created, but the agent could not start: ${String(error)}`, 'error')
  }
  selectTask()
}
