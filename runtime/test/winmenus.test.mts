import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { test, type TestContext } from 'node:test'

import type { El, Snap } from '../lib/desk.mts'
import { daemon, gray, usage } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const WRONG: [string, number][] = [['K2-1', 1], ['K2-2', 2], ['K3-1', 1], ['K3-2', 2], ['WPF-0', 0], ['WPF-closed', 0], ['NP-1', 1], ['NP-2', 1], ['WPF8-1', 1], ['WPF8-2', 2]]
const RIGHT: [string, number][] = [['M1-0', 0], ['M1-1', 1], ['M1-closed', 0], ['M2-0', 0], ['M2-1', 1], ['M2-2', 0], ['M2-closed', 0], ['M3-1', 1], ['M3b-1', 1], ['K2-0', 0], ['K2-closed', 0], ['K3-3', 3], ['K3-closed', 0], ['NP-0', 0], ['NP-closed', 0], ['EDGE-0', 0], ['EDGE-1', 1], ['EDGE-2', 2], ['EDGE-closed', 0], ['HA-0', 0], ['HAD-0', 0], ['HAM-1', 1]]

const file = (name: string) => new URL(`winmenus/${name}.json`, import.meta.url)
const tree = (name: string) => JSON.parse(readFileSync(file(name), 'utf8')) as Snap
const rest = (name: string) => [0, 'closed'].map((x) => `${name.replace(/-[^-]+$/, '')}-${x}`).find((k) => existsSync(file(k))) ?? name

async function serve(t: TestContext, seq: string[], change: (n: El) => El = (n) => n, extra: El[] = []) {
  const snaps = seq.map(tree)
  let k = 0
  const keys: string[] = []
  const nodes = () => [...(snaps[k]?.nodes ?? []).map(change), ...extra]
  const win = { ...snaps[0]?.window, active: true }
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `no element ${String(args.id)}`, error: true } }
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'Escape') k = Math.min(k + 1, snaps.length - 1); return '{"ok":true}' }
    if (tool === 'desk_press') { k = Math.min(k + 1, snaps.length - 1); return '{"ok":true,"how":"click"}' }
    if (tool === 'desk_shot') return { text: '', image: gray(120, 28).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ on: true }), usage })
    return '{"ok":true}'
  })
  return keys
}

function probe(at: number): El[] {
  return [
    { ref: at, id: 'probe/1', parent: 0, depth: 1, role: 'menu', name: 'Probe', states: [] },
    { ref: at + 1, id: 'probe/2', parent: at, depth: 2, role: 'menuitemcheckbox', name: 'Probe entry', states: ['checked'] },
  ]
}

for (const [rows, form] of [[WRONG, 'which a count of menu nodes with a shown child got wrong'], [RIGHT, 'as the count of menu nodes with a shown child did']] as const) {
  for (const [name, open] of rows) {
    test(`a Windows check on an entry already on sends one Escape per open menu of the raw tree ${name}, ${open}, ${form}`, { skip: process.platform !== 'win32' }, async (t) => {
      const keys = await serve(t, [name, rest(name)], undefined, probe(tree(name).nodes.length))
      const r = await main({ steps: [{ check: 'Probe entry', on: true }] })
      assert.equal(r.ok, true, JSON.stringify(r))
      assert.deepEqual(keys, Array<string>(open).fill('Escape'), JSON.stringify(r))
    })
  }
}

test('a Windows check on an entry already on counts a Win32 popup that shows only a submenu entry, under its expanded menu bar item', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['M1-1', 'M1-0'], (n) => n.name === 'Status' ? { ...n, states: [] } : n, probe(tree('M1-1').nodes.length))
  const r = await main({ steps: [{ check: 'Probe entry', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
})

test('a Windows check on a Notepad entry already on sends one Escape for its one open menu', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['NP-1', 'NP-0'])
  const r = await main({ steps: [{ check: 'Status bar', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
})

test('a Windows click on a shortcut entry of a WinForms context strip closes both open levels before the shortcut', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['K2-2', 'K2-1', 'K2-0'], (n) => n.name === 'Swap' ? { ...n, shortcut: 'ctrl+t' } : n)
  const r = await main({ steps: [{ click: 'Swap' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape', 'Escape', 'ctrl+t'], JSON.stringify(r))
})

test('a Windows check on an entry already on counts a WinForms context strip that also shows a separator as one open menu', { skip: process.platform !== 'win32' }, async (t) => {
  const at = tree('K2-1').nodes.length
  const keys = await serve(t, ['K2-1', 'K2-0'], undefined, [{ ref: at, id: 'sep/1', parent: 1, depth: 2, role: 'separator', name: '', states: ['showing'] }, ...probe(at + 1)])
  const r = await main({ steps: [{ check: 'Probe entry', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
})

test('a Windows click on a shortcut entry of a docked WinForms tool strip sends only the shortcut', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['HA-0'])
  const r = await main({ steps: [{ click: 'Snap' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['ctrl+k'], JSON.stringify(r))
})

test('a check on the Notepad entry already on keeps the count of menu nodes with a shown child on Linux and one Escape on macOS', { skip: process.platform === 'win32' }, async (t) => {
  const keys = await serve(t, ['NP-1'])
  const r = await main({ steps: [{ check: 'Status bar', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, Array<string>(process.platform === 'linux' ? 3 : 1).fill('Escape'), JSON.stringify(r))
})

for (const [name, entry, open] of [['WPF8-1', 'Status', 1], ['WPF8-2', 'Grid', 2]] as const) {
  test(`a Windows check on the WPF entry ${entry} already on sends one Escape per open popup, ${open}`, { skip: process.platform !== 'win32' }, async (t) => {
    const keys = await serve(t, [name, 'WPF8-closed'])
    const r = await main({ steps: [{ check: entry, on: true }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(keys, Array<string>(open).fill('Escape'), JSON.stringify(r))
  })
}

test('a Windows check on an entry already on counts a popup window that holds one menu as one open menu', { skip: process.platform !== 'win32' }, async (t) => {
  const at = tree('WPF8-closed').nodes.length
  const keys = await serve(t, ['WPF8-closed'], undefined, [
    { ref: at, id: 'ctx/1', parent: 0, depth: 1, role: 'window', name: '', states: ['showing'] },
    { ref: at + 1, id: 'ctx/2', parent: at, depth: 2, role: 'menu', name: '', states: ['showing'] },
    { ref: at + 2, id: 'ctx/3', parent: at + 1, depth: 3, role: 'menuitemcheckbox', name: 'Word wrap', states: ['checked', 'showing'] },
  ])
  const r = await main({ steps: [{ check: 'Word wrap', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
})

test('a Windows check on a plain WPF popup entry names its menus without the unnamed menu bar', { skip: process.platform !== 'win32' }, async (t) => {
  await serve(t, ['WPF8-2', 'WPF8-closed'])
  const r = await main({ steps: [{ check: 'Reset', on: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'menuitem "Reset" shows no on or off state, so a check could run it as a command; nothing was sent: name its menus to set a toggle, {menu: "View > Zoom > Reset", on: true}', JSON.stringify(r))
})

test('a Windows {menu, on} step on a plain WPF entry read by pixels sends one Escape per open popup, not one for the unnamed menu bar', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['WPF8-2', 'WPF8-2', 'WPF8-closed'])
  const r = await main({ steps: [{ menu: 'View > Zoom > Reset', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape', 'Escape'], JSON.stringify(r))
})

test('a Windows check on a WinForms drop-down strip entry already on acts on the same entry under its menu and closes both open levels', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['K3-2', 'K3-1', 'K3-closed'], (n) => n.name === 'Guides' && n.role === 'menuitem' ? { ...n, role: 'menuitemcheckbox', states: [...n.states, 'checked'] } : n)
  const r = await main({ steps: [{ check: 'Guides', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape', 'Escape'], JSON.stringify(r))
})

test('a Windows check on a WPF entry already on counts the popup that shows only its open submenu', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['WPF8-2', 'WPF8-1', 'WPF8-closed'], (n) => n.name === 'Status' ? { ...n, states: [] } : n)
  const r = await main({ steps: [{ check: 'Grid', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape', 'Escape'], JSON.stringify(r))
})

test('a Windows check on an entry already on counts a WPF popup that shows only a closed submenu', { skip: process.platform !== 'win32' }, async (t) => {
  const keys = await serve(t, ['WPF8-1', 'WPF8-closed'], (n) => n.name === 'Status' ? { ...n, states: [] } : n, probe(tree('WPF8-1').nodes.length))
  const r = await main({ steps: [{ check: 'Probe entry', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape'], JSON.stringify(r))
})
