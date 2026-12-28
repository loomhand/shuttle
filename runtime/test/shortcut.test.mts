import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const UNANSWERED = ['press_key: input_delivery_stalled: input was inserted and may still appear in the target', 'press_key: earlier_call_failed: ctrl+z on hwnd 5: matched AcceleratorKey `Ctrl+Z`, but Invoke / Toggle failed: InvokePattern.Invoke: 0x80004005, and an Invoke or Toggle may already have reached the target. No key messages were sent. The effect is unknown; inspect the target state before another action.', 'press_key: cua-driver closed the connection without an answer, as it does when it stops, so whether the call ran is not known: read the window before sending it again', 'cua-driver hotkey timed out, and it may still take effect: read the window before sending it again']
for (const error of [...UNANSWERED, 'declined by the user', 'press_key: foreground_unavailable: no input was sent']) {
  const stops = error !== 'press_key: foreground_unavailable: no input was sent'
  test(`a menu shortcut ${stops ? `${UNANSWERED.includes(error) ? 'that may have run' : 'the user declines'} stops without another action: ${error.slice(0, 40)}` : 'refused before sending falls back to its action'}`, { skip: process.platform === 'darwin' }, async (t) => {
    const win = { id: '1', title: 'Untitled', role: 'window', pid: process.pid, active: true }
    const nodes = [
      { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
      { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menu', name: 'Edit', states: ['showing'] },
      { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menuitem', name: 'Undo', states: ['showing'], shortcut: 'ctrl+z' },
    ]
    const calls: string[] = []
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
      if (tool === 'desk_key') { calls.push(String(args.keys)); if (args.keys === 'ctrl+z') return { text: error, error: true } }
      if (tool === 'desk_press') { calls.push(String(args.id)); return '{"ok":true,"how":"action"}' }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ click: 'Undo' }] })
    assert.equal(r.ok, !stops, JSON.stringify(r))
    if (stops) assert.equal(r.escalate?.reason, error)
    assert.deepEqual(calls, stops ? ['Escape', 'ctrl+z'] : ['Escape', 'ctrl+z', '1/3'])
  })
}

for (const open of [false, true]) {
  test(`a click on a menu entry ${open ? 'in an open menu closes it' : 'in a closed menu sends no Escape'} before the entry's shortcut`, { skip: process.platform === 'darwin' }, async (t) => {
    const win = { id: '1', title: 'Untitled 1 - LibreOffice Calc', role: 'window', pid: process.pid, active: true }
    const shown = open ? ['showing'] : []
    const nodes = [
      { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
      { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menu bar', name: '', states: ['showing'] },
      { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'Edit', states: ['showing'] },
      { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menu', name: 'Select', states: shown },
      { ref: 4, id: '1/5', parent: 3, depth: 4, role: 'menuitem', name: 'Select All', states: shown, shortcut: 'ctrl+shift+space' },
    ]
    const calls: string[] = []
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
      if (tool === 'desk_key') calls.push(String(args.keys))
      if (tool === 'desk_press') calls.push(String(args.id))
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ click: 'Select All' }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(calls, open ? ['Escape', 'Escape', 'ctrl+shift+space'] : ['ctrl+shift+space'])
  })
}

test('a click on a shortcut entry straight under a menu bar sends no Escape before the shortcut', { skip: process.platform === 'darwin' }, async (t) => {
  const win = { id: '1', title: 'Untitled', role: 'window', pid: process.pid, active: true }
  const nodes = [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menu bar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menuitem', name: 'Run', states: ['showing'], shortcut: 'ctrl+r' },
  ]
  const calls: string[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
    if (tool === 'desk_key') calls.push(String(args.keys))
    if (tool === 'desk_press') calls.push(String(args.id))
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Run' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(calls, ['ctrl+r'])
})

test('a click on a shortcut entry in two open menus that one Escape closes sends the shortcut after that Escape', { skip: process.platform !== 'linux' }, async (t) => {
  const win = { id: '1', title: 'Untitled 1 - Mousepad', role: 'window', pid: process.pid, active: true }
  const calls: string[] = []
  const nodes = () => {
    const shown = calls.length ? [] : ['showing']
    return [
      { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
      { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menu bar', name: '', states: ['showing'] },
      { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'Edit', states: ['showing'] },
      { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menu', name: 'Select', states: shown },
      { ref: 4, id: '1/5', parent: 3, depth: 4, role: 'menuitem', name: 'Select All', states: shown, shortcut: 'ctrl+shift+space' },
    ]
  }
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
    if (tool === 'desk_key') calls.push(String(args.keys))
    if (tool === 'desk_press') calls.push(String(args.id))
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Select All' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(calls, ['Escape', 'ctrl+shift+space'])
})
