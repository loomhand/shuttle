import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'

import { BUILD, daemon, gray } from './daemon.mts'
import { main } from '../lib/gui_plan.mts'
import { cut, png, unpng } from '../lib/png.mts'

const usage = { model: 'm', input_tokens: 1, output_tokens: 1, cached_tokens: 0 }

function screen(w: number, h: number, at: [number, number]): Buffer {
  const px = Buffer.alloc(w * h * 4, 200)
  let seed = 7
  for (let y = 0; y < 60; y++) for (let x = 0; x < 120; x++) {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff
    const i = ((at[1] + y) * w + at[0] + x) * 4
    px[i] = px[i + 1] = px[i + 2] = seed % 256
  }
  return png(w, h, 6, 4, px)
}

type Seen = { clicks: string[]; grounds: number; shots: number }

async function canvas(t: TestContext, o: { shown: Buffer; look?: number; title?: (s: Seen) => string; bounds?: [number, number, number, number]; effect?: string }): Promise<Seen> {
  const seen: Seen = { clicks: [], grounds: 0, shots: 0 }
  const win = () => ({ id: '1/1', title: o.title?.(seen) ?? 'Canvas', role: 'window', pid: process.pid, active: true, app: 'Browser', bounds: o.bounds ?? [0, 0, 800, 600] })
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win()])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win(), truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: win().title, states: ['showing'] }, { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'document', name: '', states: ['showing'] }] })
    if (tool === 'desk_screen') return '{"width":800,"height":600}'
    if (tool === 'desk_shot' && args.w === undefined) seen.shots += 1
    if (tool === 'desk_shot') return { text: '{"ok":true}', image: (args.w === undefined ? o.shown : gray(Number(args.w), Number(args.h))).toString('base64') }
    if (tool === 'desk_at' && !(Number.isInteger(args.x) && Number.isInteger(args.y))) return { text: `invalid type: floating point \`${args.x}\`, expected i32`, error: true }
    if (tool === 'desk_at') return JSON.stringify({ found: { ref: 0, id: '1/2', parent: -1, depth: 0, role: 'document', name: '', states: [] }, path: [{ id: '1/1', role: 'window', name: win().title }], pid: process.pid })
    if (tool === 'model_ground') { seen.grounds += 1; return JSON.stringify({ x: 500, y: 300, usage }) }
    if (tool === 'model_decide') {
      const a = args as { questions: Record<string, { type: string }> }
      const answers = Object.fromEntries(Object.keys(a.questions).map((k) => [k, a.questions[k]?.type === 'noul' ? { probability: o.look ?? 0.95 } : { choice: 'none', confidence: 1, probabilities: { none: 1 } }]))
      return JSON.stringify({ answers, served: { model: 'm', build: BUILD, id: null }, usage })
    }
    if (tool === 'desk_click') { seen.clicks.push(`${args.x},${args.y}`); if (o.effect) return JSON.stringify({ ok: true, effect: o.effect }) }
    return '{"ok":true}'
  })
  return seen
}

const crop = (k = 1): string => cut(unpng(screen(800, 600, [100, 100])), 60, 80, 200, 100, k).toString('base64')

test('a recorded click with no element under it finds its recorded crop where the layout moved it, with no model call', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), at: [160, 130], size: [800, 600], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, seen.grounds, r.trace?.[0]?.how], [['360,280'], 0, 'crop'])
})

test('a click found on the screen that the driver suspects changed nothing carries the caveat', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]), effect: 'suspected_noop' })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.how], [['360,280'], 'crop'])
  assert.deepEqual(r.caveats, [{ step: 0, note: 'the input was sent, and the driver saw nothing change where it expected a change; no later step read its effect' }], JSON.stringify(r))
})

test('a recorded crop taken at twice the desk scale matches a screen at desk scale', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(2), scale: 2, root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.how], [['360,280'], 'crop'])
})

test('a recorded crop cut at the screen edge clicks its point, not its centre', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), offset: [-40, 5], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.how], [['320,285'], 'crop'])
})

test('a recorded crop point at a fractional offset is checked at whole pixels and clicked by its crop', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), offset: [-40.5, 5.5], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.how], [['319.5,285.5'], 'crop'])
})

test('a recorded click whose target a parameter changed skips the crop and the point, and grounding may land on the content root', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [100, 100]) })
  const r = await main({ steps: [{ click: 'the Blue button', recorded: { text: 'the Green button', crop: crop(), at: [160, 130], size: [800, 600], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, seen.grounds, r.trace?.[0]?.how], [['500,300'], 1, 'ground'])
})

test('a target a parameter changed only in case is no recorded target, and skips the crop', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the GREEN button', recorded: { text: 'the Green button', crop: crop(), at: [160, 130], size: [800, 600], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, seen.grounds, r.trace?.[0]?.how], [['500,300'], 1, 'ground'])
})

test('a plan step that no recording made still refuses a grounded point on the content root', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [100, 100]) })
  const r = await main({ steps: [{ click: 'the Green button' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.ground?.check], [[], 'root-hit'])
})

test('a recorded click takes its recorded point last, and only in a window of the recorded size', async (t) => {
  const seen = await canvas(t, { shown: gray(800, 600), look: 0.1, bounds: [40, 30, 800, 600] })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), at: [160, 130], size: [800, 600], root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.deepEqual([seen.clicks, r.trace?.[0]?.how], [['200,160'], 'point'])
})

test('a recorded point in a window of another size is no fallback, and the step escalates with what each fallback found', async (t) => {
  const seen = await canvas(t, { shown: gray(800, 600), look: 0.1, bounds: [0, 0, 640, 480] })
  const r = await main({ steps: [{ click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), at: [160, 130], size: [800, 600], root: true } }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.deepEqual([seen.clicks, seen.shots], [[], 2])
  assert.match(r.escalate?.reason ?? '', /recorded crop matched nothing.*grounding pointed at/)
  assert.deepEqual(r.escalate?.plan_step, { click: 'the Green button' })
})

test('a step whose recorded after-window does not come stops the plan as an error', async (t) => {
  await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ click: 'the Green button', after: 'Green clicked', timeout_ms: 300, recorded: { text: 'the Green button', crop: crop(), root: true } }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.match(String(r.error), /after this step the recording saw "Green clicked" in front, and the replay did not: "Canvas" is in front/)
  assert.equal(r.escalate?.step, 0)
})

test('a step whose recorded after-window comes passes', async (t) => {
  const seen = await canvas(t, { shown: screen(800, 600, [300, 250]), title: (s) => s.clicks.length ? 'Green clicked' : 'Canvas' })
  const r = await main({ steps: [{ click: 'the Green button', after: 'Green clicked', recorded: { text: 'the Green button', crop: crop(), root: true } }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(seen.clicks.length, 1)
})

test('a recorded after-window open behind the front one fails the step and is never focused to pass it', async (t) => {
  const calls: string[] = []
  const front = { id: '1/1', title: 'Canvas', role: 'window', pid: process.pid, active: true, app: 'Browser', bounds: [0, 0, 800, 600] }
  const behind = { id: '2/1', title: 'Green clicked', role: 'window', pid: process.pid, active: false, app: 'Browser', bounds: [0, 0, 800, 600] }
  await daemon(t, ({ tool }) => {
    calls.push(tool)
    if (tool === 'desk_windows') return JSON.stringify([front, behind])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: front, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Canvas', states: ['showing'] }, { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Green', states: ['showing'], bounds: [10, 10, 50, 20] }] })
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Green', after: 'Green clicked', timeout_ms: 300 }] })
  assert.match(String(r.error), /recording saw "Green clicked" in front, and the replay did not/)
  assert.equal(calls.includes('desk_focus'), false, calls.join(' '))
})

test('a plan whose recorded click took its crop is saved as a flow', async (t) => {
  await canvas(t, { shown: screen(800, 600, [300, 250]) })
  const r = await main({ steps: [{ app: 'Browser' }, { click: 'the Green button', recorded: { text: 'the Green button', crop: crop(), root: true } }], save: 'green on canvas' })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(r.saved, 'green-on-canvas', JSON.stringify(r))
})

test('a recorded right click, double click or modifier click clicks the element centre with them instead of pressing it', async (t) => {
  const calls: { tool: string; args: Record<string, unknown> }[] = []
  const win = { id: '1/1', title: 'Files', role: 'window', pid: process.pid, active: true, app: 'Finder', bounds: [0, 0, 800, 600] }
  const file = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'report.txt', states: ['showing'], bounds: [100, 200, 40, 20] }
  await daemon(t, ({ tool, args }) => {
    calls.push({ tool, args })
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: ['showing'] }, file] })
    if (tool === 'desk_read') return JSON.stringify(file)
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'report.txt', button: 'right' }, { click: 'report.txt', count: 2, mods: ['cmd'] }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  const clicks = calls.filter((c) => c.tool === 'desk_click').map(({ args }) => ({ x: args.x, y: args.y, button: args.button, count: args.count, modifiers: args.modifiers }))
  assert.deepEqual(clicks, [{ x: 120, y: 210, button: 'right', count: undefined, modifiers: undefined }, { x: 120, y: 210, button: undefined, count: 2, modifiers: ['cmd'] }])
  assert.equal(calls.some((c) => c.tool === 'desk_press'), false)
})

for (const [how, step] of [['right click', { button: 'right' }], ['double click', { count: 2 }], ['modifier click', { mods: ['cmd'] }]] as [string, { button?: string; count?: number; mods?: string[] }][]) test(`a foreground ${how} whose element centre another window covers is not sent`, async (t) => {
  const win = { id: '1/1', title: 'Files', role: 'window', pid: process.pid, active: true, app: 'Finder', bounds: [0, 0, 800, 600] }
  const file = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'report.txt', states: ['showing'], bounds: [100, 200, 40, 20] }
  let under: () => unknown = () => ({})
  const clicks: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win, { id: '9/1', title: 'Always on top', role: 'window', pid: 9, active: false, app: 'Pinned', bounds: [0, 0, 400, 400] }])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: ['showing'] }, file] })
    if (tool === 'desk_read') return JSON.stringify(file)
    if (tool === 'desk_at') return JSON.stringify(under())
    if (tool === 'desk_click') clicks.push(args)
    return '{"ok":true}'
  })
  const covered = () => ({ found: { ref: 0, id: '1/2', parent: -1, depth: 0, role: 'button', name: 'report.txt', states: [] }, path: [{ id: '1/1', role: 'window', name: 'Files' }], pid: process.pid, covered: { title: 'Always on top', pid: 9 } })
  const foreign = () => ({ found: { ref: 0, id: '9/2', parent: -1, depth: 0, role: 'pane', name: 'Pinned', states: [] }, path: [{ id: '9/1', role: 'window', name: 'Always on top' }], pid: 9 })
  const menu = () => ({ ...covered(), covered: { title: '', pid: 9 } })
  for (const [cover, said] of [[covered, /under the window "Always on top", so the click was not sent/], [menu, /"Files", under another window, so the click was not sent/], [foreign, /which lies outside the plan window, so the click was not sent/]] as const) {
    under = cover
    const r = await main({ steps: [{ click: 'report.txt', ...step }] })
    assert.equal(r.ok, false, `${how} ${JSON.stringify(r)}`)
    assert.match(r.escalate?.reason ?? '', said, how)
  }
  assert.deepEqual(clicks, [])
})

test('a foreground right click whose hit lands in its own window, on its root, on no known process or nowhere readable is sent', async (t) => {
  const win = { id: '1/1', title: 'Files', role: 'window', pid: process.pid, active: true, app: 'Finder', bounds: [0, 0, 800, 600] }
  const file = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'report.txt', states: ['showing'], bounds: [100, 200, 40, 20] }
  let under: () => unknown = () => ({})
  let clicks = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: ['showing'] }, file] })
    if (tool === 'desk_read') return JSON.stringify(file)
    if (tool === 'desk_at') return JSON.stringify(under())
    if (tool === 'desk_click') clicks += 1
    return '{"ok":true}'
  })
  const inside = () => ({ found: { ref: 0, id: '1/2', parent: -1, depth: 0, role: 'button', name: 'report.txt', states: [] }, path: [{ id: '1/1', role: 'window', name: 'Files' }], pid: process.pid })
  const rooted = () => ({ found: { ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: [] }, path: [{ id: '1/1', role: 'window', name: 'Files' }], pid: process.pid })
  const unknown = () => ({ found: { ref: 0, id: '5/2', parent: -1, depth: 0, role: 'button', name: 'report.txt', states: [] }, path: [], pid: null })
  const failed = () => { throw new Error('desk at: the hit test failed') }
  for (const [how, hit] of [['inside', inside], ['root', rooted], ['unknown pid', unknown], ['at error', failed]] as const) {
    under = hit
    const before = clicks
    const r = await main({ steps: [{ click: 'report.txt', button: 'right' }] })
    assert.equal(r.ok, true, `${how} ${JSON.stringify(r)}`)
    assert.equal(clicks, before + 1, how)
  }
})

for (const role of ['menuitem', 'menu']) test(`a foreground right click on a ${role} is sent though its popup hangs over another window`, async (t) => {
  const win = { id: '1/1', title: 'Files', role: 'window', pid: process.pid, active: true, app: 'Finder', bounds: [0, 0, 800, 600] }
  const entry = { ref: 1, id: '1/2', parent: 0, depth: 1, role, name: 'Open Recent', states: ['showing'], bounds: [100, 200, 40, 20] }
  let clicks = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win, { id: '9/1', title: 'Always on top', role: 'window', pid: 9, active: false, app: 'Pinned', bounds: [0, 0, 400, 400] }])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: ['showing'] }, entry] })
    if (tool === 'desk_read') return JSON.stringify(entry)
    if (tool === 'desk_at') return JSON.stringify({ found: entry, path: [{ id: '1/1', role: 'window', name: 'Files' }], pid: process.pid, covered: { title: 'Always on top', pid: 9 } })
    if (tool === 'desk_click') clicks += 1
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'Open Recent', button: 'right' }] })
  assert.equal(r.ok, true, JSON.stringify(r))
  assert.equal(clicks, 1)
})

test('a foreground right click whose hit lands in a window of the same app that the plan window does not own is not sent', async (t) => {
  const win = { id: '1/1', title: 'Files', role: 'window', pid: process.pid, active: true, app: 'Finder', bounds: [0, 0, 800, 600] }
  const file = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'report.txt', states: ['showing'], bounds: [100, 200, 40, 20] }
  let clicks = 0
  await daemon(t, ({ tool }) => {
    if (tool === 'desk_windows') return JSON.stringify([win, { id: '1/9', title: 'Inspector', role: 'window', pid: process.pid, active: false, app: 'Finder', bounds: [0, 0, 400, 400] }])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1/1', parent: -1, depth: 0, role: 'window', name: 'Files', states: ['showing'] }, file] })
    if (tool === 'desk_read') return JSON.stringify(file)
    if (tool === 'desk_at') return JSON.stringify({ found: { ref: 0, id: '1/10', parent: -1, depth: 0, role: 'button', name: 'Apply', states: [] }, path: [{ id: '1/9', role: 'window', name: 'Inspector' }], pid: process.pid })
    if (tool === 'desk_click') clicks += 1
    return '{"ok":true}'
  })
  const r = await main({ steps: [{ click: 'report.txt', button: 'right' }] })
  assert.equal(r.ok, false, JSON.stringify(r))
  assert.equal(r.escalate?.reason, 'the centre of button "report.txt" is on button "Apply" under window "Inspector", which lies outside the plan window, so the click was not sent')
  assert.equal(clicks, 0)
})

test('a counted tap on a device is sent only when the hit test finds the target or an element inside it', async (t) => {
  const mode = 'android-counted'
  process.env.SHUTTLE_DESK = 'android'
  let device: typeof main
  try { device = ((await import(`../lib/gui_plan.mts?${mode}`)) as { main: typeof main }).main } finally { delete process.env.SHUTTLE_DESK }
  const win = { id: '1', title: 'Settings', role: 'window', pid: process.pid, active: true }
  const row = { ref: 1, id: '1/2', parent: 0, depth: 1, role: 'button', name: 'Wi-Fi', states: ['showing'], bounds: [0, 1190, 720, 90] }
  let under: () => unknown = () => ({})
  const clicks: unknown[] = []
  await daemon(t, ({ tool, args }) => {
    if (tool === 'desk_windows') return JSON.stringify([win])
    if (tool === 'desk_snapshot') return JSON.stringify({ window: win, truncated: false, nodes: [{ ref: 0, id: '1', parent: -1, depth: 0, role: 'window', name: 'Settings', states: ['showing'] }, row] })
    if (tool === 'desk_read') return JSON.stringify(row)
    if (tool === 'desk_at') return JSON.stringify(under())
    if (tool === 'desk_click') clicks.push(args)
    return '{"ok":true}'
  })
  const top = [{ id: '1', role: 'window', name: 'Settings' }]
  const toolbar = () => ({ found: { ref: 3, id: '1/4', parent: 2, depth: 2, role: 'button', name: 'Back', states: [] }, path: [{ id: '1/3', role: 'toolbar', name: '' }, ...top], pid: process.pid })
  const label = () => ({ found: { ref: 2, id: '1/3', parent: 1, depth: 2, role: 'text', name: 'Wi-Fi', states: [] }, path: [{ id: '1/2', role: 'button', name: 'Wi-Fi' }, ...top], pid: process.pid })
  const itself = () => ({ found: row, path: top, pid: process.pid })
  under = toolbar
  const r = await device({ steps: [{ click: 'Wi-Fi', count: 2 }] })
  assert.equal(r.escalate?.reason, 'the centre of button "Wi-Fi" is on button "Back" under window "Settings", so the click was not sent', JSON.stringify(r))
  assert.deepEqual(clicks, [])
  for (const hit of [label, itself]) {
    under = hit
    const sent = await device({ steps: [{ click: 'Wi-Fi', count: 2 }] })
    assert.equal(sent.ok, true, JSON.stringify(sent))
  }
  assert.equal(clicks.length, 2)
})
