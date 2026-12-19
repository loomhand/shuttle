import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

async function saveAs(t: TestContext, o: { openAfter?: number; filledAfter?: number; frontless?: boolean }) {
  const doc = { id: '1', title: 'a.txt - Notepad', role: 'window', pid: process.pid, active: true }
  const dialog = { id: '2', title: 'Save as', role: 'dialog', pid: process.pid, active: true }
  let pressed = 0; let value = ''; let selected = false; let saved = false
  const open = () => pressed > 0 && Date.now() - pressed > (o.openAfter ?? -1) && !saved
  const filled = () => Date.now() - pressed > (o.filledAfter ?? -1)
  const field = () => ({ ref: 1, id: '2/2', parent: 0, depth: 1, role: 'textbox', name: 'File name:', states: ['showing', 'focused'], bounds: [10, 10, 100, 20], value })
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(open() ? [{ ...doc, active: false }, dialog] : [{ ...doc, active: !o.frontless || pressed === 0 }])
    if (tool === 'desk_snapshot' && args.window === 'Save as') return JSON.stringify({ window: dialog, truncated: false, nodes: [{ ref: 0, id: '2/1', parent: -1, depth: 0, role: 'dialog', name: 'Save as', states: ['showing'] }, ...(filled() ? [field()] : [])] })
    if (tool === 'desk_snapshot') return JSON.stringify({ window: doc, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: doc.title, states: ['showing'] }, { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Save as', states: ['showing'], bounds: [10, 10, 60, 20] }] })
    if (tool === 'desk_read') return JSON.stringify(field())
    if (tool === 'desk_press') { pressed ||= Date.now(); return '{"ok":true,"how":"action"}' }
    if (tool === 'desk_key' && /^(cmd|ctrl)\+a$/.test(String(args.keys))) selected = true
    if (tool === 'desk_key' && /^return$/i.test(String(args.keys))) saved = true
    if (tool === 'desk_type') { value = selected ? String(args.text) : value + String(args.text); selected = false }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Save as' }, { set: 'File name:', value: 'C:\\a.txt' }, { key: 'Return' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(value, 'C:\\a.txt')
  assert.equal(saved, true)
}

test('a step whose target is missing waits for the window the step before opened, then runs there', (t) => saveAs(t, { openAfter: 600 }))

test('a step waits until the late window holds its target, as a dialog fills its tree after it shows', (t) => saveAs(t, { openAfter: 600, filledAfter: 1100 }))

test('a step in a dialog that is already in front but still empty waits for its target', (t) => saveAs(t, { filledAfter: 700 }))

test('a step that finds no window in front while a dialog opens waits for it', (t) => saveAs(t, { openAfter: 600, frontless: true }))

for (const [how, between, frontless] of [
  ['an if_shown step that is skipped', { click: 'OK', window: 'Replace file?', if_shown: true, timeout_ms: 200 }, false],
  ['an if_shown step that is skipped while no window is in front', { click: 'OK', window: 'Replace file?', if_shown: true, timeout_ms: 200 }, true],
  ['a step pinned to the window of the key that sends nothing', { check: 'Wrap', on: true, window: 'a.txt - Notepad' }, false],
] as const) {
  test(`a path typed after a save shortcut and ${how} still waits for the late save dialog`, async (t) => {
    const doc = { id: '1', title: 'a.txt - Notepad', role: 'window', pid: process.pid, active: true }
    const dialog = { id: '2', title: 'Save as', role: 'dialog', pid: process.pid, active: true }
    const wrap = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'checkbox', name: 'Wrap', states: ['showing', 'checked'], bounds: [10, 10, 60, 20] }
    let keyed = 0; let saved = false
    const typed: string[] = []
    const front = () => keyed > 0 && Date.now() - keyed > 600 && !saved ? dialog : doc
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_windows') return JSON.stringify(front() === dialog ? [{ ...doc, active: false }, dialog] : [{ ...doc, active: !frontless || keyed === 0 || saved }])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: args.window === dialog.title ? dialog : doc, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: args.window === dialog.title ? 'dialog' : 'window', name: String(args.window), states: ['showing'] }, ...(args.window === doc.title ? [wrap] : [])] })
      if (tool === 'desk_read') return JSON.stringify(wrap)
      if (tool === 'desk_key') keyed ||= Date.now()
      if (tool === 'desk_type') { typed.push(front().title); saved = front() === dialog }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ key: 'ctrl+s' }, between, { type: '/tmp/b.txt\n' }] })
    assert.deepEqual([r.ok, typed], [true, [dialog.title]], JSON.stringify(r))
  })
}
