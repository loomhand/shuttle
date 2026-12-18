import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon } from './daemon.mts'
import type { W } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const doc = (active: boolean): W => ({ id: '1', title: '*Untitled 1 - Mousepad', role: 'window', pid: process.pid, active })
const dialog = (): W => ({ id: '2', title: 'Save As', role: 'dialog', pid: process.pid, active: true })

async function mousepad(t: { after(fn: () => void): void }, o: { at?: number; afterKey?: number }) {
  const keys: unknown[] = []
  let at = o.at ?? Infinity
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_key') { keys.push(args.keys); if (o.afterKey !== undefined && at === Infinity) at = Date.now() + o.afterKey }
    const ws = Date.now() >= at ? [doc(false), dialog()] : [doc(true)]
    const w = ws.find((x) => x.active) ?? doc(true)
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify({ window: w, truncated: false, nodes: [{ ref: 0, id: `${w.id}/1`, parent: -1, depth: 0, role: w.role, name: w.title, states: ['showing'] }] })
    return '{"ok":true}'
  })
  return keys
}

test('a step pinned to a window that is not open, with no earlier step that opens one, ends within the opening time and sends nothing', async (t) => {
  const keys = await mousepad(t, {})
  const started = Date.now()
  const r = await main({ steps: [{ window: 'Save As', key: 'ctrl+l' }, { window: 'Save As', type: '/tmp/out/t2.txt' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.step, 0)
  assert.equal(r.escalate?.reason, 'no window "Save As" is open, and no earlier step of this plan opens one; nothing was sent')
  assert.ok(Date.now() - started < 2000, `${Date.now() - started} ms`)
  assert.deepEqual(keys, [])
})

test('a step pinned to a window that the caller opened just before the plan waits for it', async (t) => {
  const keys = await mousepad(t, { at: Date.now() + 300 })
  const r = await main({ steps: [{ window: 'Save As', key: 'ctrl+l' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['ctrl+l'])
})

test('a step pinned to a window that an earlier key opens late waits for it past the opening time', async (t) => {
  const keys = await mousepad(t, { afterKey: 1500 })
  const r = await main({ steps: [{ key: 'ctrl+shift+s' }, { window: 'Save As', key: 'ctrl+l' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['ctrl+shift+s', 'ctrl+l'])
})
