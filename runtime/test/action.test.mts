import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'

import { daemon, inMode } from './daemon.mts'
import { main as plan } from '../lib/gui_plan.mts'

test('a Linux step that only ran an accessibility action carries a caveat that no later step read its effect, and does not escalate', { skip: process.platform !== 'linux' }, async (t) => {
  const win = { id: '1.14/117', title: 'Untitled 1 - Mousepad', role: 'window', pid: 889, active: true }
  const nodes = [
    { ref: 0, id: '1.14/117', parent: -1, depth: 0, role: 'window', name: 'Untitled 1 - Mousepad', states: ['showing'] },
    { ref: 1, id: '1.14/400', parent: 0, depth: 1, role: 'button', name: 'Save', states: ['showing'], bounds: [420, 300, 80, 30] },
  ]
  let how = 'action'
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes, truncated: false })
    if (tool === 'desk_press') return JSON.stringify({ ok: true, how })
    return '{"ok":true}'
  })
  const blind = await plan({ steps: [{ click: 'Save' }] })
  assert.equal(blind.ok, true, JSON.stringify(blind))
  assert.equal(blind.escalate, undefined)
  assert.deepEqual(blind.caveats?.map((c) => c.step), [0], JSON.stringify(blind))
  const read = await plan({ steps: [{ click: 'Save' }, { verify: 'Save', enabled: true }] })
  assert.equal(read.ok, true, JSON.stringify(read))
  assert.equal(read.caveats, undefined, JSON.stringify(read))
  how = 'select'
  const selected = await plan({ steps: [{ click: 'Save' }] })
  assert.deepEqual(selected.caveats?.map((c) => c.step), [0], JSON.stringify(selected))
  how = 'click'
  const clicked = await plan({ steps: [{ click: 'Save' }] })
  assert.equal(clicked.ok, true, JSON.stringify(clicked))
  assert.equal(clicked.caveats, undefined, JSON.stringify(clicked))
})

test('a Linux accessibility action that moves the focus late, as a GTK 4 button does, is waited out before the next step types or presses a key', { skip: process.platform !== 'linux' }, async (t) => {
  const got = await newTab(t, 300)
  assert.deepEqual(got.map((g) => g.into), ['some text -> new tab', 'ctrl+v -> new tab'])
})

test('a Linux accessibility action that leaves the focus where it was delays the next type or key step by half a second at most', { skip: process.platform !== 'linux' }, async (t) => {
  const got = await newTab(t, Infinity)
  assert.deepEqual(got.map((g) => g.into), ['some text -> old tab', 'ctrl+v -> old tab'])
  assert.ok(got.every((g) => g.ms < 700), JSON.stringify(got))
})

test('a shown match in a tree without bounds, as GTK 4 gives, is clicked without a model pick', async (t) => {
  const win = { id: '1.20/5', title: 'Untitled - Text Editor', role: 'window', pid: 901, active: true }
  const nodes = [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: 'Untitled - Text Editor', states: ['showing'] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'button', name: 'Save', states: ['showing'] },
    { ref: 2, id: '1.20/7', parent: 0, depth: 1, role: 'button', name: 'Open', states: ['showing'] },
  ]
  const tools: string[] = []
  await daemon(t, ({ tool }) => {
    tools.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes, truncated: false })
    if (tool === 'desk_press') return JSON.stringify({ ok: true, how: 'click' })
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Save' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.trace?.[0]?.how, 'ax', JSON.stringify(r.trace))
  assert.ok(!tools.some((x) => x.startsWith('model_')), tools.join(' '))
})

test('the step after a click, and the end of the plan, take the window list the click settled on instead of listing the windows again', async (t) => {
  const { lists, tools } = await twoClicks(t)
  assert.deepEqual(lists, [1, 1], tools.join(' '))
})

test('the step after a settle lists the windows again when another daemon call came after the settle', async (t) => {
  const { lists, tools } = await twoClicks(t, { after: 'Untitled - Text Editor' })
  assert.equal(lists[0], 3, tools.join(' '))
})

test('a settle that ends with no front window leaves the next step to list the windows again', async (t) => {
  const { lists, tools } = await twoClicks(t, { handoff: true })
  assert.equal(lists[0], 2, tools.join(' '))
})

test('a click on a checkbox or a text field waits for no window to open, and a click on a button, a tab, an expanded field, a field of a web page or a right click does', async (t) => {
  const win = { id: '1.20/5', title: 'Untitled - Text Editor', role: 'window', pid: 901, active: true }
  const nodes = [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'], bounds: [0, 0, 400, 300] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'checkbox', name: 'Wrap', states: ['showing'], bounds: [10, 10, 100, 20] },
    { ref: 2, id: '1.20/7', parent: 0, depth: 1, role: 'textbox', name: 'Find', states: ['showing'], bounds: [10, 40, 100, 20] },
    { ref: 3, id: '1.20/8', parent: 0, depth: 1, role: 'textbox', name: 'Path', states: ['showing', 'expanded'], bounds: [10, 70, 100, 20] },
    { ref: 4, id: '1.20/9', parent: 0, depth: 1, role: 'button', name: 'Save', states: ['showing'], bounds: [10, 100, 100, 20] },
    { ref: 5, id: '1.20/10', parent: 0, depth: 1, role: 'document', name: 'Help', states: ['showing'], bounds: [10, 130, 300, 100] },
    { ref: 6, id: '1.20/11', parent: 5, depth: 2, role: 'textbox', name: 'Search', states: ['showing'], bounds: [20, 140, 100, 20] },
    { ref: 7, id: '1.20/12', parent: 0, depth: 1, role: 'tab', name: 'Notes', states: ['showing'], bounds: [10, 240, 60, 20] },
  ]
  const tools: string[] = []
  await daemon(t, ({ tool, args }) => {
    tools.push(args.waiting ? 'wait' : tool)
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes, truncated: false })
    if (tool === 'desk_press') return JSON.stringify({ ok: true, how: 'click' })
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Wrap' }, { click: 'Find' }, { click: 'Path' }, { click: 'Save' }, { click: 'Notes' }, { click: 'Search' }, { click: 'Find', button: 'right' }, { click: 'Wrap' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  const settled = tools.join(' ').split(/desk_press|desk_click/).slice(1, -1).map((after) => after.includes('wait'))
  assert.deepEqual(settled, [false, false, true, true, true, true, true], tools.join(' '))
})

test('a plan that ends on a click on a checkbox or a text field waits 150 ms at its end for a window to open, and one that ends on a button click waits longer', async (t) => {
  const win = { id: '1.20/5', title: 'Untitled - Text Editor', role: 'window', pid: 901, active: true }
  const nodes = [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'], bounds: [0, 0, 400, 300] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'checkbox', name: 'Wrap', states: ['showing'], bounds: [10, 10, 100, 20] },
    { ref: 2, id: '1.20/7', parent: 0, depth: 1, role: 'textbox', name: 'Find', states: ['showing'], bounds: [10, 40, 100, 20] },
    { ref: 3, id: '1.20/9', parent: 0, depth: 1, role: 'button', name: 'Save', states: ['showing'], bounds: [10, 70, 100, 20] },
  ]
  const real = Date.now; let now = real()
  Date.now = () => now
  t.after(() => { Date.now = real })
  let pressed = 0
  let last = 0
  await daemon(t, ({ tool, args }) => {
    if (args.waiting) { now += 10; last = now }
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes, truncated: false })
    if (tool === 'desk_press') { pressed = last = now; return JSON.stringify({ ok: true, how: 'click' }) }
    return '{"ok":true}'
  })
  const waited: number[] = []
  for (const click of ['Wrap', 'Find', 'Save']) {
    const r = await plan({ steps: [{ click }] })
    assert.equal(r.ok, true, JSON.stringify(r))
    waited.push(last - pressed)
  }
  assert.ok(waited.slice(0, 2).every((ms) => ms >= 140 && ms < 200), String(waited))
  assert.ok((waited[2] ?? 0) >= 700, String(waited))
})

test('an alert that opens 100 ms after a plan ended on a checkbox click still stops that plan at its end', async (t) => {
  const win = { id: '1.20/5', title: 'Untitled - Text Editor', role: 'window', pid: 901, active: true }
  const alert = { id: '1.20/30', title: 'Warning', role: 'alert', pid: 901, active: true }
  const nodes = [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'], bounds: [0, 0, 400, 300] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'checkbox', name: 'Wrap', states: ['showing'], bounds: [10, 10, 100, 20] },
  ]
  const warning = [
    { ref: 0, id: '1.20/30', parent: -1, depth: 0, role: 'alert', name: 'Warning', states: ['showing'], bounds: [100, 100, 200, 100] },
    { ref: 1, id: '1.20/31', parent: 0, depth: 1, role: 'button', name: 'OK', states: ['showing'], bounds: [150, 160, 60, 20] },
  ]
  let opens = Infinity
  await daemon(t, ({ tool }) => {
    const open = Date.now() >= opens
    if (tool === 'desk_windows') return JSON.stringify(open ? [{ ...win, active: false }, alert] : [win])
    if (tool === 'desk_snapshot') return JSON.stringify(open ? { window: alert, nodes: warning, truncated: false } : { window: win, nodes, truncated: false })
    if (tool === 'desk_press') { opens = Date.now() + 100; return JSON.stringify({ ok: true, how: 'click' }) }
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Wrap' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'the plan ended with "Warning" still in front', JSON.stringify(r))
})

async function newTab(t: TestContext, after: number) {
  const win = { id: '1.20/5', title: 'New Document (Draft) - Text Editor', role: 'window', pid: 901, active: true }
  let pressed = 0
  const moved = () => pressed > 0 && Date.now() - pressed > after
  const view = (id: string, on: boolean) => ({ ref: 0, id, parent: 0, depth: 1, role: 'textbox', name: '', states: on ? ['showing', 'focused'] : ['showing'] })
  const nodes = () => [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'button', name: 'New tab', states: ['showing'] },
    { ...view('1.20/7', !moved()), ref: 2 },
    ...(moved() ? [{ ...view('1.20/8', true), ref: 3 }] : []),
  ]
  const got: { into: string; ms: number }[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes: nodes(), truncated: false })
    if (tool === 'desk_read') return JSON.stringify(nodes().find((n) => n.id === args.id))
    if (tool === 'desk_press') { pressed = Date.now(); return '{"ok":true,"how":"action"}' }
    if (tool === 'desk_type' || tool === 'desk_key') got.push({ into: `${String(args.text ?? args.keys)} -> ${moved() ? 'new tab' : 'old tab'}`, ms: Date.now() - pressed })
    return '{"ok":true}'
  })
  const typed = await plan({ steps: [{ click: 'New tab' }, { type: 'some text' }] })
  assert.equal(typed.ok, true, JSON.stringify(typed))
  pressed = 0
  const keyed = await plan({ steps: [{ click: 'New tab' }, { key: 'ctrl+v' }] })
  assert.equal(keyed.ok, true, JSON.stringify(keyed))
  return got
}

async function twoClicks(t: TestContext, o: { after?: string; handoff?: boolean } = {}) {
  const win = { id: '1.20/5', title: 'Untitled - Text Editor', role: 'window', pid: 901, active: true }
  const nodes = [
    { ref: 0, id: '1.20/5', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] },
    { ref: 1, id: '1.20/6', parent: 0, depth: 1, role: 'button', name: 'Save', states: ['showing'] },
    { ref: 2, id: '1.20/7', parent: 0, depth: 1, role: 'button', name: 'Open', states: ['showing'] },
  ]
  const tools: string[] = []
  const real = Date.now; let now = real()
  Date.now = () => now
  t.after(() => { Date.now = real })
  await daemon(t, ({ tool, args }) => {
    if (args.waiting) now += 10
    else tools.push(tool)
    const handedOff = !!o.handoff && tools.at(-2) === 'desk_press' && tools.indexOf('desk_press') === tools.length - 2
    if (tool === 'desk_windows') return JSON.stringify([{ ...win, active: !handedOff }])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes, truncated: false })
    if (tool === 'desk_press') return JSON.stringify({ ok: true, how: 'click' })
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Save', ...(o.after ? { after: o.after } : {}) }, { click: 'Open' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  const first = tools.indexOf('desk_press'), second = tools.indexOf('desk_press', first + 1)
  const count = (x: string[]) => x.filter((y) => y === 'desk_windows').length
  return { lists: [count(tools.slice(first + 1, second)), count(tools.slice(second + 1))], tools }
}

test('a foreground press or pointer click the driver suspects changed nothing carries a caveat, as does one auto ran in the foreground', async (t) => {
  const NOOP = [{ step: 1, note: 'the input was sent, and the driver saw nothing change where it expected a change; no later step read its effect' }]
  const doc = { id: '1', title: 'Untitled - Notepad', role: 'window', pid: 4, active: true }
  const nodes = [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: doc.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Export', states: ['showing'], bounds: [420, 300, 80, 30] },
  ]
  let ws = [doc]; let input: { input?: 'foreground' } = {}
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify({ window: doc, nodes, truncated: false })
    if (tool === 'desk_read') return JSON.stringify(nodes.find((n) => n.id === args.id))
    if (tool === 'desk_at') return JSON.stringify({ found: nodes[1], path: [{ id: doc.id, role: 'window', name: doc.title }], pid: doc.pid })
    if (tool === 'desk_press') return JSON.stringify({ ok: true, how: 'click', ...input, effect: 'suspected_noop' })
    if (tool === 'desk_click') return JSON.stringify({ ok: true, effect: 'suspected_noop' })
    return '{"ok":true}'
  })
  const pressed = await plan({ steps: [{ app: 'Notepad' }, { click: 'Export' }] })
  assert.equal(pressed.ok, true, JSON.stringify(pressed))
  assert.deepEqual(pressed.caveats, NOOP, JSON.stringify(pressed))
  const twice = await plan({ steps: [{ app: 'Notepad' }, { click: 'Export', count: 2 }] })
  assert.equal(twice.ok, true, JSON.stringify(twice))
  assert.deepEqual(twice.caveats, NOOP, JSON.stringify(twice))
  const auto = await inMode('auto')
  ws = [{ id: 'c', title: 'Calculator', role: 'window', pid: 9, active: true }, { ...doc, active: false }]
  const behind = await auto({ steps: [{ app: 'Notepad' }, { click: 'Export' }] })
  assert.equal(behind.caveats, undefined, JSON.stringify(behind))
  input = { input: 'foreground' }
  const fell = await auto({ steps: [{ app: 'Notepad' }, { click: 'Export' }] })
  assert.equal(fell.ok, true, JSON.stringify(fell))
  assert.deepEqual(fell.caveats, NOOP, JSON.stringify(fell))
})

test('a foreground menu entry run by its shortcut that the driver suspects changed nothing carries the caveat', { skip: process.platform === 'darwin' }, async (t) => {
  const doc = { id: '1', title: 'Untitled - Notepad', role: 'window', pid: 4, active: true }
  const nodes = [
    { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: doc.title, states: ['showing'] },
    { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] },
    { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'menu', name: 'File', states: ['showing'] },
    { ref: 3, id: '1/4', parent: 2, depth: 3, role: 'menuitem', name: 'Export', states: ['showing'], shortcut: 'ctrl+e' },
  ]
  const keys: string[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([doc])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: doc, nodes, truncated: false })
    if (tool === 'desk_key') { keys.push(String(args.keys)); if (args.keys === 'ctrl+e') return JSON.stringify({ ok: true, effect: 'suspected_noop' }) }
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Export' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['Escape', 'ctrl+e'])
  assert.deepEqual(r.caveats, [{ step: 0, note: 'the input was sent, and the driver saw nothing change where it expected a change; no later step read its effect' }], JSON.stringify(r))
})

test('a foreground macOS click whose reply says it could not be confirmed leaves a plan that no later step reads unconfirmed', { skip: process.platform !== 'darwin' }, async (t) => {
  const win = { id: '1', title: 'Inspector', role: 'window', pid: 4, active: true }
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Show', states: ['showing'], bounds: [300, 250, 40, 20] }
  const note = 'the app did not come to the front before the input'
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, nodes: [{ ref: 0, id: '1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] }, button], truncated: false })
    if (tool === 'desk_read') return JSON.stringify(button)
    if (tool === 'desk_at') return JSON.stringify({ window: win, found: button, path: [], at: null })
    if (tool === 'desk_press' || tool === 'desk_click') return JSON.stringify({ ok: true, how: 'click', unverified: note })
    return '{"ok":true}'
  })
  for (const click of [{ click: 'Show' }, { click: 'Show', button: 'right' as const }]) {
    const r = await plan({ steps: [click] })
    assert.equal(r.ok, false, JSON.stringify(r))
    assert.deepEqual(r.unverified, [{ step: 0, note }], JSON.stringify(r))
  }
})

test('a dialog that opens half a second after the last step still stops the plan at its end', async (t) => {
  const doc = { id: '1', title: 'Untitled - Editor', role: 'window', pid: process.pid, active: true }
  const dialog = { id: '2', title: 'Confirm', role: 'dialog', pid: process.pid, active: true }
  const nodes = [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: doc.title, states: ['showing'] }, { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Go', states: ['showing'] }]
  let opened = Infinity
  await daemon(t, ({ tool }) => {
    const open = Date.now() > opened
    const ws = open ? [dialog, { ...doc, active: false }] : [doc]
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify(open ? { window: dialog, truncated: false, nodes: [{ ref: 0, id: '2/1', parent: -1, depth: 0, role: 'dialog', name: 'Confirm', states: ['showing'] }] } : { window: doc, truncated: false, nodes })
    if (tool === 'desk_press') { opened = Date.now() + 500; return JSON.stringify({ ok: true, how: 'action' }) }
    return '{"ok":true}'
  })
  const r = await plan({ steps: [{ click: 'Go' }] })
  assert.equal(r.escalate?.reason, 'the plan ended with "Confirm" still in front', JSON.stringify(r))
})
