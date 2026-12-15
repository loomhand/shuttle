import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon, gray, inMode, usage } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

const win = { id: '1', title: 'Format', role: 'dialog', pid: process.pid, active: true }
const root = { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'dialog', name: 'Format', states: ['showing'] }

test('a verify that finds no element fails, whatever state it asks for', async (t) => {
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root] })
    return '{"ok":true}'
  })
  for (const step of [{ verify: 'Bold', on: false }, { verify: 'Bold', enabled: false }]) {
    const r = await main({ steps: [step] })
    assert.equal(r.ok, false, JSON.stringify(r))
    assert.match(r.escalate?.reason ?? '', /no element matches "Bold"/)
  }
})

test('a verify by value passes only on the value itself, and a spin button may add a unit to its number', async (t) => {
  let role = 'textbox'; let value = '15'
  const field = () => ({ ref: 1, id: '1/2', parent: 0, depth: 1, role, name: 'Size', states: ['showing'], bounds: [10, 10, 100, 20], value })
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, field()] })
    if (tool === 'desk_read') return JSON.stringify(field())
    return '{"ok":true}'
  })
  const ok = async (want: string) => (await main({ steps: [{ verify: 'Size', value: want }] })).ok
  assert.equal(await ok('5'), false)
  assert.equal(await ok(''), false)
  assert.equal(await ok('15'), true)
  role = 'spinbutton'; value = '12 pt'
  assert.equal(await ok('12'), true)
  assert.equal(await ok('1'), false)
  value = '5.5'
  assert.equal(await ok('5'), false)
})

test('a verify of a menu item with no check state says its state is unknown, and a checkable item or a checkbox that is not checked is off', { skip: process.platform !== 'linux' }, async (t) => {
  let states = ['showing']; let role = 'menuitem'; let looked = 0
  const item = () => ({ ref: 1, id: '1/2', parent: 0, depth: 1, role, name: 'Word Wrap', states, bounds: [10, 10, 100, 20] })
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, item()] })
    if (tool === 'desk_read') return JSON.stringify(item())
    if (tool === 'model_ask') looked++
    return '{"ok":true}'
  })
  for (const [kind, shown, was, reason] of [['menuitem', ['showing'], 'unknown', /"Word Wrap" has an unknown state/], ['menuitem', ['showing', 'checkable'], 'off', /"Word Wrap" is off$/], ['checkbox', ['showing'], 'off', /"Word Wrap" is off$/]] as const) {
    role = kind; states = [...shown]
    const r = await main({ steps: [{ verify: 'Word Wrap', on: true }] })
    assert.deepEqual({ ok: r.ok, was: r.trace?.[0]?.was }, { ok: false, was }, JSON.stringify(r))
    assert.match(r.escalate?.reason ?? '', reason)
  }
  assert.equal(looked, 0)
})

test('a verify whose state read fails gives was unknown in its trace, not off', async (t) => {
  const item = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'checkbox', name: 'Bold', states: ['showing'], bounds: [10, 10, 100, 20] }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, item] })
    if (tool === 'desk_read') return { text: 'element is gone', error: true }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ verify: 'Bold', on: true, timeout_ms: 50 }] })
  assert.deepEqual({ ok: r.ok, was: r.trace?.[0]?.was }, { ok: false, was: 'unknown' }, JSON.stringify(r))
})

test('a verify by value on a link compares the url that a read gives it exactly', async (t) => {
  let url = 'https://example.com/'
  const link = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'link', name: 'Docs', states: ['showing'], bounds: [10, 10, 100, 20] }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, link] })
    if (tool === 'desk_read') return JSON.stringify({ ...link, url })
    return '{"ok":true}'
  })
  const ok = async (want: string) => (await main({ steps: [{ verify: 'Docs', role: 'link', value: want }] })).ok
  assert.equal(await ok('https://example.com/'), true)
  assert.equal(await ok('https://example.com/other'), false)
  url = 'https://example.com/a_b'
  assert.equal(await ok('https://example.com/ab'), false)
  assert.equal(await ok('https://example.com/A_b'), false)
  assert.equal(await ok('https://example.com/a_b'), true)
})

test('an expect the tree does not meet is checked on a screenshot, which fails it with the reason or passes it', async (t) => {
  let shows = false
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root] })
    if (tool === 'model_decide') return JSON.stringify({ answers: { ok: { probability: 0.2 } }, served: { model: 'm', build: null, id: null }, usage })
    if (tool === 'desk_shot') return { text: '{"ok":true}', image: gray(800, 600).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: JSON.stringify({ ok: shows, why: shows ? 'the text is bold' : 'no text is bold' }), usage })
    return '{"ok":true}'
  })
  const failed = await main({ steps: [{ expect: 'the text is bold' }] })
  assert.equal(failed.ok, false, JSON.stringify(failed))
  assert.match(failed.escalate?.reason ?? '', /^expectation not met: the text is bold \(no text is bold\)/)
  shows = true
  const passed = await main({ steps: [{ expect: 'the text is bold' }] })
  assert.equal(passed.ok, true, JSON.stringify(passed))
  assert.deepEqual(['desk_shot', 'model_ask'].map((c) => calls.filter((x) => x === c).length), [2, 2])
})

test('an expect reads a window that answers with no element again, then checks the screen in the foreground and stops in the background', async (t) => {
  let answersAt = Infinity; let asked = 0; let looked = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: Date.now() < answersAt, nodes: [root] })
    if (tool === 'model_decide') { asked++; return JSON.stringify({ answers: { ok: { probability: 0.9 } }, served: { model: 'm', build: null, id: null }, usage }) }
    if (tool === 'desk_shot') return { text: '{"ok":true}', image: gray(800, 600).toString('base64') }
    if (tool === 'model_ask') { looked++; return JSON.stringify({ text: JSON.stringify({ ok: true, why: 'no error shows' }), usage }) }
    return '{"ok":true}'
  })
  const shown = await main({ steps: [{ expect: 'the error is gone' }] })
  assert.equal(shown.ok, true, JSON.stringify(shown))
  assert.deepEqual([asked, looked], [0, 1])
  const background = await inMode('background', 'expect-bg')
  const busy = await background({ steps: [{ wait: 'Format' }, { expect: 'the error is gone' }] })
  assert.equal(busy.ok, false, JSON.stringify(busy))
  assert.match(busy.escalate?.reason ?? '', /"Format" gave no answer to the accessibility read for 3\.\d s/)
  assert.deepEqual([asked, looked], [0, 1])
  const late = await main({ steps: [{ expect: 'the error is gone' }], timeout_s: 1 })
  assert.equal(late.ok, false, JSON.stringify(late))
  assert.match(late.escalate?.reason ?? '', /"Format" gave no answer to the accessibility read for 0\.\d s: its app is busy$/)
  assert.deepEqual([asked, looked], [0, 1])
  answersAt = Date.now() + 400
  const back = await main({ steps: [{ expect: 'the error is gone' }] })
  assert.equal(back.ok, true, JSON.stringify(back))
  assert.deepEqual([asked, looked], [1, 1])
})

test('a screenshot check whose answer is no true or false fails the expect', async (t) => {
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root] })
    if (tool === 'model_decide') return JSON.stringify({ answers: { ok: { probability: 0.2 } }, served: { model: 'm', build: null, id: null }, usage })
    if (tool === 'desk_shot') return { text: '{"ok":true}', image: gray(800, 600).toString('base64') }
    if (tool === 'model_ask') return JSON.stringify({ text: '{"ok": "false", "why": "no text is bold"}', usage })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ expect: 'the text is bold' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /no true or false/)
})

test('a verify that names a role reads an element of that role outside the controls, such as a document body, and one without a role still does not', async (t) => {
  const body = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'document', name: 'Body', states: ['showing'], bounds: [10, 40, 400, 300] }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, body] })
    if (tool === 'desk_read') return JSON.stringify({ ...body, value: 'hello' })
    return '{"ok":true}'
  })
  const ok = async (want: string) => (await main({ steps: [{ verify: 'Body', role: 'document', value: want }] })).ok
  assert.equal(await ok('hello'), true)
  assert.equal(await ok('bye'), false)
  const unnamed = await main({ steps: [{ verify: 'Body', value: 'hello' }] })
  assert.match(unnamed.escalate?.reason ?? '', /no element matches "Body"/)
})

test('a verify with timeout_ms waits for a label that shows late, and one without it stops at once as before', async (t) => {
  const label = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'text', name: 'Saved', states: ['showing'], bounds: [10, 10, 100, 20] }
  let since = Date.now()
  let snaps = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') { snaps++; return JSON.stringify({ window: win, truncated: false, nodes: Date.now() - since >= 1000 ? [root, label] : [root] }) }
    return '{"ok":true}'
  })
  since = Date.now()
  const waited = await main({ steps: [{ verify: 'Saved', role: 'text', timeout_ms: 3000 }] })
  assert.equal(waited.ok, true, JSON.stringify(waited))
  assert.ok((waited.ms ?? 0) >= 1000 && (waited.ms ?? 0) < 3000, JSON.stringify(waited))
  assert.ok(snaps <= 16, String(snaps))
  since = Date.now()
  const once = await main({ steps: [{ verify: 'Saved', role: 'text' }] })
  assert.equal(once.ok, false, JSON.stringify(once))
  assert.match(once.escalate?.reason ?? '', /^verify: no element matches "Saved"/)
  assert.ok((once.ms ?? 0) < 1000, JSON.stringify(once))
})

test('a verify with gone passes once its element goes, and stops naming it when it stays past timeout_ms', async (t) => {
  const label = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'text', name: 'Saving', states: ['showing'], bounds: [10, 10, 100, 20] }
  let until = Infinity
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: Date.now() < until ? [root, label] : [root] })
    return '{"ok":true}'
  })
  const stays = await main({ steps: [{ verify: 'Saving', role: 'text', gone: true, timeout_ms: 500 }] })
  assert.equal(stays.ok, false, JSON.stringify(stays))
  assert.match(stays.escalate?.reason ?? '', /^verify: "Saving" is still there/)
  assert.ok((stays.ms ?? 0) >= 500, JSON.stringify(stays))
  until = Date.now() + 400
  const goes = await main({ steps: [{ verify: 'Saving', role: 'text', gone: true, timeout_ms: 3000 }] })
  assert.equal(goes.ok, true, JSON.stringify(goes))
})

test('gone needs a complete snapshot to confirm absence', async (t) => {
  let completeAt = Infinity
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: args.menus === true || Date.now() < completeAt, nodes: [root] })
    return '{"ok":true}'
  })
  const step = { verify: 'Saving', gone: true }
  const present = await main({ steps: [{ verify: win.title, gone: true }] })
  assert.match(present.escalate?.reason ?? '', /is still there/)
  for (const check of [step, { ...step, timeout_ms: 250 }]) {
    const r = await main({ steps: [check] })
    assert.match(r.escalate?.reason ?? '', /snapshot is truncated/, JSON.stringify(r))
  }
  completeAt = Date.now() + 400
  const r = await main({ steps: [{ ...step, timeout_ms: 3000 }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.ok(Date.now() >= completeAt)
})

test('gone counts a shown element without bounds or past the name cap and ignores a hidden menu item', async (t) => {
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Show', states: ['showing'], bounds: [10, 10, 60, 20] }
  const label = { ref: 2, id: '1/3', parent: 0, depth: 1, role: 'text', name: 'Done', states: ['showing'] }
  const hidden = { ...label, ref: 3, id: '1/4', role: 'menuitem', name: 'Save As', states: [] }
  const long = { ...label, ref: 4, id: '1/5', name: `Upload ${'x'.repeat(90)} finished` }
  const cut = { ...label, ref: 5, id: '1/6', name: `${'y'.repeat(78)}: z` }
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, button, label, hidden, long, cut] })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ verify: 'Done', gone: true, timeout_ms: 300 }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /^verify: "Done" is still there/)
  const gone = await main({ steps: [{ verify: 'Save As', gone: true }] })
  assert.equal(gone.ok, true, JSON.stringify(gone))
  const kept = await main({ steps: [{ verify: long.name, gone: true }] })
  assert.match(kept.escalate?.reason ?? '', /^verify: "Upload x+" is still there/, JSON.stringify(kept))
  const colon = await main({ steps: [{ verify: cut.name, gone: true }] })
  assert.match(colon.escalate?.reason ?? '', /is still there/, JSON.stringify(colon))
})

test('a waiting verify asks no model until its last read, and one that had to wait confirms the step before it', async (t) => {
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Show', states: ['showing'], bounds: [10, 10, 60, 20] }
  const label = { ref: 2, id: '1/3', parent: 0, depth: 1, role: 'text', name: 'Done', states: ['showing'], bounds: [10, 40, 60, 20] }
  const saving = { ref: 3, id: '1/4', parent: 0, depth: 1, role: 'text', name: 'Saving', states: ['showing'], bounds: [10, 70, 60, 20] }
  let shown = Infinity; let asked = 0; let truncatedUntil = 0; let savingUntil = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: Date.now() < truncatedUntil, nodes: [root, button, ...(Date.now() >= shown ? [label] : []), ...(Date.now() < savingUntil ? [saving] : [])] })
    if (tool === 'desk_click' || tool === 'desk_press' || tool === 'desk_act') { shown = Math.min(shown, Date.now() + 600); savingUntil = Math.min(savingUntil, Date.now() + 600); return JSON.stringify({ ok: true, unverified: 'unverifiable: posted click' }) }
    if (tool === 'model_decide') {
      asked++
      return JSON.stringify({ answers: { pick: { choice: 'r2', confidence: 1, probabilities: { r2: 1 } } }, served: { model: 'm', build: null, id: null }, usage })
    }
    return '{"ok":true}'
  })
  const background = await inMode('background', 'verify-bg')
  const r = await background({ steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Done', role: 'text', timeout_ms: 3000 }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(asked, 0)
  const model = await background({ steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Done in Format', role: 'text', timeout_ms: 250 }] })
  assert.equal(asked, 1)
  assert.equal(model.escalate?.step, 1, JSON.stringify(model))
  assert.match(model.escalate?.reason ?? '', /sent but not confirmed/)
  truncatedUntil = Date.now() + 600
  const gone = await background({ steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Saving', gone: true, timeout_ms: 3000 }] })
  assert.equal(gone.escalate?.step, 1, JSON.stringify(gone))
  assert.match(gone.escalate?.reason ?? '', /sent but not confirmed/, JSON.stringify(gone))
  savingUntil = Infinity
  const went = await background({ steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Saving', gone: true, timeout_ms: 3000 }] })
  assert.equal(went.ok, true, JSON.stringify(went))
  assert.equal(went.escalate, undefined, JSON.stringify(went))
})

test('a macOS waiting verify counts a read whose menu bar was cut after the whole window as a complete miss', { skip: process.platform !== 'darwin' }, async (t) => {
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Show', states: ['showing'], bounds: [10, 10, 60, 20] }
  const label = { ref: 2, id: '1/3', parent: 0, depth: 1, role: 'text', name: 'Done', states: ['showing'], bounds: [10, 40, 60, 20] }
  const bar = { ref: 3, id: '1/4', parent: 0, depth: 1, role: 'menubar', name: '', states: ['showing'] }
  let shown = Infinity; let walked = true
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') {
      const on = Date.now() >= shown
      const nodes = [root, button, ...(on ? [label] : []), ...(args.menus && walked ? [bar] : [])]
      return JSON.stringify({ window: win, truncated: args.menus === true && !on, nodes })
    }
    if (tool === 'desk_click' || tool === 'desk_press' || tool === 'desk_act') { shown = Date.now() + 600; return JSON.stringify({ ok: true, unverified: 'unverifiable: posted click' }) }
    return '{"ok":true}'
  })
  const background = await inMode('background', 'verify-menubar')
  const plan = { steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Done', role: 'text', timeout_ms: 3000 }] }
  const r = await background(plan)
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.escalate, undefined, JSON.stringify(r))
  walked = false; shown = Infinity
  const cut = await background(plan)
  assert.equal(cut.escalate?.step, 1, JSON.stringify(cut))
  assert.match(cut.escalate?.reason ?? '', /sent but not confirmed/, JSON.stringify(cut))
})

test('a waiting verify whose misses came from truncated snapshots does not confirm the step before it', async (t) => {
  const button = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Show', states: ['showing'], bounds: [10, 10, 60, 20] }
  const label = { ref: 2, id: '1/3', parent: 0, depth: 1, role: 'text', name: 'Done', states: ['showing'], bounds: [10, 40, 60, 20] }
  let shown = Infinity; let cut = true
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') { const on = Date.now() >= shown; return JSON.stringify({ window: win, truncated: cut && !on, nodes: on ? [root, button, label] : [root, button] }) }
    if (tool === 'desk_click' || tool === 'desk_press' || tool === 'desk_act') { shown = Date.now() + 600; return JSON.stringify({ ok: true, unverified: 'unverifiable: posted click' }) }
    return '{"ok":true}'
  })
  const background = await inMode('background', 'verify-cut')
  const plan = { steps: [{ wait: 'Format' }, { click: 'Show' }, { verify: 'Done', role: 'text', timeout_ms: 3000 }] }
  const r = await background(plan)
  assert.equal(r.escalate?.step, 1, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /sent but not confirmed/, JSON.stringify(r))
  cut = false; shown = Infinity
  const whole = await background(plan)
  assert.equal(whole.ok, true, JSON.stringify(whole))
  assert.equal(whole.escalate, undefined, JSON.stringify(whole))
})

test('an expect on a cut tree tells the model the read stopped before the end of the window', async (t) => {
  const asked: string[] = []
  const field = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'textbox', name: 'Size', states: ['showing'], bounds: [10, 10, 100, 20] }
  let truncated = true
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated, nodes: [root, field] })
    if (tool === 'model_decide') { asked.push(JSON.stringify(args)); return JSON.stringify({ answers: { ok: { probability: 0.9 } }, served: { model: 'm', build: null, id: null }, usage }) }
    return '{"ok":true}'
  })
  for (const cut of [true, false]) {
    truncated = cut
    const r = await main({ steps: [{ expect: 'the error is gone' }] })
    assert.equal(r.ok, true, JSON.stringify(r))
  }
  assert.equal(asked.length, 2)
  assert.match(asked[0] ?? '', /this accessibility read stopped before the end of the window/)
  assert.doesNotMatch(asked[1] ?? '', /this accessibility read stopped before the end of the window/)
})

test('an expect on a whole tree longer than the model is given tells the model only its start shows', async (t) => {
  const asked: string[] = []
  const rows = Array.from({ length: 120 }, (_, i) => ({ ref: i + 1, id: `1/${i + 2}`, parent: 0, depth: 1, role: 'textbox', name: `Field number ${i} with a long label`, states: ['showing'], bounds: [10, 10, 100, 20] }))
  let many = true
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, ...(many ? rows : rows.slice(0, 2))] })
    if (tool === 'model_decide') { asked.push(JSON.stringify(args)); return JSON.stringify({ answers: { ok: { probability: 0.9 } }, served: { model: 'm', build: null, id: null }, usage }) }
    return '{"ok":true}'
  })
  for (const long of [true, false]) {
    many = long
    const r = await main({ steps: [{ expect: 'the error is gone' }] })
    assert.equal(r.ok, true, JSON.stringify(r))
  }
  assert.equal(asked.length, 2)
  assert.match(asked[0] ?? '', /the outline shows only the start of the window/)
  assert.doesNotMatch(asked[0] ?? '', /this accessibility read stopped before the end of the window/)
  assert.doesNotMatch(asked[1] ?? '', /the outline shows only the start of the window/)
})

test('an expect tree of exactly the 4000 characters the model is given carries no note, and one of 4001 is cut to 4000 with the note', async (t) => {
  const NOTE = '\n(the outline shows only the start of the window: desk snapshot or find reads the rest)'
  const line = (name: string, id: string) => `  - textbox "${name}" [id=${id}]`
  const tree = (size: number) => {
    const rows: { ref: number; id: string; parent: number; depth: number; role: string; name: string; states: string[] }[] = []
    let text = '- dialog "Format" [id=1/1]'
    for (let i = 0; ; i++) {
      const id = `1/${i + 2}`
      const name = `Field ${String(i).padStart(3, '0')} with a label`
      const room = size - text.length - 1 - line('', id).length
      const last = room <= 60
      const n = last ? 'x'.repeat(room) : name
      rows.push({ ref: i + 1, id, parent: 0, depth: 1, role: 'textbox', name: n, states: ['showing'] })
      text += `\n${line(n, id)}`
      if (last) return { rows, text }
    }
  }
  const asked: string[] = []
  let shown = tree(4000)
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [root, ...shown.rows] })
    if (tool === 'model_decide') { asked.push(String((args.state as { contents: string }).contents)); return JSON.stringify({ answers: { ok: { probability: 0.9 } }, served: { model: 'm', build: null, id: null }, usage }) }
    return '{"ok":true}'
  })
  const want: string[] = []
  for (const size of [4000, 4001]) {
    shown = tree(size)
    assert.equal(shown.text.length, size)
    want.push(size > 4000 ? `${shown.text.slice(0, 4000)}${NOTE}` : shown.text)
    const r = await main({ steps: [{ expect: 'the error is gone' }] })
    assert.equal(r.ok, true, JSON.stringify(r))
  }
  assert.deepEqual(asked, want)
})
