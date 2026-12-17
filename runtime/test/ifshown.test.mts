import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

import { daemon, desktop, root } from './daemon.mts'
import type { W } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const doc = (): W => ({ id: '1', title: 'notes.txt - Editor', role: 'window', pid: process.pid, active: true })
const question = (): W => ({ id: '2', title: 'Save changes?', role: 'dialog', pid: process.pid, active: true })
const discard = { click: 'Don\'t Save', window: 'Save changes?', if_shown: true, timeout_ms: 50 }
const lastRun = () => JSON.parse(readFileSync(`${process.env.SHUTTLE_FLOWS}/.runs.jsonl`, 'utf8').trim().split('\n').at(-1) ?? '') as { steps: { skipped?: boolean }[]; escalate?: { step?: number; reason?: string } }

for (const [why, ws] of [['no window', [doc()]], ['only another app\'s window', [doc(), { id: '9', title: 'Save changes? - Notes', role: 'window', pid: 77, active: false }]]] as const) {
  test(`an if_shown step is skipped with nothing sent when ${why} has its title`, async (t) => {
    const d = desktop([...ws])
    await daemon(t, d.reply)
    const r = await main({ steps: [discard] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.equal(r.trace?.[0]?.skipped, true, JSON.stringify(r.trace))
    assert.deepEqual(d.calls.map((c) => c.tool).filter((x) => !['desk_windows', 'desk_wait', 'desk_snapshot'].includes(x)), [])
    assert.equal(lastRun().steps[0]?.skipped, true)
  })
}

test('an if_shown step whose window is listed runs in it', async (t) => {
  const pressed: unknown[] = []
  let open = true
  const nodes = [
    { ...root('dialog', 'Save changes?'), id: '2/1' },
    { ref: 1, id: '2/2', parent: 0, depth: 1, role: 'button', name: 'Don\'t Save', states: ['showing'], bounds: [10, 10, 80, 20] },
  ]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(open ? [{ ...doc(), active: false }, question()] : [doc()])
    if (tool === 'desk_snapshot') return JSON.stringify(args.window === 'Save changes?' ? { window: question(), truncated: false, nodes } : { window: doc(), truncated: false, nodes: [root('window', doc().title)] })
    if (tool === 'desk_press') { pressed.push(args.id); open = false; return JSON.stringify({ ok: true, how: 'action' }) }
    if (tool === 'desk_read') return JSON.stringify(nodes.find((n) => n.id === args.id))
    return '{"ok":true}'
  })
  const r = await main({ steps: [discard] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(pressed, ['2/2'])
  assert.equal(r.trace?.[0]?.skipped, undefined, JSON.stringify(r.trace))
})

test('a plan with a malformed if_shown step runs nothing', async (t) => {
  const d = desktop([doc()])
  await daemon(t, d.reply)
  for (const [step, reason] of [
    [{ click: 'Don\'t Save', if_shown: true }, 'if_shown needs window, and goes on a menu, click, check, set, type, key or close step'],
    [{ wait: 'Save changes?', window: 'Save changes?', if_shown: true }, 'if_shown needs window, and goes on a menu, click, check, set, type, key or close step'],
    [{ ...discard, if_shown: 'yes' }, 'if_shown takes true or false'],
    [{ ...discard, timeout_ms: 0 }, 'timeout_ms takes a whole number of milliseconds from 1 to 90000, the run\'s limit'],
  ] as const) {
    const r = await main({ steps: [step as never] })
    assert.equal(r.escalate?.reason, `step 0: ${reason}; nothing ran`, JSON.stringify(step))
  }
  assert.deepEqual(d.calls, [])
})

test('a plan whose if_shown window is empty once params fill it runs nothing', async (t) => {
  const d = desktop([doc(), question()])
  await daemon(t, d.reply)
  for (const dialog of ['', '...']) {
    const r = await main({ steps: [{ key: 'Return', window: '{{dialog}}', if_shown: true }], params: { dialog } })
    assert.equal(r.escalate?.reason, 'step 0: if_shown needs a window name that is not empty once params fill it and title matching drops underscores, ellipses, a trailing colon and spaces; nothing ran', dialog)
  }
  assert.deepEqual(d.calls, [])
})

test('the run log keeps the step and reason a plan stopped at, without the reason of a password step', async (t) => {
  const d = desktop([{ ...doc(), active: false }, { id: '3', title: 'Login', role: 'dialog', pid: process.pid, active: true, modal: 'hidden', blocks: doc().title } as W])
  await daemon(t, d.reply)
  const waited = await main({ steps: [{ wait: 'Nowhere', timeout_ms: 50 }] })
  assert.equal(waited.ok, false, JSON.stringify(waited))
  assert.deepEqual(lastRun().escalate, { step: 0, reason: waited.escalate?.reason })
  const typed = await main({ steps: [{ type: 'hunter2', secret: true }] })
  assert.equal(typed.ok, false, JSON.stringify(typed))
  assert.deepEqual(lastRun().escalate, { step: 0 })
})
