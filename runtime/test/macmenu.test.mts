import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const win = { id: '1', title: 'Untitled', role: 'window', pid: process.pid, active: true }
const nodes = [
  { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Untitled', states: ['showing'] },
  { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
  { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'Edit', states: ['showing'], bounds: [100, 0, 40, 20] },
  { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: 'Select All', states: [], shortcut: 'cmd+a' },
]
const tree = (on: boolean, sub = '1/4') => [
  { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Untitled', states: ['showing'] },
  { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
  { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'Edit', states: ['showing'], bounds: [100, 0, 40, 20] },
  { ref: 3, id: sub, parent: 2, depth: 3, role: 'menu', name: 'Spelling and Grammar', states: [] },
  { ref: 4, id: '1/5', parent: 3, depth: 4, role: 'menuitemcheckbox', name: 'Check Spelling While Typing', states: on ? ['checked'] : [] },
]

for (const [name, step] of [
  ['on macOS a menu step runs the entry\'s accessibility action, not its keyboard shortcut', { menu: 'Edit > Select All' }],
  ['on macOS a click on a menu item runs the item\'s accessibility action, not its keyboard shortcut', { click: 'Select All' }],
] as const) {
  test(name, { skip: process.platform !== 'darwin' }, async (t) => {
    const calls: { tool: string; args: Record<string, unknown> }[] = []
    await daemon(t, ({ tool, args }) => {
      calls.push({ tool, args })
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes })
      if (tool === 'desk_press') return '{"ok":true,"how":"action"}'
      return '{"ok":true}'
    })
    const r = await main({ steps: [step] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.ok(calls.some((c) => c.tool === 'desk_press' && c.args.id === '1/4'), JSON.stringify(calls.map((c) => c.tool)))
    assert.ok(!calls.some((c) => c.tool === 'desk_key'), JSON.stringify(calls.filter((c) => c.tool === 'desk_key')))
  })
}

test('on macOS a menu toggle reads its mark after opening its menus, so a stale closed-menu mark neither skips nor repeats the press', { skip: process.platform !== 'darwin' }, async (t) => {
  let on = false
  const pressed: string[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: tree(on) })
    if (tool === 'desk_read') return JSON.stringify({ ...tree(on)[4], states: ['checked'] })
    if (tool === 'desk_press') { pressed.push(String(args.id)); if (args.id === '1/5') on = !on; return '{"ok":true,"how":"action"}' }
    return '{"ok":true}'
  })
  const step = { menu: 'Edit > Spelling and Grammar > Check Spelling While Typing', on: true }
  const first = await main({ steps: [step] })
  assert.equal(first.ok, true, JSON.stringify(first))
  assert.equal(on, true)
  const again = await main({ steps: [step] })
  assert.equal(again.ok, true, JSON.stringify(again))
  assert.equal(on, true)
  assert.equal(pressed.filter((id) => id === '1/5').length, 1, pressed.join(' '))
})

test('on macOS a menu toggle whose submenu is gone at the first open closes only the menus it opened', { skip: process.platform !== 'darwin' }, async (t) => {
  let on = false; let parentOpened = false; let open = 0; let stray = 0
  const sub = () => parentOpened ? '1/9' : '1/4'
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: tree(on, sub()) })
    if (tool === 'desk_press') {
      const id = String(args.id)
      if (id === '1/3') { parentOpened = true; open++ }
      else if (id === '1/4' || id === '1/9') { if (id !== sub()) return { text: `element ${id} is gone`, error: true }; open++ }
      else if (id === '1/5') on = !on
      return '{"ok":true,"how":"action"}'
    }
    if (tool === 'desk_key') { if (args.keys === 'Escape') { if (open) open--; else stray++ } return '{"ok":true}' }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ menu: 'Edit > Spelling and Grammar > Check Spelling While Typing', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(on, true)
  assert.deepEqual([open, stray], [0, 0])
})

test('on macOS a check on an unmarked menu entry, which shows no state, is refused with nothing sent, and its menu path with on sets it', { skip: process.platform !== 'darwin' }, async (t) => {
  let on = false
  const pressed: string[] = []
  const marked = () => tree(on).map((n) => n.id === '1/5' ? { ...n, role: on ? 'menuitemcheckbox' : 'menuitem' } : n)
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: args.menus ? marked() : marked().slice(0, 1) })
    if (tool === 'desk_press') { pressed.push(String(args.id)); if (args.id === '1/5') on = !on; return '{"ok":true,"how":"action"}' }
    return '{"ok":true}'
  })
  const refused = await main({ steps: [{ check: 'Check Spelling While Typing', on: true }] })
  assert.equal(refused.ok, false, JSON.stringify(refused))
  assert.equal(refused.escalate?.reason, 'menuitem "Check Spelling While Typing" shows no on or off state, so a check could run it as a command; nothing was sent: if it is a toggle, name its menus to set it, {menu: "Edit > Spelling and Grammar > Check Spelling While Typing", on: true}')
  assert.deepEqual([pressed, on], [[], false])
  const r = await main({ steps: [{ menu: 'Edit > Spelling and Grammar > Check Spelling While Typing', on: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(on, true)
  assert.equal(pressed.filter((id) => id === '1/5').length, 1, pressed.join(' '))
})

test('on macOS a check on a marked entry presses it once, and a check back on, now unmarked, is refused with nothing sent', { skip: process.platform !== 'darwin' }, async (t) => {
  let on = true
  const pressed: string[] = []
  const marked = () => tree(on).map((n) => n.id === '1/5' ? { ...n, role: on ? 'menuitemcheckbox' : 'menuitem' } : n)
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: marked() })
    if (tool === 'desk_read') return JSON.stringify(marked().find((n) => n.id === args.id))
    if (tool === 'desk_press') { pressed.push(String(args.id)); if (args.id === '1/5') on = !on; return '{"ok":true,"how":"action"}' }
    return '{"ok":true}'
  })
  const off = await main({ steps: [{ check: 'Check Spelling While Typing', on: false }] })
  assert.equal(off.ok, true, JSON.stringify(off))
  assert.deepEqual([pressed.filter((id) => id === '1/5').length, on], [1, false], pressed.join(' '))
  const back = await main({ steps: [{ check: 'Check Spelling While Typing', on: true }] })
  assert.equal(back.ok, false, JSON.stringify(back))
  assert.equal(back.escalate?.reason, 'menuitem "Check Spelling While Typing" shows no on or off state, so a check could run it as a command; nothing was sent: if it is a toggle, name its menus to set it, {menu: "Edit > Spelling and Grammar > Check Spelling While Typing", on: true}')
  assert.deepEqual([pressed.filter((id) => id === '1/5').length, on], [1, false], pressed.join(' '))
})

for (const [where, on, presses, keys] of [['in the submenu', true, [], ['Escape']], ['in the submenu', false, ['1/5'], []], ['at the top level', true, [], ['Escape']], ['at the top level', false, ['1/5'], []]] as const) {
  test(`on macOS a check ${on ? 'on' : 'off'} of a marked entry ${where} of a context menu ${on ? 'closes the menus' : 'presses it once'}`, { skip: process.platform !== 'darwin' }, async (t) => {
    let open = true
    const pressed: string[] = []; const sent: string[] = []
    const nodes = () => [
      { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Untitled', states: ['showing'] },
      ...(open ? [
        ...(where === 'in the submenu' ? [{ ref: 1, id: '1/3', parent: 0, depth: 1, role: 'menu', name: 'Spelling and Grammar', states: [] }] : []),
        { ref: 2, id: '1/5', parent: where === 'in the submenu' ? 1 : 0, depth: 2, role: 'menuitemcheckbox', name: 'Check Spelling While Typing', states: ['checked'] },
      ] : []),
    ]
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
      if (tool === 'desk_read') { const n = nodes().find((x) => x.id === args.id); return n ? JSON.stringify(n) : { text: `element ${String(args.id)} is gone`, error: true } }
      if (tool === 'desk_key') { sent.push(String(args.keys)); open = false }
      if (tool === 'desk_press') { pressed.push(String(args.id)); open = false; return '{"ok":true,"how":"action"}' }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ check: 'Check Spelling While Typing', on }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual([pressed, sent], [[...presses], [...keys]], JSON.stringify(r))
  })
}

for (const list of ['a context menu', 'an open pop-up list']) {
  test(`on macOS a check off of an entry of ${list} that still reads as on after the press ${list === 'a context menu' ? 'says that the state could not be confirmed' : 'stops'}`, { skip: process.platform !== 'darwin' }, async (t) => {
    let open = true
    const pressed: string[] = []
    const entry = { ref: 2, id: '1/5', parent: 1, depth: 2, role: 'menuitemcheckbox', name: 'Regular', states: ['checked'] }
    const nodes = () => [
      { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Untitled', states: ['showing'] },
      { ref: 1, id: '1/3', parent: 0, depth: 1, role: list === 'a context menu' ? 'menu' : 'combobox', name: 'style', states: ['showing'] },
      ...(open ? [entry] : []),
    ]
    await daemon(t, ({ tool, args }) => {
      if (tool === 'desk_windows') return JSON.stringify([win])
      if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: nodes() })
      if (tool === 'desk_read') return JSON.stringify(entry)
      if (tool === 'desk_press') { pressed.push(String(args.id)); open = false; return '{"ok":true,"how":"action"}' }
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ check: 'Regular', on: false }] })
    assert.deepEqual(pressed, ['1/5'])
    if (list === 'a context menu') {
      assert.equal(r.ok, true, JSON.stringify(r))
      assert.match(JSON.stringify(r), /its state after the press could not be confirmed/)
      assert.doesNotMatch(JSON.stringify(r), /"confirmed":true/)
    } else {
      assert.equal(r.ok, false, JSON.stringify(r))
      assert.match(r.escalate?.reason ?? '', /"Regular" is still on/)
    }
  })
}
