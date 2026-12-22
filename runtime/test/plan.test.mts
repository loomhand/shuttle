import assert from 'node:assert/strict'
import { mkdirSync, writeFileSync } from 'node:fs'
import { test } from 'node:test'

import { daemon, root } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

test('a plan with a malformed step or an unfilled param makes no desk call', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => { calls.push(tool); return '[]' })
  const two = await main({ steps: [{ click: 'OK', key: 'Return' }] })
  assert.match(two.escalate?.reason ?? '', /needs exactly one op/)
  const gap = await main({ steps: [{ type: '{{name}}' }] })
  assert.match(gap.escalate?.reason ?? '', /no value for \{\{name\}\}/)
  const url = await main({ steps: [{ click: 'Pay', web: { url: 'https://x/{{page}}' } }] })
  assert.match(url.escalate?.reason ?? '', /no value for \{\{page\}\}/)
  assert.deepEqual(calls, [])
})

test('a foreground type or key step that names a window brings it to the front first, and sends nothing when no such window opens', async (t) => {
  const ws = [{ id: '1', title: 'Terminal', role: 'window', pid: 3, active: true }, { id: '2', title: 'notes.txt - Editor', role: 'window', pid: 4, active: false }]
  const calls: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([...ws].sort((a, b) => Number(b.active) - Number(a.active)))
    if (tool === 'desk_snapshot') return JSON.stringify({ window: ws.find((w) => w.title === args.window), nodes: [], truncated: false })
    if (tool === 'desk_focus') { calls.push(['focus', args.window, args.pid]); for (const w of ws) w.active = w.title === args.window; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_type' || tool === 'desk_key') calls.push([tool, args.text ?? args.keys])
    return '{"ok":true}'
  })
  for (const [step, call] of [[{ type: 'hi', window: 'Editor' }, ['desk_type', 'hi']], [{ key: 'ctrl+b', window: 'Editor' }, ['desk_key', 'ctrl+b']]] as const) {
    ws.forEach((w, i) => { w.active = i === 0 }); calls.length = 0
    const r = await main({ steps: [step] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(calls, [['focus', 'notes.txt - Editor', 4], call])
    const again = await main({ steps: [step] })
    assert.equal(again.ok, true, JSON.stringify(again))
    assert.deepEqual(calls.slice(2), [call])
    const none = await main({ steps: [{ ...step, window: 'Paint' }] })
    assert.equal(none.escalate?.reason, 'no window "Paint" is open, and no earlier step of this call opens one; nothing was sent')
    assert.equal(calls.length, 3)
  }
})

test('a step that names its window waits for a slow raise, and sends nothing when another window or none is in front after it', async (t) => {
  const ws = [{ id: '1', title: 'Terminal', role: 'window', pid: 3, active: true }, { id: '2', title: 'notes.txt - Editor', role: 'window', pid: 4, active: false }]
  const typed: unknown[] = []; let lag = 0; let due = 0
  await daemon(t, ({ tool, args }) => {
    if (due && Date.now() >= due) { due = 0; ws.forEach((w, i) => { w.active = i === 1 }) }
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify({ window: ws.find((w) => w.title === args.window), nodes: [], truncated: false })
    if (tool === 'desk_focus') { due = Date.now() + lag; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_type') typed.push([args.text, ws.find((w) => w.active)?.id])
    return '{"ok":true}'
  })
  lag = 100
  const slow = await main({ steps: [{ type: 'hi', window: 'Editor' }] })
  assert.equal(slow.ok, true, JSON.stringify(slow))
  assert.deepEqual(typed, [['hi', '2']])
  ws.forEach((w, i) => { w.active = i === 0 }); lag = 60_000
  const never = await main({ steps: [{ type: 'hi', window: 'Editor' }] })
  assert.equal(never.escalate?.reason, '"Terminal" is in front of "notes.txt - Editor", the window this step names; nothing was sent', JSON.stringify(never))
  assert.equal(typed.length, 1)
  ws.forEach((w) => { w.active = false })
  const none = await main({ steps: [{ type: 'hi', window: 'Editor' }] })
  assert.equal(none.escalate?.reason, 'no window is in front after "notes.txt - Editor", the window this step names, was brought there; nothing was sent', JSON.stringify(none))
  assert.equal(typed.length, 1)
})

test('a step that names its window sends nothing when another window came to the front while the model judged the one in front', async (t) => {
  const win = (id: string, title: string, active: boolean) => ({ id, title, role: 'window', pid: 4, active })
  let ws = [win('1', 'Editor', true)]; const keys: unknown[] = []
  await daemon(t, async ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify({ window: ws[0], nodes: [], truncated: false })
    if (tool === 'model_decide') {
      await new Promise((r) => setTimeout(r, 50))
      ws = [win('3', 'Delete everything', true), win('2', 'Draft', false)]
      return JSON.stringify({ answers: { is: { probability: 0.9 } }, usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 }, served: { model: 'm', build: null, id: null } })
    }
    if (tool === 'desk_key') { keys.push(args.keys); ws = [win('2', 'Draft', true)] }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ key: 'ctrl+n' }, { key: 'return', window: 'Compose' }] })
  assert.equal(r.escalate?.reason, '"Delete everything" is in front of "Draft", the window this step names; nothing was sent', JSON.stringify(r))
  assert.deepEqual(keys, ['ctrl+n'])
})

test('a step that names its window goes into a window of that name a key before it opened, and sends nothing to an alert of that name or an untitled dialog over it', async (t) => {
  const win = (id: string, title: string, active: boolean, role = 'window', owner?: string) => ({ id, title, role, pid: 4, active, ...(owner ? { owner } : {}) })
  for (const [title, role, goes] of [['Untitled 2 - Editor', 'window', true], ['Untitled 1 - Editor', 'dialog', true], ['Editor', 'alert', false], ['', 'dialog', false]] as const) {
    const opened = win('2', title, true, role, role === 'window' ? undefined : '1')
    let ws = [win('1', 'Untitled 1 - Editor', true)]; let due = 0; const typed: unknown[] = []
    await daemon(t, ({ tool, args }) => {
      if (due && Date.now() >= due) { due = 0; ws = [opened, win('1', 'Untitled 1 - Editor', false)] }
      if (tool === 'desk_windows') return JSON.stringify(ws)
      if (tool === 'desk_snapshot') return JSON.stringify({ window: ws[0], nodes: [{ ref: 0, id: 'r/0', parent: -1, depth: 0, role: ws[0]?.role, name: title, states: ['showing'] }], truncated: false })
      if (tool === 'desk_key') due = Date.now() + 60
      if (tool === 'desk_type') typed.push([args.text, ws[0]?.id])
      return '{"ok":true}'
    })
    const r = await main({ steps: [{ key: 'ctrl+n' }, { type: 'hi', window: 'Editor' }] })
    assert.deepEqual(typed, goes ? [['hi', '2']] : [], `${title} ${role} ${JSON.stringify(r)}`)
    if (!goes) assert.match(String(r.escalate?.reason), /is in front of "Untitled 1 - Editor".*nothing was sent$/)
  }
})

test('a step with no window after one that names its window stays in that window under an untitled popup', async (t) => {
  const win = (id: string, title: string, active: boolean) => ({ id, title, role: 'window', pid: 4, active })
  const ws = [win('1', 'Alpha', true), win('2', 'Beta', false)]
  const read: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') {
      read.push(args.window)
      return JSON.stringify({ window: ws.find((w) => w.title === args.window), nodes: [{ ref: 1, id: `${args.window}/1`, parent: 0, depth: 1, role: 'button', name: 'Go', states: ['showing'], bounds: [10, 10, 20, 20] }], truncated: false })
    }
    if (tool === 'desk_focus') { for (const w of ws) w.active = w.title === args.window; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_type') { for (const w of ws) w.active = false; ws.unshift(win('3', '', true)) }
    return '{"ok":true,"how":"click"}'
  })
  const r = await main({ steps: [{ click: 'Go', window: 'Alpha' }, { type: 'x', window: 'Beta' }, { click: 'Go' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(read.filter((x) => x !== undefined).at(-1), 'Beta', JSON.stringify(read))
})

test('a check that does not flip traces the state it found, not the one it wanted', async (t) => {
  const win = { id: '1', title: 'Preferences', role: 'dialog', pid: process.pid, active: true }
  const box = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'checkbox', name: 'Wrap lines', states: ['showing'], bounds: [10, 10, 20, 20] }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root('dialog', 'Preferences'), box] })
    if (tool === 'desk_read') return JSON.stringify(box)
    if (tool === 'desk_press') return '{"ok":true,"how":"click"}'
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ check: 'Wrap lines', on: true }] })
  assert.match(r.escalate?.reason ?? '', /is still off/)
  assert.deepEqual(r.trace?.[0] && { was: r.trace[0].was, now: r.trace[0].now }, { was: 'off', now: undefined })
})

test('a check on a tri-state box acts again past the mixed state to the state it wants', async (t) => {
  const win = { id: '1', title: 'Properties', role: 'dialog', pid: process.pid, active: true }
  const cycle = [['checkable'], ['checkable', 'checked'], ['checkable', 'mixed']]
  let at = 2
  let presses = 0
  const box = () => ({ ref: 1, id: '1/2', parent: 0, depth: 1, role: 'checkbox', name: 'Read-only', states: ['showing', ...(cycle[at] ?? [])], bounds: [10, 10, 20, 20] })
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root('dialog', 'Properties'), box()] })
    if (tool === 'desk_read') return JSON.stringify(box())
    if (tool === 'desk_press') { presses++; at = (at + 1) % 3; return '{"ok":true,"how":"click"}' }
    return '{"ok":true}'
  })
  const on = await main({ steps: [{ check: 'Read-only', on: true }] })
  assert.equal(on.ok, true, JSON.stringify(on))
  assert.deepEqual({ at, presses, was: on.trace?.[0]?.was }, { at: 1, presses: 2, was: 'mixed' })
  const off = await main({ steps: [{ check: 'Read-only', on: false }] })
  assert.equal(off.ok, true, JSON.stringify(off))
  assert.deepEqual({ at, presses }, { at: 0, presses: 4 })
})

test('close on a window that answers no accessibility call escalates even when its app has no other window', async (t) => {
  const win = { id: '1', title: 'Exporting', role: 'dialog', pid: process.pid, active: true }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return { text: 'no accessibility answer within 10000 ms; the app may hang', error: true }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ close: true }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /answers no accessibility calls/)
  if (process.platform === 'linux') assert.match(r.escalate?.reason ?? '', /^"Exporting" answers no accessibility calls\. If it stopped answering .* title-bar close button .* only killing it and launching it again helps$/)
  assert.equal(r.escalate?.step, 0, JSON.stringify(r))
  assert.ok(!r.trace?.[0]?.noop, JSON.stringify(r.trace))
  assert.ok(!calls.includes('desk_key'), calls.join(' '))
})

test('close on a window that answers no accessibility call passes only when the window manager close takes it off the list', async (t) => {
  const doc = { id: '1', title: 'a.odt - Writer', role: 'window', pid: process.pid, active: false }
  const win = { id: '2', title: 'Exporting', role: 'dialog', pid: process.pid, active: true }
  let takes = false; let shut = false
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify(shut ? [{ ...doc, active: true }] : [doc, win])
    if (tool === 'desk_snapshot') return { text: 'no accessibility answer within 10000 ms; the app may hang', error: true }
    if (tool === 'desk_close') shut = takes
    return '{"ok":true}'
  })
  const stays = await main({ steps: [{ close: true }] })
  assert.equal(stays.ok, false, JSON.stringify(stays))
  assert.equal(stays.escalate?.reason, '"Exporting" is still open after a close')
  takes = true
  const gone = await main({ steps: [{ close: true }] })
  assert.equal(gone.ok, true, JSON.stringify(gone))
})

test('typing a Windows path into a dialog field finds it in the outline, backslashes and all', async (t) => {
  const doc = { id: '1', title: 'a.txt - Notepad', role: 'window', pid: process.pid, active: false }
  const dialog = { id: '2', title: 'Open', role: 'dialog', pid: process.pid, active: true }
  let value = ''
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([doc, dialog])
    if (tool === 'desk_snapshot') {
      const field = { ref: 1, id: '2/2', parent: 0, depth: 1, role: 'textbox', name: 'File name:', states: ['showing', 'focused'], bounds: [10, 10, 100, 20], value }
      return JSON.stringify({ window: dialog, truncated: false, nodes: [root('dialog', 'Open'), field] })
    }
    if (tool === 'desk_type') value += String(args.text)
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ type: 'C:\\Users\\me\\a.txt' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(value, 'C:\\Users\\me\\a.txt')
})

test('a press the desk reports as not done fails the step', async (t) => {
  const win = { id: '1', title: 'Preferences', role: 'dialog', pid: process.pid, active: true }
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Apply', states: ['showing'], bounds: [10, 10, 60, 20] }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root('dialog', 'Preferences'), button] })
    if (tool === 'desk_press') return '{"ok":false,"how":"action"}'
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Apply' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /Apply/)
})

test('a step with a non-string value on a text key is refused by key and makes no desk call', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => { calls.push(tool); return '[]' })
  for (const [step, key] of [[{ wait: 2 }, 'wait'], [{ type: 5 }, 'type'], [{ type: null }, 'type'], [{ click: ['OK'] }, 'click'], [{ app: 'Notes', window: 3 }, 'window']] as const) {
    const r = await main({ steps: [{ app: 'Notes' }, step as never] })
    assert.equal(r.ok, false, JSON.stringify(step))
    assert.equal(r.done, 0, JSON.stringify(step))
    assert.equal(r.escalate?.step, 1, JSON.stringify(step))
    assert.equal(r.escalate?.reason, `step 1: ${key} takes a string; nothing ran`, JSON.stringify(step))
  }
  mkdirSync(String(process.env.SHUTTLE_FLOWS), { recursive: true })
  writeFileSync(`${process.env.SHUTTLE_FLOWS}/.pending.json`, JSON.stringify({ at: Date.now(), window: null, pid: null, params: {}, steps: [{ app: 'Notes' }, { type: 'x' }, { wait: 'Doc' }], dirty: false, usage: {} }))
  const saved = await main({ steps: [{ app: 'Notes' }, { type: 'x' }, { wait: 2 as never }], save: 'n' })
  assert.equal(saved.escalate?.reason, 'step 2: wait takes a string; nothing ran')
  assert.equal(saved.done, 0)
  assert.deepEqual(calls, [])
})

test('a null on an optional text key is taken as absent', async (t) => {
  await daemon(t, () => '[]')
  const r = await main({ steps: [{ verify: 'Wrap lines', window: null as never }] })
  assert.doesNotMatch(String(r.escalate?.reason), /takes a string|needs exactly one op/)
})

test('a step whose only op is empty is malformed and makes no desk call', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => { calls.push(tool); return '[]' })
  for (const step of [{ key: '' }, { click: '' }, { menu: '' }, { wait: '' }, { check: '' }, { close: false }]) {
    const r = await main({ steps: [step] })
    assert.match(r.escalate?.reason ?? '', /needs exactly one op/, JSON.stringify(step))
  }
  assert.deepEqual(calls, [])
})

test('a timeout_ms past the run, or a gone that is no boolean or comes with a state, is refused and makes no desk call', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => { calls.push(tool); return '[]' })
  for (const [step, why, timeout_s] of [
    [{ verify: 'Saved', timeout_ms: 0 }, /^step 0: timeout_ms takes a whole number of milliseconds from 1 to 90000,/, undefined],
    [{ verify: 'Saved', timeout_ms: 1.5 }, /^step 0: timeout_ms takes/, undefined],
    [{ verify: 'Saved', timeout_ms: 20000 }, /^step 0: timeout_ms takes a whole number of milliseconds from 1 to 10000,/, 10],
    [{ verify: 'Saved', timeout_ms: 200000 }, /from 1 to 110000,/, 300],
    [{ verify: 'Saved', gone: 'yes' }, /^step 0: gone takes true or false/, undefined],
    [{ verify: 'Saved', gone: true, value: 'x' }, /^step 0: gone takes no value, on or enabled/, undefined],
    [{ verify: 'Saved', gone: true, enabled: false }, /^step 0: gone takes no value, on or enabled/, undefined],
  ] as const) {
    const r = await main({ steps: [step as never], timeout_s })
    assert.equal(r.done, 0, JSON.stringify(step))
    assert.match(r.escalate?.reason ?? '', why, JSON.stringify(step))
  }
  assert.deepEqual(calls, [])
})

test('a save name with no ASCII letter or digit and a param that is not a string are refused before anything runs', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => { calls.push(tool); return '{"ok":true}' })
  const named = await main({ steps: [{ app: 'Notepad' }], save: '\u53d1\u7968' })
  assert.equal(named.error, 'save needs a name with an ASCII letter or digit; nothing ran')
  for (const value of [{ example: 'Ada' }, null, 42, true]) {
    const params = { name: value } as unknown as Record<string, string>
    const typed = await main({ steps: [{ app: 'Notepad' }, { wait: 'Notepad' }, { type: '{{name}}' }], params })
    assert.equal(typed.error, 'param "name" must be a string; nothing ran')
    const saved = await main({ save: 'x', params })
    assert.equal(saved.error, typed.error)
  }
  assert.deepEqual(calls, [])
})

test('each trace entry names the app of the window its step acted in, and none where the desktop names no app', async (t) => {
  const ws = [{ id: '1', title: 'Inbox - Mail', role: 'window', pid: 3, active: true, app: 'chrome' }]
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_snapshot') return JSON.stringify({ window: ws[0], nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ type: 'hi' }, { key: 'ctrl+b' }, { wait: 'Inbox' }, { verify: 'Nope', gone: true }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(r.trace?.map((e) => e.app), ['chrome', 'chrome', 'chrome', 'chrome'])
  delete (ws[0] as { app?: string }).app
  const bare = await main({ steps: [{ key: 'ctrl+b' }] })
  assert.equal(bare.ok, true, JSON.stringify(bare))
  assert.ok(bare.trace?.[0] && !('app' in bare.trace[0]), JSON.stringify(bare.trace))
})
