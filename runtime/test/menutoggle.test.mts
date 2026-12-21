import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { test, type TestContext } from 'node:test'

import { daemon, gray } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const win = { id: '1', title: 'Untitled - Editor', role: 'window', pid: process.pid, active: true }
const usage = { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 }

async function editor(t: TestContext, role: string, flips: boolean, pressed?: () => void) {
  const state = { on: false }
  const item = () => ({ ref: 3, id: '1/4', parent: 2, depth: 3, role, name: 'Status Bar', states: state.on ? ['checked'] : [], bounds: [100, 20, 80, 20] })
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    item(),
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') return JSON.stringify(item())
    if (tool === 'desk_press') { if (args.id === '1/4' && flips) state.on = !state.on; if (args.id === '1/4') pressed?.(); return '{"ok":true,"how":"click"}' }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: state.on }), usage })
    return '{"ok":true}'
  })
  return state
}

function opened(item: { role: string; name: string; states: string[] }) {
  const state = { open: false, on: item.states.includes('checked') }
  const presses: string[] = []; const keys: string[] = []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    { ref: 3, id: '1/4', parent: 2, depth: 3, ...item, states: [...(state.open ? ['showing'] : []), ...item.states.filter((x) => x !== 'checked'), ...(state.on ? ['checked'] : [])], bounds: [100, 20, 140, 22] },
  ]
  const answer = ({ tool, args }: { tool: string; args: Record<string, unknown> }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') state.open = false; return '{"ok":true}' }
    if (tool === 'desk_press') {
      presses.push(String(args.id))
      if (args.id === '1/3') state.open = !state.open
      if (args.id === '1/4') { state.on = !state.on; state.open = false }
      return '{"ok":true,"how":"click"}'
    }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: state.on }), usage })
    return '{"ok":true}'
  }
  return { state, presses, keys, answer }
}

function popups(item: { role: string; states: readonly string[] }, levels = 1, lag = 0) {
  const state = { open: 0, stray: 0 }
  let listed = { open: 0, until: 0 }
  const shown = () => Date.now() < listed.until ? listed.open : state.open
  const keys: string[] = []; const pressed: string[] = []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: 'Application', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    ...(shown() > 0 ? [
      { ref: 3, id: 'p/1', parent: 0, depth: 1, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 20, 140, 44] },
      { ref: 4, id: 'p/2', parent: 3, depth: 2, role: 'menu', name: 'Toolbars', states: ['showing'], bounds: [100, 20, 140, 22] },
    ] : []),
    ...(shown() > 1 ? [
      { ref: 5, id: 'q/1', parent: 0, depth: 1, role: 'menu', name: 'Toolbars', states: ['showing'], bounds: [240, 20, 140, 44] },
      { ref: 6, id: 'q/2', parent: 5, depth: 2, role: item.role, name: 'Status Bar', states: [...item.states], bounds: [240, 20, 140, 22] },
    ] : []),
  ]
  const answer = ({ tool, args }: { tool: string; args: Record<string, unknown> }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') { if (!state.open) state.stray++; listed = { open: state.open, until: Date.now() + lag }; state.open = Math.max(0, state.open - levels) } return '{"ok":true}' }
    if (tool === 'desk_press') { pressed.push(String(args.id)); if (args.id === '1/3') state.open = 1; if (args.id === 'p/2') state.open = 2; return '{"ok":true,"how":"click"}' }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: true }), usage })
    return '{"ok":true}'
  }
  return { state, keys, pressed, answer }
}

function submenus(names: string[], item: { role: string; states: string[] }, levels: number, page = false) {
  const state = { open: 0 }
  const keys: string[] = []; const pressed: string[] = []
  const shown = (k: number) => state.open > k ? ['showing'] : []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    ...names.map((name, k) => ({ ref: k + 2, id: `m/${k}`, parent: k + 1, depth: k + 2, role: 'menu', name, states: k ? shown(k - 1) : ['showing'], bounds: [100 + 140 * k, 20, 140, 22] })),
    { ref: names.length + 2, id: 'e/1', parent: names.length + 1, depth: names.length + 2, role: item.role, name: 'Word Wrap', states: [...shown(names.length - 1), ...item.states], bounds: [100 + 140 * names.length, 20, 140, 22] },
    ...(page ? [
      { ref: names.length + 3, id: 'd/1', parent: 0, depth: 1, role: 'document', name: 'Page', states: ['showing'] },
      { ref: names.length + 4, id: 'd/2', parent: names.length + 3, depth: 2, role: 'menu', name: 'Site', states: ['showing'] },
      { ref: names.length + 5, id: 'd/3', parent: names.length + 4, depth: 3, role: 'menuitem', name: 'Home', states: ['showing'] },
    ] : []),
  ]
  const answer = ({ tool, args }: { tool: string; args: Record<string, unknown> }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') state.open = Math.max(0, state.open - levels); return '{"ok":true}' }
    if (tool === 'desk_press') { pressed.push(String(args.id)); const k = /^m\/(\d+)$/.exec(String(args.id))?.[1]; if (k !== undefined) state.open = Number(k) + 1; return '{"ok":true,"how":"click"}' }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: true }), usage })
    return '{"ok":true}'
  }
  return { state, keys, pressed, answer }
}

const step = { menu: 'View > Status Bar', on: true }

test('a gtk menu toggle reads its action back after the press and says when that state cannot be read', { skip: process.platform !== 'linux' }, async (t) => {
  const bin = mkdtempSync(`${tmpdir()}/gtk-`)
  const comm = readFileSync('/proc/self/comm', 'utf8').trim()
  writeFileSync(`${bin}/gdbus`, `#!/bin/sh
case "$*" in
*ListNames*) echo "(['org.test.${comm}'],)" ;;
*Menus.Start*) echo "([(uint32 0, uint32 0, [{'label': <'Status Bar'>, 'action': <'app.bar'>}])],)" ;;
*Actions.Describe*) read -r state < ${bin}/state; [ "$state" != late ] || echo true > ${bin}/state; case "$state" in gone|late) exit 1 ;; esac; echo "((true, signature '', [<$state>]),)" ;;
esac
`, { mode: 0o755 })
  const path = process.env.PATH
  process.env.PATH = bin
  t.after(() => { process.env.PATH = path; rmSync(bin, { recursive: true, force: true }) })
  let presses = 0; let after = ''
  await editor(t, 'menuitem', false, () => { presses++; writeFileSync(`${bin}/state`, `${after}\n`) })
  for (const [before, then, sent, reason, caveat] of [['false', 'true', 1, undefined, undefined], ['true', 'true', 0, undefined, undefined], ['false', 'false', 1, /"Status Bar" is still off/, undefined], ['false', 'late', 1, undefined, undefined], ['false', 'gone', 1, undefined, /could not be confirmed/]] as const) {
    writeFileSync(`${bin}/state`, `${before}\n`); presses = 0; after = then
    const r = await main({ steps: [step] })
    const row = `${before} to ${then}: ${JSON.stringify(r)}`
    assert.equal(r.trace?.[0]?.was, before === 'true' ? 'on' : 'off', row)
    assert.equal(presses, sent, row)
    if (reason) assert.match(r.escalate?.reason ?? '', reason, row); else assert.equal(r.ok, true, row)
    if (caveat) assert.match(r.caveats?.[0]?.note ?? '', caveat, row); else assert.ok(reason || !r.caveats?.some((c) => /could not be confirmed/.test(c.note ?? '')), row)
  }
})

for (const flips of [true, false]) {
  test(`a menu toggle reads its state back after the press, which ${flips ? 'took' : 'did not take'}`, async (t) => {
    const state = await editor(t, process.platform === 'darwin' ? 'menuitem' : 'menuitemcheckbox', flips)
    const r = await main({ steps: [step] })
    assert.equal(r.ok, flips, JSON.stringify(r))
    if (flips) assert.equal(r.trace?.[0]?.now, 'on', JSON.stringify(r))
    else assert.match(r.escalate?.reason ?? '', /"Status Bar" is still off/)
    assert.equal(state.on, flips)
  })
}

test('a menu toggle whose state only pixels show reports no state after its press and carries a caveat', { skip: process.platform === 'darwin' }, async (t) => {
  await editor(t, 'menuitem', true)
  const r = await main({ steps: [step] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.trace?.[0]?.now, undefined, JSON.stringify(r))
  assert.deepEqual(r.caveats?.map((c) => c.step), [0], JSON.stringify(r))
})

test('a check on a checkable pixel-read menu entry that the step before opened keeps that menu and presses only the entry', { skip: process.platform === 'darwin' }, async (t) => {
  const m = opened({ role: 'menuitem', name: 'Status Bar', states: ['checkable'] })
  await daemon(t, m.answer)
  const r = await main({ steps: [{ menu: 'View' }, { check: 'Status Bar', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(m.presses, ['1/3', '1/4'])
  assert.equal(m.state.on, true)
})

test('a check on a plain menu entry that shows no on or off state is refused with nothing sent', { skip: process.platform === 'darwin' }, async (t) => {
  const m = opened({ role: 'menuitem', name: 'Save', states: [] })
  await daemon(t, m.answer)
  const r = await main({ steps: [{ menu: 'View' }, { check: 'Save', on: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'menuitem "Save" shows no on or off state, so a check could run it as a command; nothing was sent: if it is a toggle, name its menus to set it, {menu: "View > Save", on: true}')
  assert.deepEqual(m.presses, ['1/3'])
  assert.equal(m.state.on, false)
})

test('a check on a plain menu entry outside a menu that shows no on or off state is refused with nothing sent', async (t) => {
  const sent: string[] = []
  const item = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menuitem', name: 'Save', states: ['showing'], bounds: [100, 20, 140, 22] }
  const nodes = [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] }, item]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
    if (tool === 'desk_read') return JSON.stringify(item)
    if (tool === 'desk_press' || tool === 'desk_act' || tool === 'desk_click' || tool === 'desk_key') { sent.push(`${tool} ${String(args.id ?? args.keys ?? '')}`); return '{"ok":true,"how":"click"}' }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: false }), usage })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ check: 'Save', on: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'menuitem "Save" shows no on or off state, so a check could run it as a command; nothing was sent')
  assert.deepEqual(sent, [])
})

test('a check on a check menu entry that is already on in the menu the step before opened sends nothing to it and closes that menu', { skip: process.platform === 'darwin' }, async (t) => {
  const m = opened({ role: 'menuitemcheckbox', name: 'Status Bar', states: ['checked'] })
  await daemon(t, m.answer)
  const r = await main({ steps: [{ menu: 'View' }, { check: 'Status Bar', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([m.presses, m.keys, m.state], [['1/3'], ['Escape'], { open: false, on: true }])
})

for (const [steps, item, form] of [
  [[{ menu: 'View > Toolbars > Status Bar', on: true }], { role: 'menuitem', states: ['showing'] }, 'pixel-read menu toggle already on'],
  [[{ menu: 'View > Toolbars' }, { check: 'Status Bar', on: true }], { role: 'menuitemcheckbox', states: ['showing', 'checked'] }, 'check on a check menu entry already on'],
] as const) {
  test(`a ${form} in a nested Windows popup closes every menu level the plan opened`, { skip: process.platform !== 'win32' }, async (t) => {
    const p = popups(item)
    await daemon(t, p.answer)
    const r = await main({ steps: [...steps] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual([p.keys, p.state.open], [['Escape', 'Escape'], 0], JSON.stringify(r))
  })
}

for (const [levels, lag, keys] of [[1, 0, ['Escape', 'Escape']], [2, 0, ['Escape']], [1, 25, ['Escape', 'Escape']], [2, 25, ['Escape']]] as const) {
  test(`a check on an entry already on in two open menus sends no Escape past the last menu when one Escape closes ${levels} and the tree shows it ${lag} ms later`, { skip: process.platform !== 'linux' }, async (t) => {
    const p = popups({ role: 'menuitemcheckbox', states: ['showing', 'checked'] }, levels, lag)
    p.state.open = 2
    await daemon(t, p.answer)
    const r = await main({ steps: [{ check: 'Status Bar', on: true }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual([p.keys, p.state], [[...keys], { open: 0, stray: 0 }], JSON.stringify(r))
  })
}

for (const [how, role, states] of [['its state', 'menuitemcheckbox', ['showing', 'checked']], ['its pixels', 'menuitem', ['showing']]] as const) {
  test(`a menu toggle already on by ${how}, in two menus that earlier steps opened, presses none and closes both`, { skip: process.platform !== 'linux' }, async (t) => {
    const p = popups({ role, states })
    p.state.open = 2
    await daemon(t, p.answer)
    const r = await main({ steps: [{ menu: 'Status Bar', on: true }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual([p.pressed, p.keys, p.state], [[], ['Escape', 'Escape'], { open: 0, stray: 0 }], JSON.stringify(r))
  })
}

test('a check on an entry already on in one open menu adds no read to the one at the end of the plan', { skip: process.platform === 'darwin' }, async (t) => {
  const nodes = [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menu', name: 'View', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menuitemcheckbox', name: 'Status Bar', states: ['showing', 'checked'] },
  ]
  const calls: string[] = []
  await daemon(t, ({ tool, args }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
    if (tool === 'desk_read') return JSON.stringify(nodes.find((n) => n.id === args.id))
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ check: 'Status Bar', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(calls.filter((c) => c === 'desk_key').length, 1)
  assert.equal(calls.slice(calls.indexOf('desk_key')).filter((c) => c === 'desk_snapshot').length, 1, calls.join(' '))
})

test('a Windows menu toggle read by pixels keeps the menu the plan opened and never presses its popup', { skip: process.platform !== 'win32' }, async (t) => {
  const state = { open: false, on: true }
  const presses: string[] = []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: 'Application', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    ...(state.open ? [
      { ref: 3, id: 'p/1', parent: 0, depth: 1, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 20, 140, 44] },
      { ref: 4, id: 'p/2', parent: 3, depth: 2, role: 'menuitem', name: 'Status Bar', states: ['showing'], bounds: [100, 20, 140, 22] },
    ] : []),
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_press') {
      presses.push(String(args.id))
      if (args.id === '1/3') state.open = !state.open
      if (args.id === 'p/1' || args.id === 'p/2') { state.on = !state.on; state.open = false }
      return '{"ok":true,"how":"click"}'
    }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: state.on }), usage })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ menu: 'View > Status Bar', on: false }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(presses, ['1/3', 'p/2'])
  assert.equal(state.on, false)
})

test('a check on a gtk menu entry that reports a plain menuitem sets it through its action, and an entry already on is not pressed and its menu is closed', { skip: process.platform !== 'linux' }, async (t) => {
  const bin = mkdtempSync(`${tmpdir()}/gtk-`)
  const comm = readFileSync('/proc/self/comm', 'utf8').trim()
  writeFileSync(`${bin}/gdbus`, `#!/bin/sh
case "$*" in
*ListNames*) echo "(['org.freedesktop.DBus', 'org.test.${comm}'],)" ;;
*Menus.Start*) echo "([(uint32 0, uint32 0, [{'label': <'_File'>, ':submenu': <(uint32 1, uint32 0)>}, {'label': <'_View'>, ':submenu': <(uint32 2, uint32 0)>}]), (uint32 2, uint32 0, [{'label': <'Show _Line Numbers'>, 'action': <'win.view.line-numbers'>}, {'label': <'_Word Wrap'>, 'action': <'win.document.word-wrap'>}])],)" ;;
*Introspect*) echo "('<node><node name=\\"1\\"/></node>',)" ;;
*Actions.Describe*document.word-wrap*) read -r state < ${bin}/state; echo "((true, signature '', [<$state>]),)" ;;
*Actions.Describe*) echo "((true, signature '', [<false>]),)" ;;
esac
`, { mode: 0o755 })
  const path = process.env.PATH
  process.env.PATH = bin
  t.after(() => { process.env.PATH = path; rmSync(bin, { recursive: true, force: true }) })
  const mousepad = { id: '1.4/117', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true, app: 'mousepad', bounds: [0, 0, 650, 514] }
  const view = { open: false }
  const presses: string[] = []; const keys: string[] = []
  const entry = (ref: number, id: string, name: string, y: number) => ({ ref, id, parent: 4, depth: 3, role: 'menuitem', name, states: view.open ? ['showing', 'visible'] : ['visible'], ...(view.open ? { bounds: [280, y, 160, 22] } : {}) })
  const nodes = () => [
    { ref: 0, id: '1.4/117', parent: -1, depth: 0, role: 'window', name: mousepad.title, states: ['active', 'showing', 'visible'] },
    { ref: 1, id: '1.4/9', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing', 'visible'] },
    { ref: 2, id: '1.4/10', parent: 1, depth: 2, role: 'menu', name: 'File', states: ['showing', 'visible'], bounds: [0, 0, 40, 26] },
    { ref: 3, id: '1.4/31', parent: 2, depth: 3, role: 'menuitem', name: 'New', states: ['visible'] },
    { ref: 4, id: '1.4/83', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing', 'visible'], bounds: [270, 0, 48, 26] },
    entry(5, '1.4/124', 'Show Line Numbers', 30),
    entry(6, '1.4/125', 'Word Wrap', 56),
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":1024}'
    if (tool === 'desk_windows') return JSON.stringify([mousepad])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: mousepad, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') return JSON.stringify(nodes().find((n) => n.id === args.id))
    if (tool === 'desk_key') { keys.push(String(args.keys)); return '{"ok":true}' }
    if (tool === 'desk_press') {
      presses.push(String(args.id))
      if (args.id === '1.4/83') view.open = !view.open
      if (args.id === '1.4/125') { writeFileSync(`${bin}/state`, `${readFileSync(`${bin}/state`, 'utf8').trim() === 'true' ? 'false' : 'true'}\n`); view.open = false }
      return '{"ok":true,"how":"click"}'
    }
    return '{"ok":true}'
  })
  const steps = [{ app: 'mousepad' }, { menu: 'View' }, { check: 'Word Wrap', on: true }, { verify: 'Word Wrap', on: true }]
  for (const [before, sent, was, closed] of [['false', ['1.4/83', '1.4/125'], 'off', []], ['true', ['1.4/83'], 'on', ['Escape']]] as const) {
    writeFileSync(`${bin}/state`, `${before}\n`); view.open = false; presses.length = 0; keys.length = 0
    const r = await main({ steps })
    const row = `${before}: ${JSON.stringify(r)}`
    assert.equal(r.ok, true, row)
    assert.equal(r.done, 4, row)
    assert.equal(r.trace?.[2]?.was, was, row)
    assert.deepEqual(presses, sent, row)
    assert.deepEqual(keys, closed, row)
    assert.equal(readFileSync(`${bin}/state`, 'utf8').trim(), 'true', row)
  }
})

test('a check on a checkbox keeps the checkbox when a closed menu holds an entry of the same name', async (t) => {
  const state = { on: false }
  const presses: string[] = []
  const box = () => ({ ref: 4, id: '1/5', parent: 0, depth: 1, role: 'checkbox', name: 'Word Wrap', states: state.on ? ['showing', 'checked'] : ['showing'], bounds: [20, 60, 120, 20] })
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: 'Word Wrap', states: [] },
    box(),
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') return JSON.stringify(nodes().find((n) => n.id === args.id))
    if (tool === 'desk_press') { presses.push(String(args.id)); if (args.id === '1/5') state.on = !state.on; return '{"ok":true,"how":"click"}' }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ check: 'Word Wrap', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(presses, ['1/5'], JSON.stringify(r))
  assert.equal(r.trace?.[0]?.now, 'on', JSON.stringify(r))
})

for (const last of [{ check: 'Word Wrap', on: true }, { menu: 'View > Document > Word Wrap', on: true }]) {
  test(`a ${last.check ? 'check on' : 'menu step to'} a gtk menu entry in a closed submenu of the open menu that is already on closes the open menu`, { skip: process.platform !== 'linux' }, async (t) => {
    const bin = mkdtempSync(`${tmpdir()}/gtk-`)
    const comm = readFileSync('/proc/self/comm', 'utf8').trim()
    writeFileSync(`${bin}/gdbus`, `#!/bin/sh
case "$*" in
*ListNames*) echo "(['org.freedesktop.DBus', 'org.test.${comm}'],)" ;;
*Menus.Start*) echo "([(uint32 0, uint32 0, [{'label': <'_View'>, ':submenu': <(uint32 1, uint32 0)>}]), (uint32 1, uint32 0, [{'label': <'_Document'>, ':submenu': <(uint32 2, uint32 0)>}]), (uint32 2, uint32 0, [{'label': <'_Word Wrap'>, 'action': <'win.document.word-wrap'>}])],)" ;;
*Introspect*) echo "('<node><node name=\\"1\\"/></node>',)" ;;
*Actions.Describe*) echo "((true, signature '', [<true>]),)" ;;
esac
`, { mode: 0o755 })
    const path = process.env.PATH
    process.env.PATH = bin
    t.after(() => { process.env.PATH = path; rmSync(bin, { recursive: true, force: true }) })
    const mousepad = { id: '1.4/117', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true, app: 'mousepad', bounds: [0, 0, 650, 514] }
    let open = false
    const presses: string[] = []; const keys: string[] = []
    const shown = () => open ? ['showing', 'visible'] : ['visible']
    const nodes = () => [
      { ref: 0, id: '1.4/117', parent: -1, depth: 0, role: 'window', name: mousepad.title, states: ['active', 'showing', 'visible'] },
      { ref: 1, id: '1.4/9', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing', 'visible'] },
      { ref: 2, id: '1.4/83', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing', 'visible'], bounds: [270, 0, 48, 26] },
      { ref: 3, id: '1.4/90', parent: 2, depth: 3, role: 'menu', name: 'Document', states: shown(), ...(open ? { bounds: [280, 30, 160, 22] } : {}) },
      { ref: 4, id: '1.4/125', parent: 3, depth: 4, role: 'menuitem', name: 'Word Wrap', states: ['visible'] },
    ]
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_screen') return '{"width":1280,"height":1024}'
      if (tool === 'desk_windows') return JSON.stringify([mousepad])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: mousepad, truncated: false, nodes: nodes() })
      if (tool === 'desk_read') return JSON.stringify(nodes().find((n) => n.id === args.id))
      if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') open = false; return '{"ok":true}' }
      if (tool === 'desk_press') { presses.push(String(args.id)); if (args.id === '1.4/83') open = !open; return '{"ok":true,"how":"click"}' }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ app: 'mousepad' }, { menu: 'View' }, last] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.equal(r.trace?.[2]?.was, 'on', JSON.stringify(r))
    assert.deepEqual(presses, ['1.4/83'], JSON.stringify(r))
    assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
    assert.equal(open, false, JSON.stringify(r))
  })
}

for (const [names, levels, page, keys] of [
  [['View', 'Document'], 1, false, ['Escape']],
  [['View', 'Document'], 1, true, ['Escape']],
  [['View', 'Document', 'Wrap'], 3, false, ['Escape']],
  [['View', 'Document', 'Wrap'], 1, false, ['Escape', 'Escape']],
] as const) {
  test(`a menu toggle already on in a closed submenu under ${names.length - 1} menu${names.length > 2 ? 's' : ''} that earlier steps opened${page ? ', beside an open page menu,' : ''} closes ${names.length > 2 ? `them when one Escape closes ${levels}` : 'it'}`, { skip: process.platform !== 'linux' }, async (t) => {
    const p = submenus([...names], { role: 'menuitemcheckbox', states: ['checked'] }, levels, page)
    await daemon(t, p.answer)
    const opened = names.slice(0, -1).map((_, k) => ({ menu: names.slice(0, k + 1).join(' > ') }))
    const r = await main({ steps: [...opened, { menu: `${names.join(' > ')} > Word Wrap`, on: true }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.equal(r.trace?.at(-1)?.was, 'on', JSON.stringify(r))
    assert.deepEqual([p.pressed, p.keys, p.state.open], [opened.map((_, k) => `m/${k}`), [...keys], 0], JSON.stringify(r))
  })
}

test('a menu toggle read by pixels in the closed submenu of the menu the step before opened presses only that submenu and closes both', { skip: process.platform !== 'linux' }, async (t) => {
  const p = submenus(['View', 'Document'], { role: 'menuitem', states: [] }, 2)
  await daemon(t, p.answer)
  const r = await main({ steps: [{ menu: 'View' }, { menu: 'View > Document > Word Wrap', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([p.pressed, p.keys, p.state.open], [['m/0', 'm/1'], ['Escape'], 0], JSON.stringify(r))
})

function siblings(levels: number, page: boolean, item: { role: string; states: string[] }) {
  const state = { open: [] as string[] }
  const keys: string[] = []; const pressed: string[] = []
  const shown = (name: string) => state.open.includes(name) ? ['showing'] : []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: 'm/v', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [100, 0, 40, 20] },
    { ref: 3, id: 'm/z', parent: 2, depth: 3, role: 'menu', name: 'Zoom', states: shown('View'), bounds: [100, 20, 140, 22] },
    { ref: 4, id: 'e/f', parent: 3, depth: 4, role: 'menuitem', name: 'Fit', states: shown('Zoom'), bounds: [240, 20, 140, 22] },
    { ref: 5, id: 'm/p', parent: 2, depth: 3, role: 'menu', name: 'Panels', states: shown('View'), bounds: [100, 42, 140, 22] },
    { ref: 6, id: 'e/w', parent: 5, depth: 4, role: item.role, name: 'Word Wrap', states: [...shown('Panels'), ...item.states], bounds: [240, 42, 140, 22] },
    ...(page ? [
      { ref: 7, id: 'd/1', parent: 0, depth: 1, role: 'document', name: 'Page', states: ['showing'] },
      { ref: 8, id: 'd/2', parent: 7, depth: 2, role: 'menu', name: 'Site', states: ['showing'] },
      { ref: 9, id: 'd/3', parent: 8, depth: 3, role: 'menuitem', name: 'Home', states: ['showing'] },
    ] : []),
  ]
  const answer = ({ tool, args }: { tool: string; args: Record<string, unknown> }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') state.open = state.open.slice(0, Math.max(0, state.open.length - levels)); return '{"ok":true}' }
    if (tool === 'desk_press') {
      pressed.push(String(args.id))
      if (args.id === 'm/v' && !state.open.length) state.open = ['View']
      if (args.id === 'm/z') state.open = ['View', 'Zoom']
      if (args.id === 'm/p') state.open = ['View', 'Panels']
      return '{"ok":true,"how":"click"}'
    }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: true }), usage })
    return '{"ok":true}'
  }
  return { state, keys, pressed, answer }
}

for (const [levels, page, keys] of [[1, false, 2], [1, true, 2], [9, false, 1]] as const) {
  test(`a menu toggle already on in a closed submenu beside an open sibling submenu closes both when one Escape closes ${levels === 1 ? 'one level' : 'every level'}${page ? ', beside an open page menu' : ''}`, { skip: process.platform !== 'linux' }, async (t) => {
    const p = siblings(levels, page, { role: 'menuitemcheckbox', states: ['checked'] })
    await daemon(t, p.answer)
    const r = await main({ steps: [{ menu: 'View' }, { menu: 'View > Zoom' }, { menu: 'View > Panels > Word Wrap', on: true }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.equal(r.trace?.at(-1)?.was, 'on', JSON.stringify(r))
    assert.deepEqual([p.keys, p.state.open], [Array(keys).fill('Escape'), []], JSON.stringify(r))
  })
}

test('a menu toggle read by pixels in a closed submenu beside an open sibling submenu opens its own submenu before the read', { skip: process.platform !== 'linux' }, async (t) => {
  const p = siblings(1, false, { role: 'menuitem', states: [] })
  await daemon(t, p.answer)
  const r = await main({ steps: [{ menu: 'View' }, { menu: 'View > Zoom' }, { menu: 'View > Panels > Word Wrap', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.trace?.at(-1)?.was, 'on', JSON.stringify(r))
  assert.deepEqual([p.pressed.at(-1), p.keys, p.state.open], ['m/p', ['Escape', 'Escape'], []], JSON.stringify(r))
})
