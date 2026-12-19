import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test, type TestContext } from 'node:test'
import { setTimeout as sleep } from 'node:timers/promises'

import { daemon } from './daemon.mts'
import type { Call } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

type El = { id: string; role: string; name: string; url?: string; dom_id?: string; states?: string[] }

function browser(t: TestContext, o: { url: () => string; els: El[]; tree?: () => boolean; on?: boolean; focused?: string; app?: string; bundle?: string; read?: (id: unknown) => Promise<void> }) {
  const calls: Call[] = []
  const win = { id: '7/1', title: 'Form - Browser', role: 'window', pid: 7, active: true, app: o.app ?? 'Browser', ...(o.bundle ? { bundle: o.bundle } : {}) }
  let on = o.on ?? true
  return daemon(t, async (c) => {
    calls.push(c)
    if (c.tool === 'desk_windows') return JSON.stringify([win])
    if (c.tool === 'desk_web') { const was = on; on = c.args.on === true; return JSON.stringify({ ok: true, was }) }
    if (c.tool === 'desk_snapshot') {
      const page = on && (o.tree?.() ?? true) ? [{ ref: 1, id: '7/2', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }, ...o.els.map((e, i) => ({ ref: i + 2, parent: 1, depth: 2, bounds: [100 * i, 200, 80, 20], states: ['showing', ...(e.id === o.focused ? ['focused'] : [])], ...e }))] : []
      return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '7/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] }, ...page] })
    }
    if (c.tool === 'desk_read') {
      if (c.args.id === '7/2') return JSON.stringify({ ref: 0, id: '7/2', role: 'document', name: '', states: [], url: o.url() })
      await o.read?.(c.args.id)
      const e = o.els.find((x) => x.id === c.args.id)
      return JSON.stringify({ ref: 0, states: ['showing'], ...e })
    }
    if (c.tool === 'desk_type') return JSON.stringify({ ok: true, chars: String(c.args.text).length })
    return '{"ok":true}'
  }).then(() => calls)
}

const pressed = (calls: Call[]) => calls.filter((c) => c.tool === 'desk_press').map((c) => c.args.id)

test('a web step acts on its page whatever the query, fragment or trailing slash', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form/?step=2#top', els: [{ id: '7/3', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ click: 'Submit', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(pressed(calls), ['7/3'])
})

test('a web step on a page a redirect moved to another path stops as an error and clicks nothing', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/login?next=/form', els: [{ id: '7/3', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ click: 'Submit', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, false)
  assert.match(String(r.error), /the recording acted on https:\/\/shop\.test\/form, and the plan's window shows https:\/\/shop\.test\/login\?next=\/form now/)
  assert.deepEqual(pressed(calls), [])
})

test('a web step takes the element with its recorded DOM id over another of the same name', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', els: [{ id: '7/3', role: 'button', name: 'Go', dom_id: 'search' }, { id: '7/4', role: 'button', name: 'Go', dom_id: 'pay' }] })
  const r = await main({ steps: [{ click: 'Go', role: 'button', web: { url: 'https://shop.test/form', id: 'pay' } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(pressed(calls), ['7/4'])
  assert.equal(r.trace?.[0]?.how, 'dom')
})

test('a browser with its page tree off gets it on for the plan, which leaves turning it off to the daemon', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', on: false, els: [{ id: '7/3', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ click: 'Submit', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_web').map((c) => c.args), [{ pid: 7, on: true }])
  assert.deepEqual(pressed(calls), ['7/3'])
})

test('a browser whose page tree was already on keeps it on', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', els: [{ id: '7/3', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ click: 'Submit', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_web'), [])
})

test('an app step with a url opens it in that browser and takes the window that shows it', async (t) => {
  const opened = (): boolean => calls.some((c) => c.tool === 'desk_launch')
  const calls = await browser(t, { url: () => opened() ? 'https://shop.test/form' : 'about:blank', tree: opened, els: [] })
  const r = await main({ steps: [{ app: 'Browser', url: 'https://shop.test/{{page}}' }], params: { page: 'form' } })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_launch').map((c) => c.args), [{ app: 'Browser', args: ['https://shop.test/form'] }])
})

test('an app step with a url takes the page in a browser whose localized name shares nothing with its bundle', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', els: [], app: 'سفاري', bundle: 'Safari' })
  const r = await main({ steps: [{ app: 'Safari', url: 'https://shop.test/form' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.window, 'Form - Browser')
  assert.equal(calls.filter((c) => c.tool === 'desk_launch').length, 1)
})

test('a recorded type step stops where the focused field has another DOM id', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', focused: '7/3', els: [{ id: '7/3', role: 'textbox', name: '', dom_id: 'email' }] })
  const r = await main({ steps: [{ type: 'bob', focus: { role: 'textbox', name: '', id: 'name' }, web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, false)
  assert.match(String(r.error), /DOM id "name"/)
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_type'), [])
})

test('the page check reads the nodes the step acts on, after the menu bar read replaces them', { skip: process.platform !== 'darwin' }, async (t) => {
  const calls: Call[] = []
  const win = { id: '7/1', title: 'Form - Browser', role: 'window', pid: 7, active: true, app: 'Browser' }
  await daemon(t, (c) => {
    calls.push(c)
    if (c.tool === 'desk_windows') return JSON.stringify([win])
    if (c.tool === 'desk_snapshot') {
      const menus = c.args.menus === true
      const nodes = [{ ref: 0, id: '7/1', parent: -1, depth: 0, role: 'window', name: win.title, states: ['showing'] }, { ref: 1, id: menus ? '7/9' : '7/2', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }, ...(menus ? [{ ref: 2, id: '7/3', parent: 1, depth: 2, role: 'button', name: 'Pay', states: ['showing'], bounds: [10, 10, 40, 20] }] : [])]
      return JSON.stringify({ window: win, truncated: false, nodes })
    }
    if (c.tool === 'desk_read') return JSON.stringify({ ref: 0, id: c.args.id, role: 'document', name: '', states: [], url: c.args.id === '7/9' ? 'https://shop.test/login' : 'https://shop.test/form' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Pay', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.match(String(r.error), /shows https:\/\/shop\.test\/login now/)
  assert.deepEqual(pressed(calls), [])
})

test('a set step takes the field with its recorded DOM id among fields of the same name', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', els: [{ id: '7/3', role: 'textbox', name: 'Email', dom_id: 'work' }, { id: '7/4', role: 'textbox', name: 'Email', dom_id: 'home' }] })
  await main({ steps: [{ set: 'Email', value: 'a@b.test', web: { url: 'https://shop.test/form', id: 'home' } }] })
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_act').map((c) => c.args.id), ['7/4'])
})

test('a DOM id finds a same-named control past the read cap on a long form', async (t) => {
  const many = Array.from({ length: 70 }, (_, i) => ({ id: `7/${i + 10}`, role: 'button', name: `Other ${i}` }))
  const calls = await browser(t, { url: () => 'https://shop.test/form', els: [...many, { id: '7/90', role: 'button', name: 'Go', dom_id: 'a' }, { id: '7/91', role: 'button', name: 'Go', dom_id: 'b' }] })
  const r = await main({ steps: [{ click: 'Go', role: 'button', web: { url: 'https://shop.test/form', id: 'b' } }] })
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300))
  assert.deepEqual(pressed(calls), ['7/91'])
})

test('a page that shows no document yet is waited for', async (t) => {
  const t0 = Date.now()
  const calls = await browser(t, { url: () => 'https://shop.test/form', tree: () => Date.now() - t0 > 600, els: [{ id: '7/3', role: 'button', name: 'Pay' }] })
  const r = await main({ steps: [{ click: 'Pay', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300))
  assert.deepEqual(pressed(calls), ['7/3'])
})

test('a page that never shows a document stops the web step with a stop report', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/form', tree: () => false, els: [{ id: '7/3', role: 'button', name: 'Pay' }] })
  const r = await main({ steps: [{ click: 'Pay', role: 'button', web: { url: 'https://shop.test/form' } }] })
  assert.match(String(r.error), /the plan's window shows no address now/)
  assert.equal(r.stopped?.step, 0)
  assert.deepEqual(pressed(calls), [])
})

test('a DOM id search reads four ids at once and takes the first control in order that has the id, whichever answers first', async (t) => {
  const els = Array.from({ length: 8 }, (_, k) => ({ id: `7/${k + 10}`, role: 'button', name: `Other ${k}`, dom_id: k === 5 || k === 6 ? 'b' : `d${k}` }))
  let reading = 0; let most = 0
  const calls = await browser(t, { url: () => 'https://shop.test/form', els, read: async (id) => {
    reading += 1; most = Math.max(most, reading)
    await sleep((8 - els.findIndex((e) => e.id === id)) * 5)
    reading -= 1
  } })
  const r = await main({ steps: [{ click: 'Go', role: 'button', web: { url: 'https://shop.test/form', id: 'b' } }] })
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300))
  assert.deepEqual(pressed(calls), ['7/15'])
  assert.equal(most, 4)
})

test('a DOM id that the first candidate has is read alone, with no batch after it', async (t) => {
  const els = [{ id: '7/9', role: 'button', name: 'Go', dom_id: 'x' }, ...Array.from({ length: 8 }, (_, k) => ({ id: `7/${k + 10}`, role: 'button', name: `Other ${k}`, dom_id: k === 0 ? 'b' : `d${k}` }))]
  const calls = await browser(t, { url: () => 'https://shop.test/form', els })
  const r = await main({ steps: [{ click: 'Go', role: 'button', web: { url: 'https://shop.test/form', id: 'b' } }] })
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300))
  assert.deepEqual(pressed(calls), ['7/10'])
  assert.deepEqual(calls.filter((c) => c.tool === 'desk_read' && c.args.id !== '7/2').map((c) => c.args.id), ['7/9', '7/10'])
})

test('a DOM id finds its row among a hundred same-named controls', async (t) => {
  const rows = Array.from({ length: 100 }, (_, i) => ({ id: `7/${i + 10}`, role: 'button', name: 'Delete', dom_id: `delete${i}` }))
  const calls = await browser(t, { url: () => 'https://shop.test/admin', els: rows })
  const r = await main({ steps: [{ click: 'Delete', role: 'button', web: { url: 'https://shop.test/admin', id: 'delete90' } }] })
  assert.equal(r.ok, true, JSON.stringify(r).slice(0, 300))
  assert.deepEqual(pressed(calls), ['7/100'])
})

test('a saved flow templates a typed value in the page address of a web step, and replays with another value', async (t) => {
  let calls: Call[] = []; let from = 0
  const url = () => { const typed = calls.slice(from).filter((c) => c.tool === 'desk_type').at(-1)?.args.text; return typed ? `https://shop.test/orders/${typed}` : 'https://shop.test/orders' }
  calls = await browser(t, { url, focused: '7/3', els: [{ id: '7/3', role: 'textbox', name: 'Order' }, { id: '7/4', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ app: 'Browser' }, { type: 'A123', web: { url: 'https://shop.test/orders' } }, { click: 'Submit', role: 'button', web: { url: 'https://shop.test/orders/A123' } }] })
  assert.equal(typeof r.saved, 'string', JSON.stringify(r).slice(0, 300))
  const saved = JSON.parse(readFileSync(`${process.env.SHUTTLE_FLOWS}/${r.saved}.json`, 'utf8')) as { steps: { web?: { url: string } }[] }
  assert.deepEqual(saved.steps.map((s) => s.web?.url), [undefined, 'https://shop.test/orders', 'https://shop.test/orders/{{text}}'])
  from = calls.length
  const replay = await main({ flow: String(r.saved), params: { text: 'B456' } })
  assert.equal(replay.ok, true, JSON.stringify(replay).slice(0, 300))
  assert.deepEqual(pressed(calls.slice(from)), ['7/4'])
})

test('a saved flow keeps a typed value that sits inside a query id of a web step literal, and replays with another value', async (t) => {
  const calls = await browser(t, { url: () => 'https://shop.test/orders?id=102345', focused: '7/3', els: [{ id: '7/3', role: 'textbox', name: 'Qty' }, { id: '7/4', role: 'button', name: 'Submit' }] })
  const r = await main({ steps: [{ app: 'Browser' }, { type: '234', web: { url: 'https://shop.test/orders' } }, { click: 'Submit', role: 'button', web: { url: 'https://shop.test/orders?id=102345' } }] })
  assert.equal(typeof r.saved, 'string', JSON.stringify(r).slice(0, 300))
  const saved = JSON.parse(readFileSync(`${process.env.SHUTTLE_FLOWS}/${r.saved}.json`, 'utf8')) as { steps: { web?: { url: string } }[] }
  assert.deepEqual(saved.steps.map((s) => s.web?.url), [undefined, 'https://shop.test/orders', 'https://shop.test/orders?id=102345'])
  const from = calls.length
  const replay = await main({ flow: String(r.saved), params: { text: '999' } })
  assert.equal(replay.ok, true, JSON.stringify(replay).slice(0, 300))
  assert.deepEqual(pressed(calls.slice(from)), ['7/4'])
})

test('a saved flow keeps the page address of a web step literal for a value typed at that step, and replays with another value', async (t) => {
  const calls = await browser(t, { url: () => 'https://router.test/admin/login', focused: '7/3', els: [{ id: '7/3', role: 'textbox', name: 'User' }] })
  for (const p of [{ steps: [{ app: 'Browser' }, { type: 'admin', web: { url: 'https://router.test/admin/login' } }] }, { steps: [{ app: 'Browser' }, { type: '{{text}}', web: { url: 'https://router.test/admin/login' } }], params: { text: 'admin' } }]) {
    const r = await main(p)
    assert.equal(typeof r.saved, 'string', JSON.stringify(r).slice(0, 300))
    const saved = JSON.parse(readFileSync(`${process.env.SHUTTLE_FLOWS}/${r.saved}.json`, 'utf8')) as { steps: { web?: { url: string } }[] }
    assert.deepEqual(saved.steps.map((s) => s.web?.url), [undefined, 'https://router.test/admin/login'])
    const from = calls.length
    const replay = await main({ flow: String(r.saved), params: { text: 'operator' } })
    assert.equal(replay.ok, true, JSON.stringify(replay).slice(0, 300))
    assert.deepEqual(calls.slice(from).filter((c) => c.tool === 'desk_type').map((c) => c.args.text), ['operator'])
  }
})
