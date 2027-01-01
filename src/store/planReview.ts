import { createStore, produce } from 'solid-js/store'

/** What the user made of a session's plan so far. */
export interface PlanReview {
  /** As the agent wrote it. */
  received: string
  /** With the user's edits. */
  edited: string
  /** The plan before this one, when this one answers a request for changes. */
  previous?: string
}

const [notes, setNotes] = createStore<Record<string, string>>({})
const [reviews, setReviews] = createStore<Record<string, PlanReview>>({})
// The plan changes were asked for, per session, until its next one arrives.
const sentBack = new Map<string, string>()

export function planReview(sessionId: string | null | undefined): PlanReview | undefined {
  return sessionId ? reviews[sessionId] : undefined
}

/** What comments on a session's plan are kept under. */
export const planDocKey = (sessionId: string) => `__plan__:${sessionId}`

/** What the user is typing next to the plan. */
export const planNote = (sessionId: string) => notes[sessionId] ?? ''
export const setPlanNote = (sessionId: string, note: string) => setNotes(sessionId, note)

/** The same plan shown again, or read back with the user's edits, keeps them. */
export function receivePlan(sessionId: string, plan: string) {
  const shown = reviews[sessionId]
  if (shown && (shown.received === plan || shown.edited === plan)) return
  const previous = sentBack.get(sessionId)
  sentBack.delete(sessionId)
  setReviews(sessionId, { received: plan, edited: plan, previous: previous === plan ? undefined : previous })
}

export function editPlan(sessionId: string, plan: string) {
  if (reviews[sessionId]) setReviews(sessionId, 'edited', plan)
}

export function planIsEdited(sessionId: string | null | undefined): boolean {
  const review = planReview(sessionId)
  return !!review && review.edited !== review.received
}

/** Changes were asked for: the next plan is compared with this one. */
export function planSentBack(sessionId: string) {
  const review = reviews[sessionId]
  if (review) sentBack.set(sessionId, review.edited)
  forget(sessionId)
}

export function planApproved(sessionId: string) {
  sentBack.delete(sessionId)
  forget(sessionId)
}

function forget(sessionId: string) {
  setPlanNote(sessionId, '')
  setReviews(produce((all) => { delete all[sessionId] }))
}

/** What "Changes" compares: the user's own edits first, then the agent's revision. */
export function planChangesFrom(review: PlanReview): string | undefined {
  return review.previous ?? (review.edited !== review.received ? review.received : undefined)
}

/** Tells the agent about edits it can't know of. Empty when there are none. */
export function planEditsNote(review: PlanReview | undefined, filePath: string | null): string {
  if (!review || review.edited === review.received) return ''
  return filePath
    ? `I also edited the plan itself. Read ${filePath} again and keep my edits.`
    : `I also edited the plan itself. This is it now:\n\n${review.edited}`
}
