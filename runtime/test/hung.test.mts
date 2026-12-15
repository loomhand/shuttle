import assert from 'node:assert/strict'
import { test } from 'node:test'

import { daemon } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

test('a plan whose front app stops answering escalates within the wait, names the step before, and sends no further input', async (t) => {
  const calc = { id: '1.62/3', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 7076, active: true, app: 'soffice.bin' }
  const keys: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([keys.length ? { ...calc, stale: true } : calc])
    if (tool === 'desk_key') { keys.push(args.keys); return '{"ok":true}' }
    return '{"ok":true}'
  })
  const t0 = Date.now()
  const r = await main({ steps: [{ key: 'ctrl+shift+F5' }, { key: 'ctrl+shift+4' }, { key: 'ctrl+s' }] })
  assert.ok(Date.now() - t0 < 3000, `${Date.now() - t0} ms`)
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.step, 1)
  const old = '"sales.ods — LibreOffice Calc" stopped answering accessibility after step 0 {"key":"ctrl+shift+F5"}: its app is busy or hung; wait and continue from step 1, or close it'
  const reason = r.escalate?.reason ?? ''
  if (process.platform === 'linux') {
    assert.ok(reason.startsWith(`${old}. `), reason)
    assert.ok(reason.indexOf('wait and continue') < reason.indexOf('title-bar close button'), reason)
  } else {
    assert.equal(reason, old)
  }
  assert.deepEqual(r.escalate?.windows, [calc.title])
  assert.deepEqual(keys, ['ctrl+shift+F5'])
})

test('a plan goes on when its front app answers again within the wait', async (t) => {
  const calc = { id: '1.62/3', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 7076, active: true, app: 'soffice.bin' }
  let lists = 0
  const keys: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') { lists += 1; return JSON.stringify([keys.length === 1 && lists < 6 ? { ...calc, stale: true } : calc]) }
    if (tool === 'desk_key') { keys.push(args.keys); lists = 0; return '{"ok":true}' }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ key: 'ctrl+shift+F5' }, { key: 'ctrl+shift+4' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(keys, ['ctrl+shift+F5', 'ctrl+shift+4'])
})

test('a plan goes on when the stale front window closes and the window that comes to the front answers', async (t) => {
  const main1 = { id: '1.62/3', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 7076, active: false, app: 'soffice.bin' }
  const dialog = { id: '1.62/90', title: 'Export', role: 'dialog', pid: 7076, active: true, app: 'soffice.bin', stale: true }
  let lists = 0
  const keys: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') { lists += 1; return JSON.stringify(keys.length && lists > 2 ? [{ ...main1, active: true }] : keys.length ? [dialog, main1] : [{ ...main1, active: true }]) }
    if (tool === 'desk_key') { keys.push(args.keys); lists = 0; return '{"ok":true}' }
    return '{"ok":true}'
  })
  const t0 = Date.now()
  const r = await main({ steps: [{ key: 'ctrl+shift+e' }, { key: 'ctrl+Home' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.ok(Date.now() - t0 < 1500, `${Date.now() - t0} ms`)
  assert.deepEqual(keys, ['ctrl+shift+e', 'ctrl+Home'])
})

test('a plan whose stale front app exits while another app comes to the front escalates and sends that app nothing', async (t) => {
  const calc = { id: '1.62/3', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 7076, active: true, app: 'soffice.bin' }
  const term = { id: '1.9/1', title: 'Terminal - user@box: ~', role: 'frame', pid: 5120, active: false, app: 'xfce4-terminal' }
  let lists = 0
  const keys: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') { lists += 1; return JSON.stringify(!keys.length ? [calc, term] : lists < 3 ? [{ ...calc, stale: true }, term] : [{ ...term, active: true }]) }
    if (tool === 'desk_key') { keys.push(args.keys); lists = 0; return '{"ok":true}' }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ key: 'ctrl+shift+F5' }, { key: 'ctrl+shift+4' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.step, 1)
  assert.match(r.escalate?.reason ?? '', /^"sales\.ods — LibreOffice Calc" stopped answering accessibility after step 0/)
  assert.deepEqual(keys, ['ctrl+shift+F5'])
})
