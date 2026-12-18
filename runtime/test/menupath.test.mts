import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const win = { id: '1', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true }
const nodes = [
  { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
  { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
  { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'File', states: ['showing'], bounds: [0, 0, 40, 20] },
  { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: 'Save As...', states: [] },
]

for (const menu of ['File -> Save As...', 'File>Save As...']) {
  test(`a menu path written as "${menu}" runs its entry by the accessibility tree and asks no model`, async (t) => {
    const calls: { tool: string; args: Record<string, unknown> }[] = []
    await daemon(t, ({ tool, args }) => {
      calls.push({ tool, args })
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
      if (tool === 'desk_read') return JSON.stringify(nodes.find((n) => n.id === args.id))
      if (tool === 'desk_press') return '{"ok":true,"how":"click"}'
      if (tool.startsWith('model_')) return { text: 'model request failed: dns error', error: true }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ menu }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(calls.filter((c) => c.tool === 'desk_press').map((c) => c.args.id), ['1/4'])
    assert.deepEqual(calls.filter((c) => c.tool.startsWith('model_')), [])
  })
}
