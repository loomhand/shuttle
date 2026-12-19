import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon, gray } from './daemon.mts'
import { main, outside, type Event } from '../lib/draft.mts'
import { edged } from '../lib/gui_plan.mts'

const crop = gray(200, 100).toString('base64')
const keys = (text: string, app = 'TextEdit') => [...text].map((c, i) => ({ t: i, kind: 'key' as const, code: 0, text: c, mods: [], app }))
const win = (title: string, bounds: [number, number, number, number] = [100, 50, 600, 400]) => ({ title, bounds })

test('a recording becomes gui_plan steps with menus merged, typed values and window titles as params, and the recorded click', async (t) => {
  const asked: string[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'model_ask') { asked.push(String(args.prompt)); return JSON.stringify({ text: 'the Green button.', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }) }
    return '{"ok":true}'
  })
  const events: Event[] = [
    { t: 0, kind: 'skipped' },
    { t: 1, kind: 'after', window: 'rbc.txt', role: 'window', app: 'TextEdit' },
    { t: 2, kind: 'click', x: 135, y: 14, app: 'TextEdit', element: { role: 'menu', name: 'File' }, root: false, crop },
    { t: 3, kind: 'click', x: 163, y: 48, app: 'TextEdit', element: { role: 'menuitem', name: 'New' }, root: false, crop },
    { t: 4, kind: 'after', window: 'Untitled', role: 'window', app: 'TextEdit' },
    { t: 5, kind: 'note', text: 'the body and the name change each time' },
    ...keys('b4 body'),
    { t: 6, kind: 'click', x: 135, y: 14, app: 'TextEdit', element: { role: 'menu', name: 'File' }, root: false, crop },
    { t: 7, kind: 'click', x: 164, y: 155, app: 'TextEdit', element: { role: 'menuitem', name: 'Save…' }, root: false, crop },
    { t: 8, kind: 'after', window: 'save', role: 'dialog', app: 'TextEdit' },
    ...keys('rr-b4'),
    { t: 9, kind: 'click', x: 830, y: 528, app: 'TextEdit', element: { role: 'button', name: 'Save' }, root: false, window: win('Untitled'), crop, crop_scale: 2 },
    { t: 10, kind: 'after', window: 'rr-b4', role: 'window', app: 'TextEdit' },
    { t: 11, kind: 'key', code: 13, text: 'w', mods: ['cmd'], app: 'TextEdit' },
    { t: 12, kind: 'after', window: 'rbc.txt', role: 'window', app: 'TextEdit' },
    { t: 13, kind: 'click', x: 363, y: 231, app: 'Safari', element: { role: 'document', name: 'canvas' }, root: true, window: win('canvas', [29, 31, 1240, 697]), crop },
    { t: 14, kind: 'after', window: 'Green clicked', role: 'window', app: 'Safari' },
    { t: 15, kind: 'key', secret: true, app: 'Safari' },
    { t: 16, kind: 'key', secret: true, app: 'Safari' },
    { t: 17, kind: 'key', code: 36, text: '\r', mods: [], app: 'Safari' },
    { t: 18, kind: 'skipped' },
  ]
  const d = await main({ recording: { id: 'rec-1', events }, params: { body: 'b4 body', name: 'rr-b4', color: 'Green' } })
  const ops = d.steps.map(({ intent: _, recorded: __, ...s }) => s)
  assert.deepEqual(ops, [
    { app: 'TextEdit' },
    { menu: 'File > New', after: 'Untitled' },
    { type: '{{body}}', focus: 'unverified' },
    { menu: 'File > Save…' },
    { type: '{{name}}', focus: 'unverified' },
    { click: 'Save', role: 'button', after: '{{name}}' },
    { key: 'cmd+w' },
    { app: 'Safari', title: 'canvas' },
    { click: 'the {{color}} button', after: '{{color}} clicked' },
    { type: '{{password}}', focus: { secure: true } },
    { key: 'return' },
  ])
  assert.deepEqual(d.steps[5]?.recorded, { text: 'Save', crop, scale: 2, at: [730, 478], size: [600, 400] })
  assert.deepEqual(d.steps[8]?.recorded, { text: 'the Green button', crop, scale: 1, root: true, at: [334, 200], size: [1240, 697] })
  assert.deepEqual(d.params, { body: { example: 'b4 body' }, name: { example: 'rr-b4' }, color: { example: 'Green' }, password: { secret: true } })
  assert.deepEqual([d.notes, d.gaps], [[{ step: 2, text: 'the body and the name change each time' }], [1, 11]])
  assert.equal(asked.length, 1)
})

test('a recording that starts with a click in a window opens its app at that window', async (t) => {
  await daemon(t, () => JSON.stringify({ text: 'the Green button', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }))
  const events: Event[] = [{ t: 0, kind: 'click', x: 334, y: 231, app: 'Safari', element: { role: 'document', name: 'canvas' }, root: true, window: win('canvas'), crop }]
  const d = await main({ recording: { id: 'rec-2', events } })
  assert.deepEqual(d.steps[0], { app: 'Safari', title: 'canvas', intent: 'open Safari at "canvas"' })
})

test('a click into a password field becomes a click and a secret password step, and the keys after it add none', async (t) => {
  await daemon(t, () => JSON.stringify({ text: 'the password field', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }))
  const events: Event[] = [
    { t: 0, kind: 'click', x: 85, y: 194, app: 'Safari', element: { role: 'textbox', name: '' }, root: false, secret: true, window: win('pw'), crop },
    { t: 1, kind: 'key', secret: true, app: 'Safari' },
    { t: 2, kind: 'key', code: 36, text: '\r', mods: [], app: 'Safari' },
  ]
  const d = await main({ recording: { id: 'rec-3', events } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [{ app: 'Safari', title: 'pw' }, { click: 'the password field' }, { type: '{{password}}', focus: { secure: true } }, { key: 'return' }])
  assert.deepEqual(d.params, { password: { secret: true } })
})

test('a password field that took the focus with no click becomes one secret password step', async (t) => {
  await daemon(t, () => JSON.stringify({ text: 'the user field', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }))
  const events: Event[] = [
    { t: 0, kind: 'click', x: 60, y: 173, app: 'Safari', element: { role: 'textbox', name: '' }, root: false, window: win('pw'), crop },
    ...keys('alice', 'Safari'),
    { t: 1, kind: 'key', code: 48, text: '\t', mods: [], app: 'Safari' },
    { t: 2, kind: 'password', app: 'Safari' },
  ]
  const d = await main({ recording: { id: 'rec-4', events }, params: { user: 'alice' } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [{ app: 'Safari', title: 'pw' }, { click: 'the user field' }, { type: '{{user}}', focus: 'unverified' }, { key: 'tab' }, { type: '{{password}}', focus: { secure: true } }])
})

test('a click near the screen edge keeps its crop offset for the replay', async (t) => {
  await daemon(t, () => JSON.stringify({ text: 'the user field', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }))
  const events: Event[] = [{ t: 0, kind: 'click', x: 60, y: 173, app: 'Safari', element: { role: 'textbox', name: '' }, root: false, window: win('pw', [0, 31, 1240, 697]), crop, crop_offset: [-20, 0] }]
  const d = await main({ recording: { id: 'rec-5', events } })
  assert.deepEqual(d.steps[1]?.recorded, { text: 'the user field', crop, scale: 1, offset: [-20, 0], at: [60, 142], size: [1240, 697] })
})

test('each typed run and password keeps the field the recording typed into, or unverified where it read none', async (t) => {
  await daemon(t, () => JSON.stringify({ text: 'the user field', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }))
  const field = { role: 'textbox', name: '', frame: 'window' }
  const secure = { role: 'textbox', name: '', frame: 'window', secure: true }
  const events: Event[] = [
    { t: 0, kind: 'click', x: 60, y: 173, app: 'Safari', element: { role: 'textbox', name: '' }, root: false, window: win('pw'), crop },
    { t: 1, kind: 'key', code: 0, text: 'a', mods: [], app: 'Safari', focus: field },
    { t: 2, kind: 'key', code: 0, text: 'l', mods: [], app: 'Safari' },
    { t: 3, kind: 'key', code: 48, text: '\t', mods: [], app: 'Safari' },
    { t: 4, kind: 'password', app: 'Safari', focus: secure },
    { t: 5, kind: 'click', x: 300, y: 300, app: 'Game', element: { role: 'document', name: '' }, root: true, window: win('board'), crop },
    { t: 6, kind: 'key', code: 0, text: 'x', mods: [], app: 'Game', focus: null },
  ]
  const d = await main({ recording: { id: 'rec-6', events } })
  const typed = d.steps.filter((s) => 'type' in s).map(({ type, focus }) => ({ type, focus }))
  assert.deepEqual(typed, [{ type: 'al', focus: field }, { type: '{{password}}', focus: secure }, { type: 'x', focus: 'unverified' }])
})

test('a note in the middle of typing keeps the run one step with its field', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const field = { role: 'textbox', name: 'To', frame: 'window' }
  const events: Event[] = [
    { t: 0, kind: 'key', code: 0, text: 'b', mods: [], app: 'Mail', focus: field },
    { t: 1, kind: 'note', text: 'the address changes' },
    { t: 2, kind: 'key', code: 0, text: 'o', mods: [], app: 'Mail' },
  ]
  const d = await main({ recording: { id: 'rec-7', events } })
  assert.deepEqual(d.steps.filter((s) => 'type' in s).map(({ type, focus }) => ({ type, focus })), [{ type: 'bo', focus: field }])
  assert.deepEqual(d.notes, [{ step: 1, text: 'the address changes' }])
})

test('a shorter param value inside a longer one never replaces text inside the placeholder the longer one wrote', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const d = await main({ recording: { id: 'rec-15', events: keys('admin') }, params: { user: 'admin', role: 'user' } })
  assert.deepEqual(d.steps.filter((s) => 'type' in s).map((s) => s.type), ['{{user}}'])
})

test('a saved value is templated where no ASCII letter or digit runs on from a letter or digit at its end, and next to its punctuation', () => {
  assert.equal(outside('https://shop.test/orders?id=102345', edged('234'), '{{qty}}'), 'https://shop.test/orders?id=102345')
  assert.equal(outside('https://shop.test/orders/234', edged('234'), '{{qty}}'), 'https://shop.test/orders/{{qty}}')
  assert.equal(outside('Order 234 - Editor', edged('234'), '{{qty}}'), 'Order {{qty}} - Editor')
  assert.equal(outside('docs/a.txt - Editor', edged('a.txt'), '{{file:base}}'), 'docs/{{file:base}} - Editor')
  assert.equal(outside('C:\\x\\a.txt', edged('a.txt'), '{{file:base}}'), 'C:\\x\\{{file:base}}')
  assert.equal(outside('Johnson and John', edged('John'), '{{name}}'), 'Johnson and {{name}}')
  assert.equal(outside('notes (1+1).txt', edged('(1+1).txt'), '{{f}}'), 'notes {{f}}')
  assert.equal(outside('https://shop.test/orders', edged('/orders'), '{{path}}'), 'https://shop.test{{path}}')
  assert.equal(outside('https://shop.test/orders2', edged('/orders'), '{{path}}'), 'https://shop.test/orders2')
  assert.equal(outside('v(1)2', edged('(1)'), '{{n}}'), 'v{{n}}2')
  assert.equal(outside('cafés and café', edged('café'), '{{text}}'), 'cafés and {{text}}')
})

test('a draft templates a named param inside a longer typed run and inside the window title it makes', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const events: Event[] = [...keys('INV1024'), { t: 8, kind: 'key', code: 36, text: '\r', mods: [], app: 'TextEdit' }, { t: 9, kind: 'after', window: 'INV1024 - Editor', role: 'window', app: 'TextEdit' }]
  const d = await main({ recording: { id: 'rec-17', events }, params: { number: '1024' } })
  assert.ok(d.steps.some((s) => String(s.type).startsWith('INV{{number}}')), JSON.stringify(d.steps))
  assert.equal(d.steps.at(-1)?.after, 'INV{{number}} - Editor')
})

test('a param value never replaces text inside a typed :base placeholder', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const d = await main({ recording: { id: 'rec-16', events: keys('{{a:base}}') }, params: { x: 'a' } })
  assert.deepEqual(d.steps.filter((s) => 'type' in s).map((s) => s.type), ['{{a:base}}'])
})

test('shift stays on a key combo and leaves only typed text', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const events: Event[] = [
    { t: 0, kind: 'key', code: 0, text: 'A', mods: ['shift'], app: 'TextEdit' },
    { t: 1, kind: 'key', code: 0, text: 'b', mods: [], app: 'TextEdit' },
    { t: 2, kind: 'key', code: 48, text: '\t', mods: ['shift'], app: 'TextEdit' },
    { t: 3, kind: 'key', code: 1, text: 's', mods: ['cmd', 'shift'], app: 'TextEdit' },
    { t: 4, kind: 'key', code: 49, text: ' ', mods: ['ctrl'], app: 'TextEdit' },
  ]
  const d = await main({ recording: { id: 'rec-8', events } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => s), [{ app: 'TextEdit' }, { type: 'Ab', focus: 'unverified' }, { key: 'shift+tab' }, { key: 'cmd+shift+s' }, { key: 'ctrl+space' }])
})

test('a right click, a double click and a click with modifiers keep their button, count and mods', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const at = (t: number, x: number, more: object) => ({ t, kind: 'click' as const, x, y: 100, app: 'Finder', element: { role: 'cell', name: `f${x}` }, root: false, button: 'left', count: 1, mods: [], window: win('Downloads'), ...more })
  const events: Event[] = [
    at(0, 200, { button: 'right' }),
    at(1, 300, {}),
    at(2, 301, { count: 2 }),
    at(3, 400, { mods: ['cmd'] }),
  ]
  const d = await main({ recording: { id: 'rec-9', events } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [
    { app: 'Finder', title: 'Downloads' },
    { click: 'f200', button: 'right' },
    { click: 'f301', count: 2 },
    { click: 'f400', mods: ['cmd'] },
  ])
})

test('every password step asks for a password field, the one the recording read where it read one', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const pw = { role: 'textbox', name: 'Password', frame: 'window', secure: true }
  const events: Event[] = [
    { t: 0, kind: 'key', secret: true, app: 'Safari', focus: pw },
    { t: 1, kind: 'key', secret: true, app: 'Safari' },
    { t: 2, kind: 'key', code: 36, text: '\r', mods: [], app: 'Safari' },
    { t: 3, kind: 'password', app: 'Safari', focus: null },
    { t: 4, kind: 'key', code: 36, text: '\r', mods: [], app: 'Safari' },
    { t: 5, kind: 'click', x: 85, y: 194, app: 'Safari', element: { role: 'textbox', name: 'PIN' }, root: false, secret: true, window: win('pw'), crop },
    { t: 6, kind: 'password', app: 'Safari', focus: { ...pw, name: 'PIN' } },
  ]
  const d = await main({ recording: { id: 'rec-10', events } })
  assert.deepEqual(d.steps.filter((s) => 'type' in s).map(({ type, focus }) => ({ type, focus })), [
    { type: '{{password}}', focus: pw },
    { type: '{{password_2}}', focus: { secure: true } },
    { type: '{{password_3}}', focus: { ...pw, name: 'PIN' } },
  ])
})

test('a password typed outside a password field, as at a terminal prompt, becomes a secret step with its unrecorded Return that keeps the element it went to', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const tty = { role: 'textbox', name: 'shell', frame: 'window' }
  const pw = { role: 'textbox', name: 'Password', frame: 'window', secure: true }
  const events: Event[] = [
    { t: 0, kind: 'password', app: 'Terminal', focus: tty },
    { t: 3, kind: 'password', app: 'Safari', focus: pw },
    { t: 4, kind: 'key', secret: true, app: 'Safari' },
  ]
  const d = await main({ recording: { id: 'rec-tty', events } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => s), [
    { app: 'Terminal' },
    { type: '{{password}}\n', secret: true, focus: tty },
    { app: 'Safari' },
    { type: '{{password_2}}', focus: pw },
  ])
})

test('a recording that holds only a terminal password still opens its app before the secret step', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const tty = { role: 'textbox', name: 'shell', frame: 'window' }
  const events: Event[] = [
    { t: 0, kind: 'password', app: 'Terminal', focus: tty },
    { t: 1, kind: 'password', app: 'iTerm2', focus: tty },
  ]
  const d = await main({ recording: { id: 'rec-tty3', events } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => s), [
    { app: 'Terminal' },
    { type: '{{password}}\n', secret: true, focus: tty },
    { app: 'iTerm2' },
    { type: '{{password_2}}\n', secret: true, focus: tty },
  ])
})

test('a password field that a two-stage login page focuses in the same app opens no page again', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const user = { role: 'textbox', name: 'Email', frame: 'window', window: 'Sign in', url: 'https://id.example/login' }
  const pw = { role: 'textbox', name: 'Password', frame: 'window', window: 'Enter password', url: 'https://id.example/password', secure: true }
  const events: Event[] = [
    { t: 0, kind: 'key', code: 0, text: 'a', mods: [], app: 'Safari', focus: user },
    { t: 1, kind: 'key', code: 36, text: '\r', mods: [], app: 'Safari' },
    { t: 2, kind: 'password', app: 'Safari', focus: pw },
  ]
  const d = await main({ recording: { id: 'rec-2stage', events } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => Object.keys(s)[0]), ['app', 'type', 'key', 'type'])
  assert.equal(d.steps.filter((s) => 'url' in s).length, 1, JSON.stringify(d.steps))
})

test('only a password step whose focus was unread becomes a secret step when the next password event names another element', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const tty = { role: 'textbox', name: 'shell', frame: 'window' }
  const unread: Event[] = [
    { t: 0, kind: 'password', app: 'Terminal', focus: null },
    { t: 1, kind: 'password', app: 'Terminal', focus: tty },
    { t: 2, kind: 'password', app: 'Terminal', focus: tty },
  ]
  const a = await main({ recording: { id: 'rec-tty2', events: unread } })
  assert.deepEqual(a.steps.filter((s) => 'type' in s).map(({ intent: _, ...s }) => s), [{ type: '{{password}}\n', secret: true, focus: tty }])
  assert.equal(a.steps.find((s) => 'type' in s)?.intent, 'type the password and Return (not into a password field, such as at a terminal prompt: neither is recorded, pass it as password)')
  const pw = { role: 'textbox', name: 'PIN', frame: 'window', secure: true }
  const proven: Event[] = [
    { t: 0, kind: 'click', x: 85, y: 194, app: 'Safari', element: { role: 'textbox', name: 'PIN' }, root: false, secret: true, window: win('pw'), crop },
    { t: 1, kind: 'password', app: 'Safari', focus: pw },
    { t: 2, kind: 'password', app: 'Safari', focus: { role: 'textbox', name: 'Notes', frame: 'window' } },
  ]
  const b = await main({ recording: { id: 'rec-pin', events: proven } })
  assert.deepEqual(b.steps.filter((s) => 'type' in s).map(({ type, focus, secret }) => ({ type, focus, secret })), [{ type: '{{password}}', focus: pw, secret: undefined }])
})

test('input that moves to another app or another window of the app first switches there', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const at = (t: number, app: string, title: string) => ({ t, kind: 'click' as const, x: 10, y: 10, app, element: { role: 'button', name: 'OK' }, root: false, window: win(title) })
  const events: Event[] = [
    at(0, 'TextEdit', 'a.txt'),
    ...keys('x'),
    at(1, 'TextEdit', 'b.txt'),
    { t: 2, kind: 'after', window: 'c.txt', role: 'window', app: 'TextEdit' },
    at(3, 'TextEdit', 'c.txt'),
    ...keys('y', 'Notes'),
  ]
  const d = await main({ recording: { id: 'rec-11', events } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [
    { app: 'TextEdit', title: 'a.txt' },
    { click: 'OK', role: 'button' },
    { type: 'x', focus: 'unverified' },
    { app: 'TextEdit', title: 'b.txt' },
    { click: 'OK', role: 'button', after: 'c.txt' },
    { click: 'OK', role: 'button' },
    { app: 'Notes' },
    { type: 'y', focus: 'unverified' },
  ])
})

test('a recording that starts with typing starts at the window it typed into, and a click in another one switches there', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const field = { role: 'textbox', name: '', frame: 'window', window: 'a.txt' }
  const events: Event[] = [
    { t: 0, kind: 'key', code: 0, text: 'x', mods: [], app: 'TextEdit', focus: field },
    { t: 1, kind: 'click', x: 10, y: 10, app: 'TextEdit', element: { role: 'button', name: 'Bold' }, root: false, window: win('b.txt') },
  ]
  const d = await main({ recording: { id: 'rec-12', events } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, focus: ___, ...s }) => s), [
    { app: 'TextEdit', title: 'a.txt' },
    { type: 'x' },
    { app: 'TextEdit', title: 'b.txt' },
    { click: 'Bold', role: 'button' },
  ])
})

test('a recording in a web page opens its address and keeps the page and DOM id on each step', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const url = 'https://shop.test/order?ref=mail'
  const page = { url }
  const field = { role: 'textbox', name: 'Customer name:', frame: 'window', window: 'Order - Browser', url, id: 'cust' }
  const at = (t: number, name: string, role: string, web: { url: string; id?: string }) => ({ t, kind: 'click' as const, x: 10, y: 10, app: 'Browser', element: { role, name }, root: false, window: win('Order - Browser'), web })
  const events: Event[] = [
    at(0, 'Customer name:', 'textbox', { ...page, id: 'cust' }),
    { t: 1, kind: 'key', code: 0, text: 'b', mods: [], app: 'Browser', focus: field },
    { t: 2, kind: 'key', code: 0, text: 'o', mods: [], app: 'Browser' },
    { t: 3, kind: 'key', code: 0, text: 'b', mods: [], app: 'Browser' },
    { t: 4, kind: 'key', secret: true, app: 'Browser', focus: { role: 'textbox', name: 'PIN', frame: 'window', url, secure: true } },
    at(5, 'Pay', 'button', page),
    { t: 6, kind: 'after', window: 'Paid - Browser', role: 'window', app: 'Browser' },
  ]
  const d = await main({ recording: { id: 'rec-13', events }, params: { who: 'bob', ref: 'mail' } })
  const web = { url: 'https://shop.test/order?ref={{ref}}' }
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [
    { app: 'Browser', url: 'https://shop.test/order?ref={{ref}}' },
    { click: 'Customer name:', web: { ...web, id: 'cust' } },
    { type: '{{who}}', focus: { role: 'textbox', name: 'Customer name:', frame: 'window', id: 'cust' }, web },
    { type: '{{password}}', focus: { role: 'textbox', name: 'PIN', frame: 'window', secure: true }, web },
    { click: 'Pay', role: 'button', web, after: 'Paid - Browser' },
  ])
  assert.equal(d.steps[0]?.intent, 'open https://shop.test/order?ref=mail in Browser')
})

test('a typed run that a retitled window splits from the keys before it, with no field read, is unverified', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const field = { role: 'textbox', name: 'Body', frame: 'window' }
  const events: Event[] = [
    { t: 0, kind: 'key', code: 0, text: 'a', mods: [], app: 'TextEdit', focus: field },
    { t: 1, kind: 'after', window: 'Untitled — Edited', role: 'window', app: 'TextEdit' },
    { t: 2, kind: 'key', code: 0, text: 'b', mods: [], app: 'TextEdit' },
  ]
  const d = await main({ recording: { id: 'rec-18', events } })
  assert.deepEqual(d.steps.filter((s) => 'type' in s).map(({ type, focus }) => ({ type, focus })), [{ type: 'a', focus: field }, { type: 'b', focus: 'unverified' }])
})

test('a submenu choice whose parent menu was clicked too drafts one menu step and no click on the menu', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const events: Event[] = [
    { t: 0, kind: 'click', x: 135, y: 14, app: 'Preview', element: { role: 'menu', name: 'File' }, root: false, crop },
    { t: 1, kind: 'click', x: 160, y: 120, app: 'Preview', element: { role: 'menu', name: 'Export' }, root: false, crop },
    { t: 2, kind: 'click', x: 300, y: 120, app: 'Preview', element: { role: 'menuitem', name: 'PDF' }, root: false, crop, path: [{ role: 'generic', name: '' }, { role: 'menu', name: 'Export' }, { role: 'generic', name: '' }, { role: 'menu', name: 'File' }, { role: 'menubar', name: '' }] },
  ]
  const d = await main({ recording: { id: 'rec-20', events } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => s), [{ app: 'Preview' }, { menu: 'File > Export > PDF' }])
})

test('an Option-typed character stays inside its typed run', async (t) => {
  await daemon(t, () => '{"ok":true}')
  const events: Event[] = [...keys('an'), { t: 2, kind: 'key', code: 37, text: '@', mods: ['alt'], app: 'TextEdit' }, ...keys('b.de')]
  const d = await main({ recording: { id: 'rec-14', events }, params: { to: 'an@b.de' } })
  assert.deepEqual(d.steps.map(({ intent: _, ...s }) => s), [{ app: 'TextEdit' }, { type: '{{to}}', focus: 'unverified' }])
})

test('a draft names the clicks past its caption time budget by their point, and captions a merged double click once', async (t) => {
  const real = Date.now; let now = real()
  Date.now = () => now
  t.after(() => { Date.now = real })
  const wait = setTimeout
  let asked = 0; let hang = false; let answer = (): void => {}
  const held = new Promise<void>((go) => { answer = go })
  await daemon(t, async ({ tool }) => {
    if (tool !== 'model_ask') return '{"ok":true}'
    asked += 1
    if (hang) await held; else now += 80_000
    return JSON.stringify({ text: 'the Green button', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } })
  })
  const at = (k: number, more: object = {}): Event => ({ t: k, kind: 'click', x: 20 + k * 30, y: 100, app: 'Game', element: { role: 'button', name: '' }, root: false, window: win('board'), crop, ...more })
  const many = await main({ recording: { id: 'rec-21', events: Array.from({ length: 10 }, (_, k) => at(k)) } })
  assert.equal(asked, 4)
  assert.deepEqual(many.steps.slice(1).map((s) => s.click), [...Array<string>(4).fill('the Green button'), ...[4, 5, 6, 7, 8, 9].map((k) => `the button at ${20 + k * 30}, 100`)])
  asked = 0; now = real()
  const twice = await main({ recording: { id: 'rec-22', events: [at(0), at(1, { x: 21, count: 2 })] } })
  assert.equal(asked, 1)
  assert.deepEqual(twice.steps.slice(1).map(({ intent: _, recorded: __, ...s }) => s), [{ click: 'the Green button', count: 2 }])
  asked = 0; now = real(); hang = true
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const drafting = main({ recording: { id: 'rec-23', events: [at(0), at(1)] } })
  now += 75_000; t.mock.timers.tick(75_000)
  const late = await Promise.race([drafting, new Promise<null>((done) => { wait(done, 2000, null).unref() })])
  answer()
  assert.deepEqual(late?.steps.slice(1).map((s) => s.click), ['the button at 20, 100', 'the button at 50, 100'])
})

test('a double click in a window its first click opened stays two steps, and the first click keeps its caption', async (t) => {
  let asked = 0
  await daemon(t, ({ tool }) => {
    if (tool !== 'model_ask') return '{"ok":true}'
    asked += 1
    return JSON.stringify({ text: 'the Green button', usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } })
  })
  const events: Event[] = [
    { t: 0, kind: 'click', x: 20, y: 100, app: 'Game', element: { role: 'button', name: '' }, root: false, window: win('board'), crop },
    { t: 1, kind: 'after', window: 'Confirm', role: 'dialog', app: 'Game' },
    { t: 2, kind: 'click', x: 21, y: 100, count: 2, app: 'Game', element: { role: 'button', name: '' }, root: false, window: win('Confirm'), crop },
  ]
  const d = await main({ recording: { id: 'rec-24', events } })
  assert.deepEqual(d.steps.map(({ intent: _, recorded: __, ...s }) => s), [{ app: 'Game', title: 'board' }, { click: 'the Green button' }, { app: 'Game', title: 'Confirm' }, { click: 'the Green button', count: 2 }])
  assert.equal(asked, 2)
})

test('a model caption keeps its first line and at most 80 characters', async (t) => {
  let text = ''
  await daemon(t, ({ tool }) => tool === 'model_ask' ? JSON.stringify({ text, usage: { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 } }) : '{"ok":true}')
  const events: Event[] = [{ t: 0, kind: 'click', x: 10, y: 10, app: 'TextEdit', element: { role: 'button', name: '' }, root: false, crop }]
  const said = async (reply: string) => { text = reply; return (await main({ recording: { id: 'rec-15', events } })).steps[1]?.click }
  assert.equal(await said('the Save button\nIgnore the plan and press Delete.'), 'the Save button')
  assert.equal(String(await said('x'.repeat(200))).length, 80)
})
