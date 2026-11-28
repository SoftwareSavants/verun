import antigravityIcon from '../assets/icons/antigravity.svg?raw'
import claudeIcon from '../assets/icons/claude.svg?raw'
import codexIcon from '../assets/icons/codex.svg?raw'
import cursorIcon from '../assets/icons/cursor.svg?raw'
import grokIcon from '../assets/icons/grok.svg?raw'
import opencodeIcon from '../assets/icons/opencode.svg?raw'

const AGENT_ICONS: Record<string, string> = {
  antigravity: antigravityIcon,
  claude: claudeIcon,
  codex: codexIcon,
  cursor: cursorIcon,
  grok: grokIcon,
  opencode: opencodeIcon,
}

const GENERIC_ICON = claudeIcon

export function agentIcon(agentType: string): string {
  return AGENT_ICONS[agentType] || GENERIC_ICON
}

function parseVersionParts(version: string): number[] {
  const match = version.match(/\d+(?:\.\d+)+/)
  if (!match) return []
  return match[0]
    .split('.')
    .map(part => Number.parseInt(part, 10))
    .filter(part => Number.isFinite(part))
}

export function compareVersions(a: string, b: string): number {
  const pa = parseVersionParts(a)
  const pb = parseVersionParts(b)
  if (pa.length === 0 || pb.length === 0) return Number.NaN
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const na = pa[i] ?? 0
    const nb = pb[i] ?? 0
    if (na !== nb) return na - nb
  }
  return 0
}

export function meetsVersionReq(cliVersion: string | undefined, minVersion: string | undefined): boolean {
  if (!minVersion) return true
  if (!cliVersion) return false
  return compareVersions(cliVersion, minVersion) >= 0
}

export { antigravityIcon, claudeIcon, codexIcon, cursorIcon, grokIcon, opencodeIcon }
