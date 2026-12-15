import { describe, test, expect, vi, beforeEach, afterEach } from 'vitest'
import { resolveGlobalContextMenu, type GlobalContextMenuDeps } from './globalContextMenu'

function makeDeps(overrides: Partial<GlobalContextMenuDeps> = {}): GlobalContextMenuDeps {
  return {
    openUrl: vi.fn(),
    openFile: vi.fn(),
    revealInFinder: vi.fn(),
    copyText: vi.fn(),
    readClipboard: vi.fn(() => Promise.resolve('pasted')),
    getActiveTaskId: () => 't1',
    getWorktreePath: () => '/repo/wt',
    ...overrides,
  }
}

function makeContextEvent(target: HTMLElement, defaultPrevented = false): MouseEvent {
  const ev = new MouseEvent('contextmenu', {
    bubbles: true,
    cancelable: true,
    clientX: 120,
    clientY: 240,
  })
  Object.defineProperty(ev, 'target', { value: target })
  if (defaultPrevented) ev.preventDefault()
  return ev
}

function setDomSelection(text: string) {
  vi.spyOn(window, 'getSelection').mockReturnValue({
    toString: () => text,
  } as unknown as Selection)
}

describe('resolveGlobalContextMenu', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    setDomSelection('')
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  test('returns null when a component already called preventDefault on the event', () => {
    const el = document.createElement('div')
    document.body.appendChild(el)
    setDomSelection('selected text')
    const res = resolveGlobalContextMenu(makeContextEvent(el, true), makeDeps())
    expect(res).toBeNull()
  })

  test('returns null for CodeMirror editors and existing context menus', () => {
    const cm = document.createElement('div')
    cm.className = 'cm-editor'
    const inner = document.createElement('span')
    cm.appendChild(inner)
    document.body.appendChild(cm)
    setDomSelection('abc')
    expect(resolveGlobalContextMenu(makeContextEvent(inner), makeDeps())).toBeNull()
  })

  test('web link shows Open Link, Copy Link (copies href not label), and Copy Text', () => {
    const a = document.createElement('a')
    a.href = 'https://example.com/products/yummies'
    a.textContent = 'Yummies'
    document.body.appendChild(a)
    // macOS WKWebView often auto-selects the word under cursor on right-click
    setDomSelection('Yummies')

    const deps = makeDeps()
    const menu = resolveGlobalContextMenu(makeContextEvent(a), deps)
    expect(menu).not.toBeNull()

    const labels = menu!.items.filter((i): i is Extract<typeof i, { label: string }> => 'label' in i).map(i => i.label)
    expect(labels).toEqual(['Open Link', 'Copy Link', 'Copy Text'])

    const openItem = menu!.items.find(i => 'label' in i && i.label === 'Open Link') as { action: () => void }
    const copyLinkItem = menu!.items.find(i => 'label' in i && i.label === 'Copy Link') as { action: () => void }
    const copyTextItem = menu!.items.find(i => 'label' in i && i.label === 'Copy Text') as { action: () => void }

    openItem.action()
    expect(deps.openUrl).toHaveBeenCalledWith('https://example.com/products/yummies')

    copyLinkItem.action()
    expect(deps.copyText).toHaveBeenCalledWith('https://example.com/products/yummies', 'Link copied')

    copyTextItem.action()
    expect(deps.copyText).toHaveBeenCalledWith('Yummies', 'Copied')
  })

  test('file link in markdown offers Open File, Reveal in Finder, and Copy Path', () => {
    const a = document.createElement('a')
    a.setAttribute('href', 'src/components/ChatView.tsx')
    a.setAttribute('data-file-link', '')
    a.setAttribute('data-line', '42')
    const code = document.createElement('code')
    code.textContent = 'src/components/ChatView.tsx:42'
    a.appendChild(code)
    document.body.appendChild(a)

    const deps = makeDeps()
    const menu = resolveGlobalContextMenu(makeContextEvent(code), deps)
    expect(menu).not.toBeNull()

    const labels = menu!.items.filter((i): i is Extract<typeof i, { label: string }> => 'label' in i).map(i => i.label)
    expect(labels).toEqual(['Open File', 'Reveal in Finder', 'Copy Path'])

    const openItem = menu!.items.find(i => 'label' in i && i.label === 'Open File') as { action: () => void }
    const revealItem = menu!.items.find(i => 'label' in i && i.label === 'Reveal in Finder') as { action: () => void }
    const copyPathItem = menu!.items.find(i => 'label' in i && i.label === 'Copy Path') as { action: () => void }

    openItem.action()
    expect(deps.openFile).toHaveBeenCalledWith('t1', 'src/components/ChatView.tsx', 42, undefined)

    revealItem.action()
    expect(deps.revealInFinder).toHaveBeenCalledWith('/repo/wt/src/components/ChatView.tsx')

    copyPathItem.action()
    expect(deps.copyText).toHaveBeenCalledWith('src/components/ChatView.tsx:42', 'Path copied')
  })

  test('code block offers Copy Code (and Copy Selection when text is selected)', () => {
    const wrap = document.createElement('div')
    wrap.setAttribute('data-code-block', '')
    const pre = document.createElement('pre')
    const code = document.createElement('code')
    code.textContent = 'const answer = 42;\nconsole.log(answer);'
    pre.appendChild(code)
    wrap.appendChild(pre)
    document.body.appendChild(wrap)
    setDomSelection('answer')

    const deps = makeDeps()
    const menu = resolveGlobalContextMenu(makeContextEvent(code), deps)
    expect(menu).not.toBeNull()

    const labels = menu!.items.filter((i): i is Extract<typeof i, { label: string }> => 'label' in i).map(i => i.label)
    expect(labels).toEqual(['Copy', 'Copy Code'])

    const copyCodeItem = menu!.items.find(i => 'label' in i && i.label === 'Copy Code') as { action: () => void }
    copyCodeItem.action()
    expect(deps.copyText).toHaveBeenCalledWith('const answer = 42;\nconsole.log(answer);', 'Code copied')
  })

  test('standard text input offers Cut, Copy, Paste, Select All with proper disabled states', () => {
    const input = document.createElement('input')
    input.type = 'text'
    input.value = 'hello world'
    input.setSelectionRange(0, 0)
    document.body.appendChild(input)

    const deps = makeDeps()
    const menu = resolveGlobalContextMenu(makeContextEvent(input), deps)
    expect(menu).not.toBeNull()

    const actions = menu!.items.filter((i): i is Extract<typeof i, { label: string }> => 'label' in i)
    expect(actions.map(a => [a.label, !!a.disabled])).toEqual([
      ['Cut', true],
      ['Copy', true],
      ['Paste', false],
      ['Select All', false],
    ])
  })

  test('selected URL text offers Open Link and Copy', () => {
    const p = document.createElement('p')
    p.textContent = 'https://github.com/SoftwareSavants/verun/pull/104'
    document.body.appendChild(p)
    setDomSelection('https://github.com/SoftwareSavants/verun/pull/104')

    const deps = makeDeps()
    const menu = resolveGlobalContextMenu(makeContextEvent(p), deps)
    expect(menu).not.toBeNull()

    const labels = menu!.items.filter((i): i is Extract<typeof i, { label: string }> => 'label' in i).map(i => i.label)
    expect(labels).toEqual(['Open Link', 'Copy'])
  })

  test('right-clicking empty chrome with no selection returns null', () => {
    const div = document.createElement('div')
    document.body.appendChild(div)
    expect(resolveGlobalContextMenu(makeContextEvent(div), makeDeps())).toBeNull()
  })
})
