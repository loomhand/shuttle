import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon, usage } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const win = { id: '1', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true }

async function mousepad(t: { after(fn: () => void): void }, late = Infinity) {
  let open = false; let reads = 0; let on = false
  const shown = () => open ? ['showing'] : []
  const nodes = () => [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'File', states: ['showing'], bounds: [0, 0, 40, 20] },
    { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: 'Save As...', states: [] },
    { ref: 4, id: '1/5', parent: 1, depth: 2, role: 'menu', name: 'View', states: ['showing'], bounds: [40, 0, 40, 20] },
    { ref: 5, id: '1/6', parent: 4, depth: 3, role: 'menuitem', name: 'Word Wrap', states: shown() },
    { ref: 6, id: '1/7', parent: 4, depth: 3, role: 'menuitem', name: 'Line Numbers', states: shown() },
    ...(reads >= late ? [{ ref: 7, id: '1/8', parent: 4, depth: 3, role: 'menuitemcheckbox', name: 'Show Whitespace', states: [...shown(), ...(on ? ['checked'] : [])] }] : []),
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') { if (open) reads++; return JSON.stringify({ window: win, truncated: false, nodes: nodes() }) }
    if (tool === 'desk_read') return JSON.stringify(nodes().find((n) => n.id === args.id))
    if (tool === 'desk_press') { if (args.id === '1/5') open = true; if (args.id === '1/8') { on = !on; open = false } return '{"ok":true,"how":"click"}' }
    if (tool === 'model_decide') return JSON.stringify({ answers: { pick: { choice: 'none', confidence: 0.95, probabilities: { none: 0.95 } } }, served: { model: 'm', build: null, id: null }, usage })
    if (tool.startsWith('model_')) return { text: 'model request failed: dns error', error: true }
    return '{"ok":true}'
  })
  return { on: () => on }
}

test('a step that finds no element in the menu the step before opened ends soon and names that menu\'s entries', { skip: process.platform === 'darwin' }, async (t) => {
  await mousepad(t)
  const r = await main({ steps: [{ menu: 'View' }, { check: 'Show Whitespace', on: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.step, 1)
  assert.equal(r.escalate?.reason, 'no element matches "Show Whitespace"; the menu "View" that step 0 opened holds menuitem "Word Wrap", menuitem "Line Numbers"; a {menu: "View > entry"} step runs one of them, and with on sets a toggle')
  assert.ok((r.trace?.[1]?.ms ?? Infinity) < 1500, JSON.stringify(r.trace))
})

test('a step whose element the menu the step before opened lists only on a later read tries again and finds it', { skip: process.platform === 'darwin' }, async (t) => {
  const m = await mousepad(t, 2)
  const r = await main({ steps: [{ menu: 'View' }, { check: 'Show Whitespace', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(m.on(), true)
})
