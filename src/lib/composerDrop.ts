const MAX_DROPPED_TEXT_FILE_BYTES = 200 * 1024

const TEXT_FILE_EXT_RE =
  /\.(txt|md|markdown|json|csv|tsv|log|yml|yaml|toml|xml|html|css|js|jsx|ts|tsx|py|rs|go|sh|sql|env)$/i

/** Whether a DragEvent is carrying files (as opposed to plain text or a URL). */
export function hasDraggedFiles(dt: DataTransfer | null | undefined): boolean {
  if (!dt) return false
  if (dt.files && dt.files.length > 0) return true
  if (dt.types && Array.from(dt.types).includes('Files')) return true
  return false
}

/** Extract dropped plain text or URLs (`text/uri-list`) from a DataTransfer. */
export function extractDroppedText(dt: DataTransfer | null | undefined): string {
  if (!dt) return ''
  const plain = dt.getData('text/plain') || dt.getData('Text')
  if (plain) return plain
  const uriList = dt.getData('text/uri-list')
  if (!uriList) return ''
  return uriList
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(line => line.length > 0 && !line.startsWith('#'))
    .join('\n')
}

export function isReadableTextFile(file: File): boolean {
  if (file.size === 0 || file.size > MAX_DROPPED_TEXT_FILE_BYTES) return false
  if (file.type.startsWith('text/')) return true
  if (file.type === 'application/json' || file.type === 'application/xml') return true
  return TEXT_FILE_EXT_RE.test(file.name)
}

async function readFileText(file: File): Promise<string> {
  if (typeof file.text === 'function') return file.text()
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '')
    reader.onerror = () => reject(reader.error)
    reader.readAsText(file)
  })
}

export async function readDroppedTextFiles(files: File[]): Promise<string> {
  const parts: string[] = []
  for (const file of files) {
    if (!isReadableTextFile(file)) continue
    try {
      const content = await readFileText(file)
      if (content) parts.push(content)
    } catch {
      // Skip unreadable files
    }
  }
  return parts.join('\n')
}
