import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { test, type TestContext } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const doc = { id: '1', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true }
const prefs = { id: '2', title: 'Mousepad Preferences', role: 'dialog', pid: process.pid, active: true }

function gtk(t: TestContext, label: string) {
  const bin = mkdtempSync(`${tmpdir()}/gtk-`)
  const comm = process.platform === 'linux' ? readFileSync('/proc/self/comm', 'utf8').trim() : 'node'
  writeFileSync(`${bin}/gdbus`, `#!/bin/sh
case "$*" in
*ListNames*) echo "(['org.test.${comm}'],)" ;;
*Menus.Start*) echo "([(uint32 0, uint32 0, [{'label': <'${label}'>, 'action': <'app.toggle'>}])],)" ;;
*Actions.Describe*) read -r state < ${bin}/state; echo "((true, signature '', [<$state>]),)" ;;
esac
`, { mode: 0o755 })
  writeFileSync(`${bin}/state`, 'false\n')
  const path = process.env.PATH
  process.env.PATH = `${bin}:${path}`
  t.after(() => { process.env.PATH = path; rmSync(bin, { recursive: true, force: true }) })
  return { on: () => readFileSync(`${bin}/state`, 'utf8').trim() === 'true', flip: () => writeFileSync(`${bin}/state`, 'true\n') }
}

async function editor(t: TestContext, o: { entry: string; states?: string[]; near?: string; marked?: string; box?: string; after?: number; flip?: () => void }) {
  let sent = 0; let on = false; let closed = false
  const presses: string[] = []; const asked: string[] = []
  const open = () => !!o.box && !closed && sent > 0 && Date.now() - sent > (o.after ?? 0)
  const main = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: doc.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [0, 0, 40, 20] },
    { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: o.entry, states: o.states ?? [] },
    ...(o.marked ? [{ ref: 5, id: '1/6', parent: 2, depth: 3, role: 'menuitemcheckbox', name: o.marked, states: ['checked'] }] : []),
    ...(o.near ? [{ ref: 4, id: '1/5', parent: 0, depth: 1, role: 'checkbox', name: o.near, states: ['showing', ...(on ? ['checked'] : [])], bounds: [10, 60, 100, 20] }] : []),
  ]
  const dialog = () => [
    { ref: 0, id: '2/1', parent: -1, depth: 0, role: 'dialog', name: prefs.title, states: ['showing'] },
    { ref: 1, id: '2/2', parent: 0, depth: 1, role: 'checkbox', name: o.box, states: ['showing', ...(on ? ['checked'] : [])], bounds: [10, 10, 100, 20] },
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_screen') return '{"width":1280,"height":800}'
    if (tool === 'desk_windows') return JSON.stringify(open() ? [{ ...doc, active: false }, prefs] : [doc])
    if (tool === 'desk_snapshot') return JSON.stringify(args.window === prefs.title ? { window: prefs, truncated: false, nodes: dialog() } : { window: doc, truncated: false, nodes: main() })
    if (tool === 'desk_read') return JSON.stringify([...main(), ...dialog()].find((n) => n.id === args.id))
    if (tool === 'desk_key') { if (args.keys === 'Escape') closed = true; else sent ||= Date.now(); return '{"ok":true}' }
    if (tool === 'desk_press') { presses.push(String(args.id)); if (args.id === '2/2' || args.id === '1/5') on = !on; if (args.id === '1/4') o.flip?.(); return '{"ok":true,"how":"click"}' }
    if (tool.startsWith('model_')) { asked.push(tool); return { text: 'model request failed: dns error', error: true } }
    return '{"ok":true}'
  })
  return { presses, asked, on: () => on }
}

for (const [name, entry, box] of [
  ['holds the named check box and a closed menu holds an entry the name covers', 'Line Numbers', 'Show line numbers'],
  ['and a closed menu hold the same name', 'Smart Quotes', 'Smart quotes'],
] as const) {
  for (const state of [true, false]) {
    test(`a check after a key waits for its late dialog when that dialog ${name}${state ? ', the entry with a GTK state' : ''}`, { skip: state && process.platform !== 'linux' }, async (t) => {
      const menu = state ? gtk(t, entry) : undefined
      const e = await editor(t, { entry, box, after: 900, flip: menu?.flip })
      const r = await main({ steps: [{ key: 'ctrl+p' }, { check: box, on: true }, { key: 'Escape' }] })
      assert.equal(r.ok, true, JSON.stringify(r))
      assert.deepEqual(e.presses, ['2/2'])
      assert.equal(e.on(), true)
      if (menu) assert.equal(menu.on(), false)
    })
  }
}

test('a check after a key waits for its late dialog when a closed menu holds a checkable entry of the same name', async (t) => {
  const e = await editor(t, { entry: 'Smart Quotes', states: ['checkable'], box: 'Smart quotes', after: 900 })
  const r = await main({ steps: [{ key: 'ctrl+p' }, { check: 'Smart quotes', on: true }, { key: 'Escape' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(e.presses, ['2/2'])
  assert.equal(e.on(), true)
})

test('a check sets a GTK entry of a closed menu by its exact name, at once as the first step and after the wait for a dialog as the step after a key', { skip: process.platform !== 'linux' }, async (t) => {
  for (const steps of [[{ check: 'Word Wrap', on: true }], [{ key: 'ctrl+p' }, { check: 'Word Wrap', on: true }]]) {
    const menu = gtk(t, 'Word Wrap')
    const e = await editor(t, { entry: 'Word Wrap', flip: menu.flip })
    const r = await main({ steps })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(e.presses, ['1/4'])
    assert.equal(menu.on(), true)
    const ms = r.trace?.at(-1)?.ms ?? 0
    assert.ok(steps.length === 1 ? ms < 1500 : ms >= 3000 && ms < 5000, JSON.stringify(r.trace))
  }
})

test('a check sets a shown check box whose name covers the asked one, not a closed menu entry of exactly that name', async (t) => {
  const e = await editor(t, { entry: 'Word Wrap', states: ['checkable'], near: 'Enable word wrap' })
  const r = await main({ steps: [{ check: 'Word Wrap', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([e.presses, e.on(), e.asked], [['1/5'], true, []])
})

test('a check on an entry of a closed menu never takes a marked entry of that menu whose name only covers the asked one', async (t) => {
  for (const on of [true, false]) {
    const e = await editor(t, { entry: 'English', marked: 'English (UK)' })
    const r = await main({ steps: [{ check: 'English', on }] })
    assert.equal(r.ok, false, JSON.stringify(r))
    assert.equal(r.escalate?.reason, `menuitem "English" shows no on or off state, so a check could run it as a command; nothing was sent: if it is a toggle, name its menus to set it, {menu: "View > English", on: ${on}}`)
    assert.deepEqual(e.presses, [])
  }
})

test('a check that waits for a dialog asks no model while a closed menu holds an entry of its exact name', async (t) => {
  const e = await editor(t, { entry: 'Save', near: 'Status bar' })
  const r = await main({ steps: [{ key: 'ctrl+p' }, { check: 'Save', on: true }] })
  assert.match(r.escalate?.reason ?? '', /^menuitem "Save" shows no on or off state/)
  assert.deepEqual([e.presses, e.asked], [[], []])
})

test('a check never sets a closed menu entry whose name only covers the asked one', { skip: process.platform !== 'linux' }, async (t) => {
  const menu = gtk(t, 'Line Numbers')
  const e = await editor(t, { entry: 'Line Numbers', flip: menu.flip })
  const r = await main({ steps: [{ check: 'Show line numbers', on: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'no element matches "Show line numbers"')
  assert.deepEqual([e.presses, menu.on()], [[], false])
})
