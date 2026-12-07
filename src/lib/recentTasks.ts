// The sidebar's recent view: every task in one list, most recently active
// first. A sort, not groups: a task flips between running and idle every turn,
// and in groups it would jump around; sorted, the work in motion stays on top.
import type { BoardColumn } from './taskBoard'

/** Untouched this long, a task folds away at the bottom. */
export const QUIET_AFTER_MS = 3 * 24 * 3600_000

export interface RecentRow { id: string; column: BoardColumn; lastActive: number }

export function recentTasks<T extends RecentRow>(rows: readonly T[], now: number, quietAfter = QUIET_AFTER_MS) {
  // Attention tasks rank above other tasks in-place; archived work isn't listed.
  const listed = rows
    .filter(r => r.column !== 'archived')
    .sort((a, b) => Number(b.column === 'attention') - Number(a.column === 'attention') || b.lastActive - a.lastActive)
  const isQuiet = (r: T) => r.column !== 'attention' && r.column !== 'running' && now - r.lastActive > quietAfter
  return { recent: listed.filter(r => !isQuiet(r)), quiet: listed.filter(isQuiet) }
}

/** Projects by their latest task activity; projects without tasks keep their order after them. */
export function projectsByRecency<P extends { id: string }>(projects: readonly P[], tasks: readonly { projectId: string; lastActive: number }[]) {
  const latest: Record<string, number> = {}
  for (const t of tasks) latest[t.projectId] = Math.max(latest[t.projectId] ?? 0, t.lastActive)
  return [...projects].sort((a, b) => (latest[b.id] ?? 0) - (latest[a.id] ?? 0))
}
