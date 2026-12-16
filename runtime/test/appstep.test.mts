import assert from 'node:assert/strict'
import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { constants, copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname } from 'node:path'
import { test, type TestContext } from 'node:test'

import { daemon, desktop, inMode } from './daemon.mts'
import type { Call, Reply, W } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'

type Win = W & { bundle?: string; stale?: boolean }

const opened = (pid: number) => JSON.stringify({ ok: true, launched: 'Launched', background: true, pid })

async function apps(t: TestContext, ws: Win[], launch: () => Reply = () => '{"ok":true}', own: (c: Call) => Reply | undefined = () => undefined) {
  const focused: unknown[] = []; const launched: unknown[] = []
  await daemon(t, desktop(ws, (c) => {
    if (c.tool === 'desk_launch') { launched.push(c.args.app); return launch() }
    if (c.tool !== 'desk_focus') return own(c)
    const { window, pid } = c.args
    focused.push([window, pid])
    const w = ws.find((x) => x.title === window && x.pid === pid)
    if (!w) return { text: `no window "${String(window)}"`, error: true }
    for (const x of ws) x.active = x === w
    return JSON.stringify({ ok: true, title: window, pid })
  }).reply)
  return { focused, launched }
}

test('an app step finds a running app by the app its windows name whatever their titles, by the bundle its localized windows come from, or for a name that is no package by a title that contains it', async (t) => {
  for (const [how, app, named] of [
    ['app', 'TextEdit', { title: 'Untitled', app: 'TextEdit' }],
    ['bundle', 'TextEdit', { title: '未命名', app: '文本编辑', bundle: 'TextEdit' }],
    ['title', 'Notes Editor', { title: 'notes.txt - Notes Editor' }],
  ] as const) {
    const { launched } = await apps(t, [{ id: '1', role: 'window', pid: process.pid, active: false, ...named }])
    const r = await main({ steps: [{ app }] })
    assert.equal(r.ok, true, `${how} ${JSON.stringify(r)}`)
    assert.equal(r.window, named.title, how)
    assert.deepEqual(launched, [], how)
  }
})

test('an app step fronts the window it read by its id when another window of the process has its title, and a named window step whose title is its own fronts it by title alone', async (t) => {
  const docs = [{ id: '41', title: 'Untitled', role: 'window', pid: process.pid, active: false, app: 'TextEdit' }, { id: '42', title: 'Untitled', role: 'window', pid: process.pid, active: false, app: 'TextEdit' }, { id: '43', title: 'Report', role: 'window', pid: process.pid, active: false, app: 'TextEdit' }]
  const focused: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([{ id: 'c', title: 'Calculator', role: 'window', pid: 9, active: !docs.some((d) => d.active) }, ...docs])
    if (tool === 'desk_focus') { focused.push(args.id); for (const d of docs) d.active = args.id === undefined ? d.title === args.window : d.id === args.id; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: docs[0], nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'TextEdit' }, { key: 'ctrl+b' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  for (const d of docs) d.active = false
  const named = await main({ steps: [{ wait: 'Report' }] })
  assert.equal(named.ok, true, JSON.stringify(named))
  assert.deepEqual(focused, ['41', undefined])
})

test('an app step takes the window a launch raised, whatever its app and title are called', async (t) => {
  const term = { id: '1', title: 'Terminal - user@box: ~', role: 'window', pid: process.pid, active: false, app: 'xfce4-terminal' }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([term])
    if (tool === 'desk_launch') { term.active = true; return JSON.stringify({ ok: true, launched: 'raised', running: true, title: term.title, pid: term.pid }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: term, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Xfce Terminal' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.window, term.title)
  assert.equal(calls.filter((c) => c === 'desk_launch').length, 1, calls.join(' '))
})

test('an app step for a package takes the window that ends in its package, not one whose package it prefixes', async (t) => {
  const suggestions = { id: '7', title: 'Settings Suggestions - com.android.settings.intelligence', role: 'frame', pid: 4562183, active: true }
  const settings = { id: '9', title: 'Settings - com.android.settings', role: 'frame', pid: 6289366, active: false }
  const { launched } = await apps(t, [suggestions, settings])
  const r = await main({ steps: [{ app: 'com.android.settings' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.window, settings.title)
  assert.deepEqual(launched, [])
})

test('an app step for a package launches it when only a package it prefixes has a window', async (t) => {
  const suggestions = { id: '7', title: 'Settings Suggestions - com.android.settings.intelligence', role: 'frame', pid: 4562183, active: true }
  const settings = { id: '9', title: 'Settings - com.android.settings', role: 'frame', pid: 6289366, active: true }
  let launched = false
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify(launched ? [{ ...suggestions, active: false }, settings] : [suggestions])
    if (tool === 'desk_focus') return { text: 'no window "com.android.settings"', error: true }
    if (tool === 'desk_launch') { launched = true; return JSON.stringify({ ok: true, launched: 'com.android.settings/.Settings' }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: settings, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'com.android.settings' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.window, settings.title)
  assert.ok(calls.includes('desk_launch'), calls.join(' '))
})

test('an app step brings a window it launched in the background to the front, even when the window reads active', async (t) => {
  const doc = { id: '1', title: 'Untitled', role: 'window', pid: process.pid, active: true, app: 'TextEdit' }
  let launched = false
  const focused: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(launched ? [doc] : [])
    if (tool === 'desk_focus') {
      if (!launched) return { text: `no window "${String(args.window)}"`, error: true }
      focused.push(args.window)
      return JSON.stringify({ ok: true, title: doc.title, pid: doc.pid })
    }
    if (tool === 'desk_launch') { launched = true; return JSON.stringify({ ok: true, launched: 'Launched TextEdit in background.', background: true }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: doc, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'TextEdit' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(focused, ['Untitled'])
})

test('an app step leaves an active window as it is when the launch stays in front or the app was already open', async (t) => {
  const doc = { id: '1', title: 'Untitled - Notepad', role: 'window', pid: process.pid, active: true, app: 'Notepad' }
  let launched = false
  const focused: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(launched ? [doc] : [])
    if (tool === 'desk_focus') {
      if (launched) focused.push(args.window)
      return launched ? JSON.stringify({ ok: true, title: doc.title, pid: doc.pid }) : { text: `no window "${String(args.window)}"`, error: true }
    }
    if (tool === 'desk_launch') { launched = true; return JSON.stringify({ ok: true, launched: 'notepad' }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: doc, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const fresh = await main({ steps: [{ app: 'Notepad' }] })
  assert.equal(fresh.ok, true, JSON.stringify(fresh))
  const open = await main({ steps: [{ app: 'Notepad' }] })
  assert.equal(open.ok, true, JSON.stringify(open))
  assert.deepEqual(focused, [])
})

test('an app step takes the window of the app it names before a window whose title holds the name, and never one that holds it inside another word', async (t) => {
  const gmail = { id: '1', title: 'Gmail - Inbox', role: 'window', pid: 7, active: true, app: 'Google Chrome' }
  const mail = { id: '2', title: 'Inbox', role: 'window', pid: 8, active: false, app: 'Mail' }
  let open = false
  const calls: string[] = []
  await daemon(t, ({ tool, args }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify(open ? [gmail, mail] : [gmail])
    if (tool === 'desk_focus') {
      const want = String(args.window); const lower = want.trim().toLowerCase()
      const all = (open ? [gmail, mail] : [gmail]).filter((w) => args.pid === undefined || w.pid === args.pid)
      const w = all.find((x) => x.title === want) ?? all.find((x) => x.title.trim().toLowerCase() === lower) ?? all.find((x) => x.title.toLowerCase().includes(lower))
      if (!w) return { text: `no window "${want}"`, error: true }
      for (const x of [gmail, mail]) x.active = x === w
      return JSON.stringify({ ok: true, title: w.title, pid: w.pid })
    }
    if (tool === 'desk_launch') { open = true; return JSON.stringify({ ok: true, launched: 'Mail' }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: mail, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const closed = await main({ steps: [{ app: 'Mail' }] })
  assert.equal(closed.ok, true, JSON.stringify(closed))
  assert.equal(closed.window, 'Inbox')
  assert.equal(calls.filter((c) => c === 'desk_launch').length, 1, calls.join(' '))
  mail.active = false; gmail.active = true; calls.length = 0
  const running = await main({ steps: [{ app: 'Mail' }] })
  assert.equal(running.ok, true, JSON.stringify(running))
  assert.equal(running.window, 'Inbox')
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step after a launch takes a new window of the launched app, never a window another app retitled meanwhile', async (t) => {
  const tab = { id: '1', title: 'Docs - Browser', role: 'window', pid: 7, active: true, app: 'Browser' }
  const mail = { id: '2', title: 'Inbox', role: 'window', pid: 8, active: true, app: 'Mailer' }
  let lists = -1
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') {
      if (lists < 0) return JSON.stringify([tab])
      lists += 1
      return JSON.stringify(lists < 4 ? [{ ...tab, title: 'News - Browser' }] : [{ ...tab, title: 'News - Browser', active: false }, mail])
    }
    if (tool === 'desk_focus') return { text: 'no window', error: true }
    if (tool === 'desk_launch') { lists = 0; return JSON.stringify({ ok: true, launched: 'Mail' }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: mail, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Mail' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.window, 'Inbox')
})

test('an app step escalates at once on a listed window whose app stopped answering, and never launches another instance', async (t) => {
  const calc = { id: '1.62/3', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 7076, active: true, app: 'soffice.bin', stale: true }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([calc])
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'libreoffice-calc' })
    return { text: 'window list is stale: "sales.ods — LibreOffice Calc" did not answer in time', error: true }
  })
  const r = await main({ steps: [{ app: 'libreoffice calc' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /is not answering accessibility: "sales\.ods — LibreOffice Calc" \(pid 7076\)/)
  assert.deepEqual(r.escalate?.windows, [calc.title])
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step escalates instead of launching when the front window of the app answers no window list', async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([{ id: '1.7/1', title: 'Desktop', role: 'window', pid: 781, active: false, app: 'xfdesktop', shell: true }])
    if (tool === 'desk_unanswered') return JSON.stringify({ id: '', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: 6204, active: false, app: 'soffice.bin' })
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'libreoffice-calc' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'LibreOffice Calc' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /is not answering accessibility: "sales\.ods — LibreOffice Calc" \(pid 6204\)/)
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step with a url escalates on a stale window of the app instead of launching it', async (t) => {
  const chrome = { id: '1.4/2', title: 'Docs - Google Chrome', role: 'frame', pid: 812, active: true, app: 'Google Chrome', stale: true }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([chrome])
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'Google Chrome' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Google Chrome', url: 'https://example.com/' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /is not answering accessibility: "Docs - Google Chrome" \(pid 812\)/)
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step by a command name escalates when the front window that answers no list belongs to its process', { skip: process.platform !== 'linux' }, async (t) => {
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return '[]'
    if (tool === 'desk_unanswered') return JSON.stringify({ id: '', title: 'sales.ods — LibreOffice Calc', role: 'window', pid: process.pid, active: false, app: 'soffice.bin' })
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'node' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'node' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /is not answering accessibility: .* wait and retry, or close it; a launch would open a second instance\. If it stopped answering .* title-bar close button .* only killing it and launching it again helps$/)
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step whose running app refuses the raise ends with that refusal and launches no second instance', { skip: process.platform !== 'linux' }, async (t) => {
  const launched: unknown[] = []
  let refusal = ''; let free: number | undefined
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return '[]'
    if (tool === 'desk_focus' && args.pid === free) return JSON.stringify({ ok: true, title: 'node', pid: free })
    if (tool === 'desk_focus') return { text: args.pid === process.pid ? refusal : 'no window "node"; windows: []', error: true }
    if (tool === 'desk_launch') { launched.push(args.app); return { text: 'launched', error: true } }
    return '{"ok":true}'
  })
  for (refusal of ['nothing was sent: another window holds the keyboard, as a password prompt does', '2 windows match the title "node", so nothing was sent: pass the window\'s id from desk windows']) {
    const r = await main({ steps: [{ app: 'node' }] })
    assert.equal(r.ok, false, JSON.stringify(r))
    assert.ok(r.escalate?.reason?.includes(refusal), JSON.stringify(r))
  }
  const second = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)']); t.after(() => second.kill())
  free = second.pid
  const r = await main({ steps: [{ app: 'node' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(launched, [])
})

test('an app step with a url escalates on a stale window whose app the page launch knows by a shorter name', async (t) => {
  const chrome = { id: '1.4/2', title: 'Docs - Chrome', role: 'window', pid: 812, active: true, app: 'Chrome', stale: true }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([chrome])
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'Google Chrome' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Google Chrome', url: 'https://example.com/' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(r.escalate?.reason ?? '', /is not answering accessibility: "Docs - Chrome" \(pid 812\)/)
  assert.ok(!calls.includes('desk_launch'), calls.join(' '))
})

test('an app step with a url launches an app whose name only begins with the name of a stale browser', async (t) => {
  const safari = { id: '1.4/2', title: 'News - Safari', role: 'window', pid: 812, active: false, app: 'Safari', stale: true }
  const preview = { id: '1.5/1', title: 'Example Domain', role: 'window', pid: 913, active: true, app: 'Safari Technology Preview' }
  let launched = false
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify(launched ? [safari, preview] : [{ ...safari, active: true }])
    if (tool === 'desk_launch') { launched = true; return JSON.stringify({ ok: true, launched: 'Safari Technology Preview' }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: preview, nodes: [{ ref: 0, id: '1.5/1', parent: -1, depth: 0, role: 'window', name: preview.title, states: ['showing'] }, { ref: 1, id: '1.5/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }], truncated: false })
    if (tool === 'desk_read') return JSON.stringify({ ref: 1, id: '1.5/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'], url: 'https://example.com/' })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Safari Technology Preview', url: 'https://example.com/' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(calls.filter((c) => c === 'desk_launch').length, 1, calls.join(' '))
})

test('on macOS an app step with a url takes the page in the app its launch answers the pid of, not in a front app whose name merely contains that app\'s name', { skip: process.platform !== 'darwin' }, async (t) => {
  const preview = { id: '1', title: 'Example Domain', role: 'window', pid: 913, active: true, app: 'Safari Technology Preview' }
  const safari = { id: '2', title: 'Example Domain', role: 'window', pid: 812, active: false, app: 'Safari' }
  const { focused } = await apps(t, [preview, safari], () => opened(812), ({ tool }) => {
    if (tool === 'desk_snapshot') return JSON.stringify({ window: preview, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Example Domain', states: ['showing'] }, { ref: 1, id: '1/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }], truncated: false })
    return tool === 'desk_read' ? JSON.stringify({ ref: 1, id: '1/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'], url: 'https://example.com/' }) : undefined
  })
  const r = await main({ steps: [{ app: 'Safari', url: 'https://example.com/' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(focused, [['Example Domain', 812]])
})

test('on macOS an app step waits for a window of the process its launch answers, and takes none that another app opens meanwhile', { skip: process.platform !== 'darwin' }, async (t) => {
  const ws: Win[] = []; let reads = 0
  const { focused } = await apps(t, ws, () => { reads = 1; ws.push({ id: '1', title: 'Update available', role: 'window', pid: 7, active: true, app: 'Updater' }); return opened(8) }, ({ tool }) => {
    if (tool === 'desk_windows' && reads && ++reads === 4) ws.push({ id: '2', title: 'Start', role: 'window', pid: 8, active: false, app: 'Helper' })
    return undefined
  })
  const r = await main({ steps: [{ app: 'Notes' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(focused, [['Start', 8]])
})

test('on macOS an app step whose launched process shows no window takes one of a process started meanwhile whose app name contains the named one, and with a url only one of exactly that name', { skip: process.platform !== 'darwin' }, async (t) => {
  let app = ''; let launched = false; const focused: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    const ws = launched ? [{ id: '1', title: 'News', role: 'window', pid: 7, active: focused.length === 0, app: 'Updater' }, { id: '2', title: 'News', role: 'window', pid: 51, active: focused.length > 0, app }] : []
    if (tool === 'desk_windows') return JSON.stringify(ws)
    if (tool === 'desk_launch') { launched = true; return opened(50) }
    if (tool === 'desk_focus') { focused.push([args.window, args.pid]); return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_snapshot') return JSON.stringify({ window: ws[1], nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'News', states: ['showing'] }, { ref: 1, id: '1/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }], truncated: false })
    if (tool === 'desk_read') return JSON.stringify({ ref: 1, id: '1/7', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'], url: 'https://example.com/' })
    return '{"ok":true}'
  })
  for (const [name, step] of [['Docker Desktop', { app: 'Docker' }], ['Firefox', { app: 'Firefox', url: 'https://example.com/' }]] as const) {
    app = name; launched = false; focused.length = 0
    const r = await main({ steps: [step] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(focused, [['News', 51]], name)
  }
})

test('an app step waits for its raise to land when the window in front is another application\'s of the same title, and the next step acts in its own', async (t) => {
  const atril: Win = { id: '1', title: 'report.pdf', role: 'window', pid: 7, active: true, app: 'atril' }
  const evince: Win = { id: '2', title: 'report.pdf', role: 'window', pid: 8, active: false, app: 'evince' }
  let late = -1; const read: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows' && late > 0 && --late === 0) { atril.active = false; evince.active = true }
    if (tool === 'desk_windows') return JSON.stringify([atril, evince])
    if (tool === 'desk_focus') { late = 4; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    if (tool === 'desk_snapshot') { read.push(args.pid); return JSON.stringify({ window: evince, nodes: [{ ref: 0, id: '2/1', parent: -1, depth: 0, role: 'button', name: 'Find', states: ['showing'] }], truncated: false }) }
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'evince' }, { click: 'Find' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([...new Set(read)], [8])
})

test('an app step never takes another application\'s window of the same title while the process it raised has one', async (t) => {
  const cases: { renamed?: string; replaced?: string; lands: number; want: RegExp | null; raises: number[] }[] = [
    { lands: 300, want: null, raises: [8, 8] },
    { renamed: 'report.pdf - 2', lands: 300, want: null, raises: [8, 8] },
    { renamed: 'notes.pdf', lands: 300, want: null, raises: [8, 8] },
    { replaced: 'Sign in to report.pdf', lands: 100, want: null, raises: [8] },
    { lands: Infinity, want: /"report\.pdf" was raised and did not come to the front within 3 s/, raises: [8, 8] }
  ]
  let atril: Win; let evince: Win; let raised: number; let raises: unknown[]; let at: typeof cases[number]
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') {
      if (raised && Date.now() - raised > at.lands) {
        if (at.replaced) return JSON.stringify([{ id: '3', title: at.replaced, role: 'window', pid: 9, active: true, app: 'signin' }])
        atril.active = false; evince.active = true
      }
      return JSON.stringify([atril, evince])
    }
    if (tool === 'desk_focus') { raises.push(args.pid); raised ||= Date.now(); evince.title = at.renamed ?? evince.title; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    return '{"ok":true}'
  })
  for (at of cases) {
    atril = { id: '1', title: 'report.pdf', role: 'window', pid: 7, active: true, app: 'atril' }
    evince = { id: '2', title: 'report.pdf', role: 'window', pid: 8, active: false, app: 'evince' }
    raised = 0; raises = []
    const r = await main({ steps: [{ app: 'evince' }] })
    if (at.want) assert.match(r.escalate?.reason ?? '', at.want); else assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(raises, at.raises, JSON.stringify(at))
  }
})

test('an app step that raises one document of a process waits until that document, not another of the same process, is in front', async (t) => {
  let a: Win; let b: Win; let lands = 0; let raised = 0; let raises: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') {
      if (raised && Date.now() - raised > lands) { a.active = false; b.active = true }
      return JSON.stringify([a, b])
    }
    if (tool === 'desk_focus') { raises.push(args.window); if (args.window === 'b.pdf') raised ||= Date.now(); return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    return '{"ok":true}'
  })
  for (lands of [300, Infinity]) {
    a = { id: '1', title: 'a.pdf', role: 'window', pid: 8, active: true, app: 'evince' }
    b = { id: '2', title: 'b.pdf', role: 'window', pid: 8, active: false, app: 'evince' }
    raised = 0; raises = []
    const r = await main({ steps: [{ app: 'evince', title: 'a.pdf' }, { app: 'evince', title: 'b.pdf' }] })
    if (lands === Infinity) assert.match(r.escalate?.reason ?? '', /"b\.pdf" was raised and did not come to the front within 3 s/, JSON.stringify(r)); else assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(raises, ['b.pdf', 'b.pdf'], JSON.stringify(r))
  }
})

test('an app step that raises one document never takes another document of the same process whose title contains its title', async (t) => {
  let a: Win; let b: Win; let lands = 0; let raised = 0; let raises: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') {
      if (raised && Date.now() - raised > lands) { a.active = false; b.active = true }
      return JSON.stringify([a, b])
    }
    if (tool === 'desk_focus') { raises.push(args.window); if (args.window === '1.txt') raised ||= Date.now(); return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    return '{"ok":true}'
  })
  for (lands of [300, Infinity]) {
    a = { id: '1', title: '11.txt', role: 'window', pid: 8, active: true, app: 'gedit' }
    b = { id: '2', title: '1.txt', role: 'window', pid: 8, active: false, app: 'gedit' }
    raised = 0; raises = []
    const r = await main({ steps: [{ app: 'gedit', title: '11.txt' }, { app: 'gedit', title: '1.txt' }] })
    if (lands === Infinity) assert.match(r.escalate?.reason ?? '', /"1\.txt" was raised and did not come to the front within 3 s/, JSON.stringify(r)); else assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(raises, ['1.txt', '1.txt'], JSON.stringify(r))
  }
})

test('on macOS an app step whose raise lands late ends at once with the text of an untitled dialog of the raised process that comes to the front', { skip: process.platform !== 'darwin' }, async (t) => {
  const mail: Win = { id: '9', title: 'Inbox', role: 'window', pid: 5, active: true, app: 'Mail' }
  const desktop: Win = { id: '1', title: '', role: 'window', pid: 3, active: false, app: 'Finder' }
  const doc: Win = { id: '2', title: 'b.rtf', role: 'window', pid: 8, active: false, app: 'TextEdit' }
  const alert: Win = { id: '3', title: '', role: 'dialog', pid: 8, active: true, app: 'TextEdit' }
  let raises = 0
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify(raises < 2 ? [mail, desktop, doc] : [alert, { ...mail, active: false }, desktop, doc])
    if (tool === 'desk_focus') { raises++; return JSON.stringify({ ok: true, title: args.window, pid: args.pid }) }
    return '{"ok":true}'
  })
  const t0 = Date.now()
  const r = await main({ steps: [{ app: 'TextEdit', title: 'b.rtf' }, { type: 'x', window: 'b.rtf' }] })
  assert.match(r.escalate?.reason ?? '', /an untitled dialog of "TextEdit"/, JSON.stringify(r))
  assert.ok(Date.now() - t0 < 2000, JSON.stringify(r))
})

test('an app step takes a floating window of its app that gets the focus, and ends with the refusal when it does not', async (t) => {
  const refusal = 'its app came to the front with the focus outside it, so nothing was sent'
  for (const focus of [true, false]) {
    const calls: string[] = []
    const editor: Win = { id: '1', title: 'notes.txt', role: 'window', pid: 7, active: true, app: 'TextEdit' }
    const dialog: Win = { id: '2', title: 'Hypervisor check failed', role: 'dialog', pid: 8, active: false, app: 'Docker Desktop' }
    await daemon(t, ({ tool, args }) => {
      calls.push(tool)
      if (tool === 'desk_windows') return JSON.stringify([dialog, editor])
      if (tool !== 'desk_focus') return '{"ok":true}'
      if (!focus) return { text: refusal, error: true }
      editor.active = false; dialog.active = true
      return JSON.stringify({ ok: true, title: args.window, pid: args.pid })
    })
    const r = await main({ steps: [{ app: 'Docker Desktop' }] })
    assert.equal(r.ok, focus, JSON.stringify(r))
    if (!focus) assert.ok(r.escalate?.reason?.includes(refusal), JSON.stringify(r))
    assert.deepEqual(calls.filter((x) => x === 'desk_focus' || x === 'desk_launch'), ['desk_focus'])
  }
})

test('an app step with a title takes the titled window of its own app, the exact title first, before a window of that title in another app', async (t) => {
  const pages = { id: '1', title: 'Untitled', role: 'window', pid: 7, active: true, app: 'Pages' }
  const second = { id: '2', title: 'Untitled 2', role: 'window', pid: 8, active: false, app: 'TextEdit' }
  const doc = { id: '3', title: 'Untitled', role: 'window', pid: 8, active: false, app: 'TextEdit' }
  const { focused } = await apps(t, [pages, second, doc])
  const r = await main({ steps: [{ app: 'TextEdit', title: 'Untitled' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(focused, [['Untitled', 8]])
  second.app = 'TextEdit'; doc.app = 'TextEdit Preview'; doc.pid = 9; focused.length = 0
  for (const w of [pages, second, doc]) w.active = w === pages
  const own = await main({ steps: [{ app: 'TextEdit', title: 'Untitled' }] })
  assert.equal(own.ok, true, JSON.stringify(own))
  assert.deepEqual(focused, [['Untitled 2', 8]])
})

test('on macOS an app step with a title never takes a window of another app it names, and launches its own app', { skip: process.platform !== 'darwin' }, async (t) => {
  const ws: Win[] = [{ id: '1', title: 'Untitled', role: 'window', pid: 7, active: true, app: 'Pages' }]
  const { focused, launched } = await apps(t, ws, () => { ws.push({ id: '2', title: 'Untitled', role: 'window', pid: 8, active: false, app: 'TextEdit' }); return JSON.stringify({ ok: true, launched: 'TextEdit' }) })
  const r = await main({ steps: [{ app: 'TextEdit', title: 'Untitled' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(launched, ['TextEdit'])
  assert.deepEqual(focused, [['Untitled', 8]])
})

test('on macOS an app step with a title whose app name neither the window\'s app nor its bundle holds takes the window of the pid its launch answers', { skip: process.platform !== 'darwin' }, async (t) => {
  const { focused, launched } = await apps(t, [{ id: '1', title: 'main.ts - shuttle', role: 'window', pid: 7, active: false, app: 'Code', bundle: 'Visual Studio Code' }], () => opened(7))
  const r = await main({ steps: [{ app: 'VS Code', title: 'main.ts' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(launched, ['VS Code'])
  assert.deepEqual(focused, [['main.ts - shuttle', 7]])
})

test('on macOS an app step with a title takes a titled window of an app whose name merely contains the step\'s app name only by the pid its launch answers, or by that name when the launch finds no single app of that name', { skip: process.platform !== 'darwin' }, async (t) => {
  const ws = [{ id: '1', title: 'Inbox', role: 'window', pid: 7, active: true, app: 'Safari Technology Preview' }]
  let refusal = ''
  const { focused, launched } = await apps(t, ws, () => {
    if (refusal) return { text: refusal, error: true }
    ws.push({ id: '2', title: 'Inbox', role: 'window', pid: 8, active: false, app: 'Safari' })
    return JSON.stringify({ ok: true, launched: 'Launched', pid: 8 })
  })
  const r = await main({ steps: [{ app: 'Safari', title: 'Inbox' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(launched, ['Safari'])
  assert.deepEqual(focused, [['Inbox', 8]])
  for (const [text, ok] of [["No installed macOS app found for name 'Technology Preview'.", true], ["The name 'Technology Preview' matches several installed macOS apps: A, B. Pass one of these names or a bundle_id.", true], ['launch_app: the user declined', false], ['launch_app: Launch failed: callback timed out', false]] as const) {
    ws.splice(1); ws[0]!.active = false; refusal = text; launched.length = 0; focused.length = 0
    const word = await main({ steps: [{ app: 'Technology Preview', title: 'Inbox' }] })
    assert.equal(word.ok, ok, JSON.stringify(word))
    assert.deepEqual(launched, ['Technology Preview'])
    assert.deepEqual(focused, ok ? [['Inbox', 7]] : [], text)
  }
})

test('on macOS an app step takes a window of an app whose name merely contains the step\'s app name when the launch answers its pid', { skip: process.platform !== 'darwin' }, async (t) => {
  const ws = [{ id: '1', title: 'Meeting', role: 'window', pid: 7, active: false, app: 'zoom.us' }]
  const { focused, launched } = await apps(t, ws, () => opened(7))
  for (const step of [{ app: 'Zoom', title: 'Meeting' }, { app: 'Zoom' }]) {
    launched.length = 0; focused.length = 0; ws[0]!.active = false
    const r = await main({ steps: [step] })
    assert.equal(r.ok, true, JSON.stringify(r))
    assert.deepEqual(launched, ['Zoom'], JSON.stringify(step))
    assert.deepEqual(focused, [['Meeting', 7]], JSON.stringify(step))
  }
})

test('on macOS an app step takes the open window of an app nested in a bundle of exactly the step\'s app name with no launch, and launches for a bundle of another name and an app with no window', { skip: process.platform !== 'darwin' }, async (t) => {
  const dir = realpathSync(mkdtempSync(`${tmpdir()}/nested-`)); const kids: ChildProcess[] = []; const path = process.env.PATH
  t.after(() => { process.env.PATH = path; for (const k of kids) k.kill(); rmSync(dir, { recursive: true, force: true }) })
  const start = async (exe: string) => {
    mkdirSync(dirname(`${dir}/${exe}`), { recursive: true }); copyFileSync(process.execPath, `${dir}/${exe}`, constants.COPYFILE_FICLONE)
    const kid = spawn(`${dir}/${exe}`, ['-e', 'console.log(1); setInterval(() => {}, 1000)'], { stdio: ['ignore', 'pipe', 'inherit'] }); kids.push(kid)
    await once(kid.stdout, 'data')
    return kid.pid ?? 0
  }
  const inner = 'Contents/MacOS/Docker Desktop.app/Contents/MacOS/Docker Desktop'
  const nested = await start(`Docker.app/${inner}`); const engine = await start(`Docker Engine.app/${inner}`)
  const backend = await start('Docker Engine.app/Contents/MacOS/com.docker.backend')
  const notes = await start('Docker Notes.app/Contents/MacOS/Docker Notes')
  const preview = await start('Safari Technology Preview.app/Contents/MacOS/Safari Technology Preview')
  const zoom = await start('zoom.us.app/Contents/MacOS/zoom.us')
  mkdirSync(`${dir}/bin`); writeFileSync(`${dir}/bin/ps`, `#!/bin/sh\necho ps >> '${dir}/ps.log'\n[ -e '${dir}/broken' ] && exit 1\nexec /bin/ps "$@"\n`, { mode: 0o755 }); process.env.PATH = `${dir}/bin:${path}`
  const asked = () => readFileSync(`${dir}/ps.log`, 'utf8').split('\n').length - 1
  const window = (id: string, pid: number, app: string, title: string): Win => ({ id, title, role: 'window', pid, active: false, app })
  const docker = (pid: number) => [window('1', notes, 'Docker Notes', 'Containers'), window('2', pid, 'Docker Desktop', 'Containers 2'), window('3', pid, 'Docker Desktop', 'Containers')]
  const ws: Win[] = []; const typed: unknown[] = []; let answer = 0; let before = 0
  const { focused, launched } = await apps(t, ws, () => { before = asked(); return answer ? opened(answer) : { text: 'launch_app: the user declined', error: true } }, ({ tool, args }) => { if (tool === 'desk_type') typed.push([args.window, args.pid]); return undefined })
  const behind = await inMode('background')
  const any = { app: 'Docker' }; const titled = { app: 'Docker', title: 'Containers' }
  for (const [how, step, list, pid, launches, ps, takes] of [
    ['exact bundle', any, docker(nested), 0, 0, 1, ['Containers 2', nested]],
    ['exact bundle, title', titled, docker(nested), 0, 0, 1, ['Containers', nested]],
    ['exact bundle, failed ps', any, docker(nested), nested, 1, 1, ['Containers 2', nested]],
    ['other bundle', any, docker(engine), backend, 1, 1, ['Containers 2', engine]],
    ['other bundle, title', titled, docker(engine), backend, 1, 1, ['Containers', engine]],
    ['longer name', any, docker(nested).slice(0, 1), 0, 1, 1, null],
    ['longer name of Safari', { app: 'Safari' }, [window('1', preview, 'Safari Technology Preview', 'Start Page')], 0, 1, 1, null],
    ['name with a suffix', { app: 'Zoom' }, [window('1', zoom, 'zoom.us', 'Meeting')], 0, 1, 1, null],
    ['no window', any, [], 0, 1, 0, null],
    ['only another app', any, [window('1', zoom, 'zoom.us', 'Meeting')], 0, 1, 0, null],
  ] as const) {
    for (const [mode, run, steps, took] of [['foreground', main, [step], focused], ['background', behind, [step, { type: 'x' }], typed]] as const) {
      ws.splice(0, ws.length, ...list.map((w) => ({ ...w }))); answer = pid; launched.length = 0; focused.length = 0; typed.length = 0; writeFileSync(`${dir}/ps.log`, ''); before = 0
      if (how === 'exact bundle, failed ps') writeFileSync(`${dir}/broken`, ''); else rmSync(`${dir}/broken`, { force: true })
      const r = await run({ steps: [...steps] })
      const row = `${how}, ${mode}: ${JSON.stringify(r)}`
      assert.deepEqual(launched, launches ? [step.app] : [], row)
      assert.equal(launches ? before : asked(), ps, row)
      assert.equal(r.ok, !!takes, row)
      assert.deepEqual(took, takes ? [takes] : [], row)
    }
  }
})

test('on macOS an app step with no title takes its own app\'s window before one of an app whose name merely contains its name, and a window of another app whose title holds its name, only by the launch pid or when no single app has that name', { skip: process.platform !== 'darwin' }, async (t) => {
  const preview = { id: '1', title: 'Safari - Apple', role: 'window', pid: 7, active: false, app: 'Safari Technology Preview' }
  const safari = { id: '2', title: 'Start Page', role: 'window', pid: 8, active: false, app: 'Safari' }
  const ws = [preview]
  let refusal = ''
  const { focused, launched } = await apps(t, ws, () => refusal ? { text: refusal, error: true } : (ws.push(safari), opened(8)))
  const alone = await main({ steps: [{ app: 'Safari' }] })
  assert.equal(alone.ok, true, JSON.stringify(alone))
  assert.deepEqual(launched, ['Safari'])
  assert.deepEqual(focused, [['Start Page', 8]])
  launched.length = 0; focused.length = 0; for (const w of ws) w.active = false
  const both = await main({ steps: [{ app: 'Safari' }] })
  assert.equal(both.ok, true, JSON.stringify(both))
  assert.deepEqual(launched, [])
  assert.deepEqual(focused, [['Start Page', 8]])
  ws.splice(0, ws.length, { ...preview, app: 'Microsoft Word', title: 'report.docx' }); refusal = "No installed macOS app found for name 'Word'."; launched.length = 0; focused.length = 0
  const word = await main({ steps: [{ app: 'Word' }] })
  assert.equal(word.ok, true, JSON.stringify(word))
  assert.deepEqual(launched, ['Word'])
  assert.deepEqual(focused, [['report.docx', 7]])
  ws.splice(0, ws.length, { ...preview, app: 'LibreOffice', title: 'sales.ods — LibreOffice Calc' }); refusal = "No installed macOS app found for name 'LibreOffice Calc'."; launched.length = 0; focused.length = 0
  const calc = await main({ steps: [{ app: 'LibreOffice Calc' }] })
  assert.equal(calc.ok, true, JSON.stringify(calc))
  assert.deepEqual(launched, ['LibreOffice Calc'])
  assert.deepEqual(focused, [['sales.ods — LibreOffice Calc', 7]])
})

test('on macOS an app step with no title escalates before any launch when a window of an app whose name merely contains the step\'s app name stopped answering', { skip: process.platform !== 'darwin' }, async (t) => {
  const zoom = { id: '1', title: 'Meeting', role: 'window', pid: 7, active: false, app: 'zoom.us' }
  const word = { id: '2', title: 'report.docx', role: 'window', pid: 9, active: false, app: 'Microsoft Word' }
  const ws: Win[] = []; let unanswered: object | null = null
  const { launched } = await apps(t, ws, () => opened(7), ({ tool }) => tool !== 'desk_unanswered' ? undefined : unanswered ? JSON.stringify(unanswered) : { text: 'none', error: true })
  for (const [app, list, gone, title, pid] of [['Zoom', [], zoom, 'Meeting', 7], ['Zoom', [{ ...zoom, stale: true }], null, 'Meeting', 7], ['Word', [], word, 'report.docx', 9]] as const) {
    ws.splice(0, ws.length, ...list); unanswered = gone
    const r = await main({ steps: [{ app }] })
    assert.equal(r.ok, false, JSON.stringify(r))
    assert.match(r.escalate?.reason ?? '', new RegExp(`is not answering accessibility: "${title}" \\(pid ${pid}\\)`))
    assert.deepEqual(launched, [])
  }
})

test('on macOS an app step with a title launches its app instead of calling it hung for another app\'s stopped window with that title', { skip: process.platform !== 'darwin' }, async (t) => {
  const ws: Win[] = [{ id: '1', title: 'Untitled', role: 'window', pid: 7, active: false, app: 'Pages', stale: true }]
  const { focused, launched } = await apps(t, ws, () => { ws.push({ id: '2', title: 'Untitled', role: 'window', pid: 8, active: false, app: 'TextEdit' }); return opened(8) }, ({ tool }) => tool === 'desk_unanswered' ? { text: 'none', error: true } : undefined)
  const r = await main({ steps: [{ app: 'TextEdit', title: 'Untitled' }] })
  assert.doesNotMatch(r.escalate?.reason ?? '', /is not answering accessibility/, JSON.stringify(r))
  assert.deepEqual(launched, ['TextEdit'])
  assert.deepEqual(focused, [['Untitled', 8]])
})

test('off macOS an app step with a title takes the titled window whose app is named by its executable, with no launch', { skip: process.platform === 'darwin' }, async (t) => {
  const { focused, launched } = await apps(t, [{ id: '1', title: 'sales.ods - LibreOffice Calc', role: 'window', pid: 7, active: false, app: 'soffice.bin' }])
  const r = await main({ steps: [{ app: 'LibreOffice Calc', title: 'sales.ods' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual(launched, [])
  assert.deepEqual(focused, [['sales.ods - LibreOffice Calc', 7]])
})

test('an app step whose launch shows no window says that the launch went out, so a retry waits instead of launching again', async (t) => {
  const other = { id: '1', title: 'Calculator', role: 'window', pid: 7, active: true, app: 'Calculator' }
  const calls: string[] = []
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([other])
    if (tool === 'desk_launch') return JSON.stringify({ ok: true, launched: 'Slowpad' })
    if (tool === 'desk_snapshot') return JSON.stringify({ window: other, nodes: [], truncated: false })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ app: 'Slowpad' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(String(r.escalate?.reason), /^app "Slowpad" was opened and showed no window within 8 s; it may still open/, JSON.stringify(r))
  assert.equal(calls.filter((c) => c === 'desk_launch').length, 1, calls.join(' '))
})
