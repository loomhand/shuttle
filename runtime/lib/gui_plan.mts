import { execFileSync } from 'node:child_process'
import { appendFileSync, chmodSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { win32 } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { isDeepStrictEqual } from 'node:util'

import * as desk from './desk.mts'
import type { Win } from './desk.mts'
import { outside, PLACEHOLDER, pool } from './draft.mts'
import { cut, find as match, ring, unpng } from './png.mts'

export type Result = {
  ok?: boolean; done?: number; ms?: number; trace?: Trace[]; escalate?: Escalation; served?: desk.Served[]; error?: string; stopped?: ReturnType<typeof stopped>
  caveats?: { step: number; note?: string }[]; [key: string]: unknown
}
type Step = {
  app?: string; title?: string; menu?: string; click?: string; check?: string; on?: boolean; set?: string; value?: string
  type?: string; key?: string; wait?: string; expect?: string; verify?: string; close?: boolean; role?: string; window?: string
  timeout_ms?: number; enabled?: boolean; fp?: Fp; seen?: string; blank?: Fp; after?: string; recorded?: Recorded; focus?: Focus | 'unverified'
  button?: string; count?: number; mods?: string[]; url?: string; web?: Web; intent?: string; secret?: boolean; gone?: boolean; if_shown?: boolean
}
// frame is the role of the field's window or sheet
type Focus = { role?: string; name?: string; frame?: string; secure?: boolean; id?: string }
type Web = { url: string; id?: string }
// scale is crop pixels per desk unit
type Recorded = { text: string; crop?: string; scale?: number; offset?: [number, number]; at?: [number, number]; size?: [number, number]; root?: boolean }
type Reads = { keys?: boolean; menus?: boolean }
type Tree = { snap: desk.Snap; nodes: Node[] }
type Kept = Reads & Tree & { id: string }
type Fp = { role: string; name: string; parent: string; nth: number; of?: number; label?: string }
type Node = { ref: number; id: string; depth: number; role: string; name: string; value: string; disabled: boolean; parent: number; shortcut: string; checked: boolean; shown: boolean; focused: boolean; expanded: boolean; bounds?: [number, number, number, number] }
type Hit = { n: Node; i: number; how: string; p?: number; margin?: number }
type Flow = { name: string; named?: boolean; params: Record<string, string>; steps: Step[]; idempotent: boolean; saved_at: string; usage?: desk.Usage }
type Chain = { at: number; window: string | null; pid: number | null; name?: string; named?: boolean; params: Record<string, string>; steps: Step[]; dirty: boolean; saved?: boolean; escalated?: boolean; usage?: desk.Usage }
type Params = { steps?: Step[]; flow?: string; params?: Record<string, string>; save?: string; start?: number; find?: string; reindex?: boolean; locate?: { target: string; press?: boolean }; timeout_s?: number }
type Rec = {
  i: number; op?: string; ms?: number; served?: unknown[]; how?: string; via?: string; window?: string; seen?: string; submit?: boolean; waited?: boolean
  blank?: Fp; fp?: Fp; was?: boolean | 'mixed' | 'unknown' | null; now?: boolean; noop?: boolean; state?: string; opened?: number; path?: string[]; pick?: number[]
  focused?: string; p?: number; p_zoom?: number | null; p_full?: number | null; verdict?: Vision; ground_hit?: string; checked?: string; value?: string; ref?: string; unsaved?: boolean
  unverified?: string; menu_open?: string; caveat?: string; confirmed?: boolean; fg?: boolean; secret?: boolean; inert?: boolean; skipped?: boolean; app?: string
}
type Vision = { on?: boolean; ok?: boolean; why?: string }
type Seen = { window?: string | null; windows?: string[]; outline?: string }
type Text = { value?: string; field: boolean; cut?: boolean; secret?: boolean }
type Bare = Omit<Step, 'recorded' | 'fp' | 'blank'>
type Escalation = Seen & { reason: string; step?: number; plan_step?: Bare }
type Grounding = { what: string; ok: boolean; check: string; p?: number; p_zoom?: number | null; p_full?: number | null; why?: string; cover?: string }
type Ground = Omit<Grounding, 'what' | 'ok' | 'why' | 'cover'> & { hit: string }
type View = { png: Buffer; area: desk.Size; of?: Win }
type Trace = { i: number; op?: string; app?: string; how?: string; input?: 'foreground'; ms?: number; was?: 'on' | 'off' | 'mixed' | 'unknown'; now?: 'on' | 'off'; noop?: boolean; skipped?: boolean; ground?: Ground }

const OS = process.platform
const BEHIND = process.env.SHUTTLE_INPUT === 'background' || process.env.SHUTTLE_INPUT === 'auto'
const AUTO = process.env.SHUTTLE_INPUT === 'auto'
const ANDROID = process.env.SHUTTLE_DESK === 'android'
const MAC = OS === 'darwin' && !ANDROID
const FG: desk.Target = AUTO ? { delivery_mode: 'foreground' } : {}
const NO_PIXELS = 'background gui_plan does not read the screen, which shows whatever covers the plan\'s window'
const NO_FRONT = 'no focused window'
const TERMINAL = 'terminal emulator'
const SPENT = 'model credits are used up'
const FLOWS = process.env.SHUTTLE_FLOWS ?? ''
const RUN = process.env.SHUTTLE_RUN
const LOG = `${FLOWS}/.runs.jsonl`
const LOG_MAX = 1024 * 1024
const INDEX = `${FLOWS}/INDEX`
const PENDING = `${FLOWS}/.pending.json`
const CHAIN_AGE = 10 * 60 * 1000
const PRIVATE = { mode: 0o600 }
const ACTIVE = new Set(['button', 'checkbox', 'menuitem', 'menu', 'tab', 'textbox', 'spinbutton', 'slider', 'combobox', 'radio', 'link', 'switch', 'option', 'treeitem', 'togglebutton', 'searchbox', 'menuitemcheckbox', 'menuitemradio'])
const TOGGLES = 'checkbox|switch|togglebutton|menuitemcheckbox'
const TOGGLE_ROLES = new Set(TOGGLES.split('|'))
const TOGGLE_ITEMS = `${TOGGLES}|menuitem`
const MENU_PATH = /-?>/
const MENU_ROLES = 'menuitem|menu|menuitemcheckbox|menuitemradio'
const MENU_SHOWN = 30
const INERT_ROLES = new Set(['textbox', 'checkbox', 'radio', 'slider', 'spinbutton', 'switch'])
const ITEMS = new Set(['cell', 'listitem'])
const LISTS = new Set(['treegrid', 'list', 'tree', 'table'])
const FIELDS = 'textbox|searchbox|spinbutton|slider|combobox'
const FIELD_ROLES = new Set(FIELDS.split('|'))
const SHOWN_ROLES = new Set([...ACTIVE, 'dialog', 'alert'])
const ROOT_ROLES = new Set(['window', 'frame', 'application', 'dialog', 'document'])
const WINDOW_ROLES = new Set(['window', 'frame', 'dialog'])
const REFUSED: Partial<Record<string, string>> = { 'root-hit': ', a window or document root', 'foreign-hit': ', which lies outside the plan window', 'unknown-pid': ', whose process is unknown' }
const MARGIN = 0.25
const MATCH_BAR = 0.8
const CROP = { w: 640, h: 400 }
const SMALL = 5_000
const CROP_BAR = 0.9
const ZOOM_BAR = 0.65
const FULL_BAR = 0.95
const RING = 14
const PICK_MARGIN = 0.6
const SETTLE = 150
const FOCUS_MOVE = 500
const STALE_WAIT = 2000
const OPENING = 1000
const LIST_REUSE = 25
const WEB_TREE_MS = 4000
const PAGE_MS = 10_000
const ON_PAGE_MS = 3000
const DOM_READS = 60
const READS_AT_ONCE = 4
const BASE_SETTLE = 300
const ERASE_WAIT = 1000
const VALUE_CHARS = 200
const NAME_MAX = 260
const NAME_CUT = 80
const MAX_REPEAT = 256
const VERIFY_POLL = 200
const RUN_S = 90
const RUN_MAX_S = 110
const RUN_SPARE = 3000
const BUSY_MS = 3000
const INTO_PASSWORD = ' (into a password field)'
const ACTION_FROZE = OS === 'linux' ? '. If it stopped answering right after an accessibility action (a step that ran an element\'s action), the GTK 3 app may be waiting in a modal dialog that action opened, and it answers no accessibility call until that dialog closes: close the dialog by a click at the point of its title-bar close button on a screenshot, since desk close and {close: true} cannot reach it while its app does not answer, and send the app no key or text: a key deadlocks it for good, and then only killing it and launching it again helps' : ''
const ALERT_DESK = 'press its button with the desk tool (snapshot with the dialog\'s id from desk windows, then press with the button\'s id)'
const ALERT_WAYS = `${ALERT_DESK}, or close it with {close: true} when it has a Cancel button`
const INERT_KEY = /^shift\+[^+]$/i
const ARROW_KEY = /^(shift\+)?(arrow)?(up|down|left|right)$/i
const PAUSE = /^\s*(\d+(\.\d+)?\s*(ms|milliseconds?|s|secs?|seconds?)?|short)\s*$/i
const TITLED = /^\s*(window title|window|title)\s*:\s*/i
const BARE = /^\s*\d+(\.\d+)?\s*$/
const SAID: Record<string, string[]> = { link: ['link'], button: ['button', 'togglebutton'] }
const FILLER = new Set(['the', 'a', 'an', 'of', 'in', 'on', 'at', 'to', 'for', 'with', 'and', 'or', 'by', 'from', 'into', 'this', 'that', 'its', 'it', 'is', 'button', 'link', 'tab', 'field', 'box', 'icon', 'toggle', 'dropdown', 'input', 'control', 'item', 'entry'])
const OPS = ['app', 'menu', 'click', 'check', 'set', 'type', 'key', 'wait', 'expect', 'verify', 'close'] as const
const PINNED = ['menu', 'click', 'check', 'set', 'verify', 'wait', 'window'] as const
const TEXTS = ['app', 'title', 'menu', 'click', 'check', 'set', 'type', 'key', 'wait', 'expect', 'verify', 'window'] as const
const TEXT_CUT = '\n(the outline shows only the start of the window: desk snapshot or find reads the rest)'
const TREE_CUT = '\n(this accessibility read stopped before the end of the window: the elements past the cut are missing here; narrowing the view, e.g. by scrolling or opening a pane, brings them in)'
const SHELL_TARGET = /\b(dock|panel|taskbar|desktop)\b/i
const ANDROID_PACKAGE = /^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$/
const CHOOSER_BY_OS: Partial<Record<NodeJS.Platform, RegExp>> = { linux: /File Chooser Widget/, win32: /^\s*- (combobox|textbox) "File name:?"/m, darwin: /^\s*- text "Save As:"/m }
const CHOOSER = CHOOSER_BY_OS[OS] ?? /(?!)/
const SELECT_ALL = OS === 'darwin' ? 'cmd+a' : 'ctrl+a'
const ACTION_ONLY = 'an accessibility action ran, and on Linux its success does not show its effect; no later step read it back'
const NOOP = 'the input was sent, and the driver saw nothing change where it expected a change; no later step read its effect'
const UNCHECKED = 'the text was sent, and the device did not check that it showed, as for a web view, a field that changes what is typed, or a first line pasted where no field reports the input focus; no later step read it back'
const UNREAD_SECRET = 'the value was sent to the password field, and the field reads back nothing, so it was not checked: do not set it again; no later step read what it unlocks'
const OFF_SPACE = 'is on another Space'
const MAY_HAVE_RUN = ['input_delivery_stalled:', 'earlier_call_failed:', 'closed the connection without an answer', 'timed out']
const NAME_REFUSED = ['No installed macOS app found for name', 'matches several installed macOS apps']
const TOGGLE_UNREAD = 'the menu toggle was pressed, and its state after the press could not be confirmed; no later step read it back'
const SHORTCUT_VERBS: Record<string, string> = { 'ctrl+n': 'new', 'ctrl+s': 'save', 'ctrl+shift+s': 'save as', 'ctrl+o': 'open' }
const known = new Set<string>()
const asked = new Set<number>()
const foreground = { steps: 0 }
let busNames: string[] | null = null
let gitWorks: boolean | undefined
let lastSeen = ''
let recording = false
let typed = false
let pressed: { title: string; at: number; step: number } | null = null
let acted: { id: string; at: number } | null = null
let pressedId: string | undefined
let lastPress: string | undefined
let target: Win | null = null
let listed: Win[] = []
let targetSince = new Set<string>()
let adopted = new Set<string>()
let doubt: string | null = null
let unheard: string | undefined
let actioned = false
let noop = false
let waits = false
let userFront: Win | null = null
let BG = BEHIND
let fronted = false
let T: Record<string, number> = {}
let stepWs: { ws: Win[]; at: number } | null = null
let stepPid: number | null = null
let ifShown = false
let prior = new Set<string>()
let settleWs: { ws: Win[]; at: number; calls: number } | null = null
let picked: Win[] = []
let atStart = new Set<string>()
let aimed = false
let deadline = 0
let missBy = Infinity
let sealStep = (): void => {}

export async function main(p: Params): Promise<Result> {
  return { ...(await perform(p)), usage: desk.usage }
}

async function perform(p: Params): Promise<Result> {
  const t0 = Date.now()
  if (!FLOWS) return { ok: false, error: 'SHUTTLE_FLOWS names no flows directory' }
  try { mkdirSync(FLOWS, { recursive: true, mode: 0o700 }); chmodSync(FLOWS, 0o700) } catch {}
  if (p.reindex) { repo(); writeIndex(); git('add', '-A'); git('commit', '-q', '-m', 'sync from the flow library'); return { ok: true } }
  if (p.find) return await find(p.find)
  if (p.locate) return await locate(p.locate.target, p.locate.press ?? false)
  if (p.save && !slug(p.save)) return { ok: false, error: 'save needs a name with an ASCII letter or digit; nothing ran' }
  const odd = Object.entries(p.params ?? {}).find(([, v]: [string, unknown]) => typeof v !== 'string')?.[0]
  if (odd !== undefined) return { ok: false, error: `param "${odd}" must be a string; nothing ran` }
  if (p.save && !p.steps?.length && !p.flow) return await promote(p.save, p.params)
  let flow: Flow | null = null
  try { if (p.flow) flow = loadFlow(p.flow) } catch (e: unknown) { return { ok: false, done: 0, ms: 0, escalate: { reason: e instanceof Error ? e.message : String(e) } } }
  const params = { ...(flow?.params ?? {}), ...(p.params ?? {}) }
  const plan: Step[] = flow ? flow.steps : p.steps ?? []
  if (!plan.length) return { ok: false, error: 'pass steps, flow or find' }
  recording = !flow && !!plan[0]?.app && !p.start
  lastSeen = ''; lastPress = undefined
  const trace: Trace[] = []; const log: Record<string, unknown>[] = []
  const limit = Math.min(p.timeout_s ?? RUN_S, RUN_MAX_S) * 1000
  deadline = performance.timeOrigin + limit - RUN_SPARE
  const bad = plan.findIndex((s) => ops(s).length !== 1)
  if (bad >= 0) return { ok: false, done: 0, ms: 0, trace, escalate: { step: bad, plan_step: plan[bad] && unrecorded(plan[bad]), reason: `step ${bad} needs exactly one op of ${OPS.join(', ')}; nothing ran` } }
  const loose = plan.findIndex((s) => malformed(s, limit))
  const looseStep = plan[loose]
  if (looseStep) return { ok: false, done: 0, ms: 0, trace, escalate: { step: loose, plan_step: unrecorded(looseStep), reason: `step ${loose}: ${malformed(looseStep, limit)}; nothing ran` } }
  if (p.save && !flow && !p.start && !idempotent(plan)) {
    const c = pending()
    const was = c?.steps.filter((s) => !s.close) ?? []; const now = plan.filter((s) => !s.close)
    if (c && was.length === now.length && was.every((s, i) => bare(s, c.params) === bare(now[i] ?? {}, params, secure(s)))) {
      const r = await promote(p.save, p.params, true)
      if (r.ok) return { ...r, ran: false, why: 'these steps passed in the last plan, so they were saved without running them again; call without save to run them' }
    }
  }
  const unfilled = (s: Step) => [...Object.values(s), s.web?.url].flatMap((v) => typeof v === 'string' ? [...v.matchAll(/\{\{(\w+)(?::base)?\}\}/g)].map((x) => x[1] ?? '') : []).find((n) => params[n] === undefined)
  const gap = plan.findIndex((s, i) => i >= (p.start ?? 0) && unfilled(s))
  const gapStep = plan[gap]
  if (gapStep) return { ok: false, done: 0, ms: 0, trace, escalate: { step: gap, plan_step: unrecorded(gapStep), reason: `no value for {{${unfilled(gapStep)}}}: pass it in params; nothing ran` } }
  const blank = plan.findIndex((s, i) => i >= (p.start ?? 0) && s.if_shown && !norm(fill(s, params).window ?? ''))
  const blankStep = plan[blank]
  if (blankStep) return { ok: false, done: 0, ms: 0, trace, escalate: { step: blank, plan_step: unrecorded(blankStep), reason: `step ${blank}: if_shown needs a window name that is not empty once params fill it and title matching drops underscores, ellipses, a trailing colon and spaces; nothing ran` } }
  const spelled = (v: string, i: number) => BARE.test(v) && plan.slice(0, i).some((x) => Object.values(fill(x, params)).some((y) => typeof y === 'string' && y.includes(v.trim())))
  let wins: Win[] | undefined
  for (const [i, s] of plan.entries()) {
    const v = i < (p.start ?? 0) ? undefined : fill(s, params).wait
    if (!oddWait(v) || spelled(v, i)) continue
    if (TITLED.test(v) || !(wins ??= await desk.windows()).some((w) => awaited(w.title, v))) return { ok: false, done: 0, ms: 0, trace, escalate: { step: i, plan_step: unrecorded(s), reason: `step ${i}: ${waitMisuse(v)}; nothing ran` } }
  }
  BG = BEHIND
  const held = pending()
  const ws0 = await desk.windows(); const at0 = Date.now(); for (const w of ws0) known.add(w.title); atStart = new Set(ws0.map((w) => w.id))
  if (BG) { target = null; adopted = new Set(); doubt = null; fronted = false; userFront = desk.front(ws0); rejoin(held, ws0) }
  const vetted = new Set<string>()
  const startTitles = new Set(known)
  const start = frontOf(ws0); const startWindow = start?.title ?? null; const startPid = start ? start.pid : null
  const chained = !flow && follows(held, startWindow, startPid)
  const startRead = start && !start.title.trim() ? await look(start) : null
  const startAlert = !!startRead && isAlert(startRead.text)
  const startKept = start && startRead?.snap && startRead.nodes ? { id: start.id, snap: startRead.snap, nodes: startRead.nodes } : undefined
  const recs: Rec[] = []; const tops: (string | undefined)[] = []
  let escalate: Escalation | null = null; let done = plan.length; let diverged = false; let lastWs = ws0; let lastRan = (p.start ?? 0) - 1
  if (held && !held.dirty) putPending({ ...held, dirty: true })
  const left = () => {
    const at = (p.start ?? 0) + trace.length
    try { if (RUN) writeFileSync(`${RUN}/result.json`, JSON.stringify({ ok: false, done: at, trace, escalate: { step: at, plan_step: plan[at] && unrecorded(plan[at]), reason: plan[at] ? `the run ended during step ${at}: the steps before it ran, and step ${at} may have acted in part` : 'the run ended after its last step, before the plan was checked and saved' }, ...noted(recs) })) } catch {}
  }
  left()
  const opener = plan.findIndex((x, k) => k >= (p.start ?? 0) && !(x.wait || x.verify || x.expect))
  for (const [i, planned] of plan.entries()) {
    if (i < (p.start ?? 0)) continue
    const s = fill(planned, params); T = {}; ifShown = !!s.if_shown; const rec: Rec = { i, op: ops(s)[0] }
    const ts = Date.now(); const calls = desk.served.length
    missBy = s.window && !s.wait && (opener < 0 || i <= opener) ? ts + OPENING : Infinity
    try {
      let { ws, at: since } = i === (p.start ?? 0) ? { ws: ws0, at: at0 } : await afterSettle(); let f = BG ? frontOf(ws) : desk.front(ws)
      if (f?.stale && !s.app) {
        const was = f
        const heir = (x: Win | null) => !!x && !x.stale && (x.id === was.id || (x.pid !== null && x.pid === was.pid) || (!!was.app && x.app === was.app) || (!!s.window && norm(x.title).includes(norm(s.window))))
        for (const end = Date.now() + STALE_WAIT; !heir(f) && Date.now() < end; await sleep(50)) { ws = await desk.windows(); since = Date.now(); f = BG ? frontOf(ws) : desk.front(ws) }
        if (!heir(f)) throw new Surprise(frozen(was, lastRan, i, plan[lastRan]), { window: was.title, windows: titles(ws) })
      }
      stepWs = { ws, at: since }; stepPid = f?.pid ?? null; tops[i] = f?.title; prior = new Set(lastWs.map((x) => x.id)); lastWs = ws
      if (BG && doubt && !s.app && !s.wait && !s.if_shown) throw new Surprise(doubt, await seen())
      if (BG && i > (p.start ?? 0)) { const r = taken(ws); if (r) throw new Stolen(r, lastRan >= (p.start ?? 0) ? lastRan : i) }
      const m = s.close ? null : await hiddenModal(ws, f)
      if (m) throw new Surprise(modalBlocks(m), await seen())
      const r = reads(s)
      const pre = f && (!known.has(f.title) || !f.title.trim()) && !vetted.has(`${f.id} ${f.pid} ${f.title}`) && !(i === (p.start ?? 0) && startAlert) && !(s.window && norm(f.title).includes(norm(s.window))) && !(s.wait && f.role !== 'alert' && awaited(f.title, s.wait, s.seen)) ? await look(f, r, f === start ? startKept : undefined) : null
      if (f && pre) await calm(f, pre.text)
      if (f && pre) vetted.add(`${f.id} ${f.pid} ${f.title}`)
      const kept = f && pre?.snap && pre.nodes && f.title !== pressed?.title ? { ...r, id: f.id, snap: pre.snap, nodes: pre.nodes } : undefined
      const prev = plan[i - 1]
      unheard = undefined; actioned = false; noop = false; picked = []; aimed = chained || plan.slice(0, i).some((x) => !!x.app || !!x.wait); if (!(prev?.wait || prev?.expect || prev?.verify)) lastPress = pressedId; pressedId = undefined
      const runs = desk.foreground.runs + foreground.steps
      sealStep = () => { rec.secret = true; if (secure(planned)) return; planned.secret = s.secret = true; left() }
      const ran = plan[lastRan]; const fp = recs[lastRan]?.fp
      waits = !!(ran?.click || ran?.key || (ran?.menu && fp?.role !== 'menu'))
      await run(s, rec, kept).catch(async (e: unknown) => {
        const isLate = (x: unknown): x is Surprise => x instanceof Surprise && x.late
        if (!isLate(e) || !(ran?.menu || ran?.click || ran?.key)) throw e
        const hint = ran?.menu && fp?.role === 'menu' ? await menuHolds(fp.name, lastRan, s.click ?? s.check ?? s.set ?? '') : ''
        if (hint) { e.reason += hint; throw e }
        for (const end = Date.now() + 3000; ; await sleep(200)) {
          waits = Date.now() < end
          try { return await run(s, rec) } catch (again: unknown) { if (!isLate(again) || (Date.now() > end && !(s.check && waits))) throw again }
        }
      })
      if (rec.skipped) pressedId = lastPress
      if (!rec.skipped && s.after && await landed(s.after, s.timeout_ms ?? 5000, ws)) rec.confirmed = true
      if (unheard && !rec.unverified) rec.unverified = unheard
      if (actioned && !s.after) rec.caveat = ACTION_ONLY
      if (noop) rec.caveat ??= NOOP
      if (desk.foreground.runs + foreground.steps > runs) { rec.fg = true; fronted = true; BG = false; settleWs = null }
      const before = recs[lastRan]
      if (before && (s.expect || (s.verify && ((s.value ?? s.on ?? s.enabled) !== undefined || rec.waited)) || (s.wait && rec.seen !== tops[lastRan]))) before.confirmed = true
    } catch (e: unknown) {
      if (s.type !== undefined && String(e instanceof Error ? e.message : e).endsWith(INTO_PASSWORD)) sealStep()
      const sp = e instanceof Surprise ? e : new Surprise(e instanceof Error ? e.message : String(e), await seen())
      if ((sp.late || sp.seen.window === undefined) && sp.seen.outline === undefined && sp.reason !== NO_FRONT) sp.seen = await seen()
      if (sp.reason === NO_FRONT || sp.seen.outline === `(${NO_FRONT})`) { const u = await desk.unanswered().catch(() => null); const why = u ? `front app "${u.app ?? u.title}" (pid ${u.pid}) is not answering accessibility` : NO_FRONT; if (sp.reason === NO_FRONT) sp.reason = why; if (sp.seen.outline === `(${NO_FRONT})`) sp.seen.outline = `(${why})` }
      const step = e instanceof Stolen ? e.step : i
      const note = step === i && !recs[lastRan]?.confirmed ? recs[lastRan]?.unverified : undefined
      const theft = BG && !(e instanceof Stolen) ? taken(await desk.windows()) : null
      const reason = `${sp.reason}${note ? ` (the step before was sent but not confirmed: ${note})` : ''}${theft ? `; meanwhile ${theft}` : ''}`
      const { outline, ...shown } = sp.seen
      escalate = { step, plan_step: unrecorded(plan[step] ?? planned), reason, ...shown, ...(secure(plan[step] ?? planned) ? {} : { outline }) }; done = i
      diverged = e instanceof Diverged
    }
    stepWs = null
    rec.ms = Date.now() - ts; if (desk.served.length > calls) rec.served = desk.served.slice(calls)
    log.push({ ...rec, ...T }); recs[i] = rec
    trace.push(traced(i, rec, s, !!escalate))
    if (escalate) break
    if (!rec.skipped) lastRan = i
    left()
  }
  const last = plan[lastRan] ?? {}
  let opened = false
  let end: Win | null = null
  if (!escalate) {
    const ts = Date.now(); let { ws } = await afterSettle(); const front = frontOf(ws); const was = front?.title
    const quiet = (last.type !== undefined && !last.type.includes('\n')) || (last.key !== undefined && (INERT_KEY.test(last.key) || (ARROW_KEY.test(last.key) && front?.role === 'window')))
    if ((last.key || last.type !== undefined || last.click) && !recs[lastRan]?.submit && !quiet) {
      ws = await until((ws) => frontOf(ws)?.title !== was, recs[lastRan]?.inert ? SETTLE : 560, ws)
      if (frontOf(ws)?.title !== was) { await sleep(80); ws = await desk.windows() }
    }
    const acted = !!(last.click || last.check || last.set || last.menu || last.key || last.close || last.type !== undefined)
    const f = frontOf(ws); end = f; const o = f && (acted || f.role !== 'window') ? await outline(f) : ''
    log.push({ i: plan.length, op: 'end', ms: Date.now() - ts, window: f?.title ?? null })
    const left = f && !startTitles.has(f.title) && isDialog(o) && !(last.wait || last.app || (last.window && norm(f.title).includes(norm(last.window))))
    const theft = BG ? taken(ws) : null
    const open = recs.find((r) => r?.unverified && !r.confirmed)
    if (theft) escalate = { step: lastRan >= (p.start ?? 0) ? lastRan : plan.length, reason: theft, ...(await seen()) }
    else if (open) { const { outline, ...shown } = await seen(); escalate = { step: open.i, reason: `step ${open.i} (${open.op}) was sent but not confirmed, and no later step read its effect, so the plan cannot say it landed: ${open.unverified}`, ...shown, ...(secure(plan[open.i] ?? {}) ? {} : { outline }) } }
    else if (f && blocked(o) && recs[lastRan]?.how !== 'wm') escalate = { step: plan.length, reason: unanswered(f.title), ...(await seen()) }
    else if (f && (isAlert(o) || left)) escalate = { step: plan.length, reason: `the plan ended with "${f.title || o.split('\n')[0]}" still in front`, ...(await seen()) }
    opened = !!f && !startTitles.has(f.title) && isDialog(o)
  }
  let saved: string | undefined
  const upto = escalate?.step ?? plan.length
  const jevs = recs.filter((r) => r?.pick).length
  const settled = !escalate && !opened
  if (flow) {
    const front = escalate ? await focused() : null
    putPending(escalate ? { at: Date.now(), window: front?.title ?? null, pid: front && !isShell(front) ? front.pid : null, name: flow.name, named: true, params, steps: plan.slice(0, upto), dirty: recs.some((r) => r?.unsaved), escalated: true, saved: false, usage: plus({}, desk.usage) } : null, plan)
    if (settled && recs.every((r) => !r?.unsaved)) {
      const rewrites = recs.filter((r, i) => r?.fp && flow.steps[i] && pinned(flow.steps[i]) && !isDeepStrictEqual(r.fp, flow.steps[i].fp))
      if (rewrites.length) {
        recs.forEach((r, i) => { const st = flow.steps[i]; if (!st || !pinned(st)) return; if (r?.fp) st.fp = r.fp; if (r?.seen) st.seen = r.seen })
        flow.saved_at = new Date().toISOString(); flow.params = unsecret(flow.steps, flow.params); saveFlow(flow, `replay re-resolved ${rewrites.length} step(s)`)
      }
      saved = flow.name
    }
  } else {
    // a chain spans calls: it starts at an app step, and later calls extend it from the window it left
    const ran = plan.slice(p.start ?? 0, upto).map((s, k) => { const r = recs[(p.start ?? 0) + k]; const o: Step = { ...s }; if (r?.fp && pinned(s)) o.fp = r.fp; if (r?.seen && !s.app && pinned(s)) o.seen = r.seen; if (r?.blank) o.blank = r.blank; return o })
    const dirty = recs.some((r) => r?.unsaved)
    let chain: Chain | null = null; const prev = held
    if (plan[0]?.app && !(p.start ?? 0)) chain = { at: Date.now(), window: null, pid: null, params: { ...(p.params ?? {}) }, steps: ran, dirty, usage: plus({}, desk.usage) }
    else if (follows(prev, startWindow, startPid)) chain = { ...prev, at: Date.now(), params: { ...prev.params, ...(p.params ?? {}) }, steps: [...prev.steps, ...ran], dirty: prev.dirty || dirty, usage: plus(prev.usage, desk.usage) }
    if (chain) {
      if (p.save) { chain.name = slug(p.save); chain.named = true }
      const changes = chain.steps.some((s) => s.check || s.set || s.type !== undefined || (s.menu && s.on !== undefined))
      chain.escalated = !!escalate; chain.saved = false
      if ((settled || (!escalate && changes)) && !chain.dirty && chain.steps.some((s) => !s.app)) { saved = store(chain); chain.saved = !!saved }
      const front = escalate ? await focused() : end
      chain.window = front?.title ?? null
      if (front && !isShell(front)) chain.pid = front.pid
      putPending(chain, plan)
    } else if (prev) putPending({ ...prev, saved: false, escalated: false })
  }
  const ms = Date.now() - t0
  try { if (statSync(LOG).size > LOG_MAX) rmSync(LOG) } catch {}
  const halt = escalate && { escalate: { step: escalate.step, ...(secure(plan[escalate.step ?? -1] ?? {}) ? {} : { reason: escalate.reason }) } }
  try { appendFileSync(LOG, `${JSON.stringify({ at: new Date().toISOString(), flow: p.flow ?? null, ok: !escalate, ms, jevs, saved: saved ?? null, usage: desk.usage, steps: log, ...halt })}\n`, PRIVATE) } catch {}
  const out: Result = { ok: !escalate, done, ms, trace }
  if (saved) out[flow ? 'flow' : 'saved'] = saved
  if (flow?.usage) out.recorded_usage = flow.usage
  if (escalate) out.escalate = escalate
  else out.window = end?.title ?? null
  if (escalate && (diverged || escalate.reason.startsWith(SPENT))) out.error = escalate.reason
  if (escalate && diverged) out.stopped = stopped(plan, escalate)
  return Object.assign(out, noted(recs))
}

function noted(recs: Rec[]) {
  const notes = recs.filter((r) => r?.unverified && !r.confirmed).map((r) => ({ step: r.i, note: r.unverified }))
  const menus = recs.filter((r) => r?.menu_open).map((r) => ({ step: r.i, note: r.menu_open }))
  const caveats = recs.filter((r) => r?.caveat && !r.confirmed).map((r) => ({ step: r.i, note: r.caveat }))
  return { ...(notes.length ? { unverified: notes } : {}), ...(caveats.length ? { caveats } : {}), ...(menus.length ? { menu_open: menus } : {}) }
}

function unrecorded({ recorded: _, fp: __, blank: ___, ...s }: Step): Bare { return literal(s, s.type) ? { ...unsaid(s), type: 'the password' } : literal(s, s.value) ? { ...unsaid(s), value: 'the password' } : s }

function literal(s: Step, v: string | undefined) { return (secure(s) || (s.secret !== undefined && s.secret !== false)) && typeof v === 'string' && !!v.replace(/\{\{\w+(?::base)?\}\}|\n/g, '') }

function unsaid<T extends Step>({ intent: _, ...s }: T) { return s }

function ops(s: Step) { return OPS.filter((k) => k === 'type' ? s.type !== undefined : !!s[k]) }

function stopped(plan: Step[], e: Escalation) {
  const step = e.step ?? 0
  const remaining = plan.slice(step).map(unrecorded)
  return { step, intent: remaining[0]?.intent ?? null, reason: e.reason, remaining }
}

class Surprise extends Error {
  reason: string
  seen: Seen
  late: boolean
  constructor(reason: string, seen: Seen = {}, late = false) { super(reason); this.reason = reason; this.seen = seen; this.late = late }
}
class Diverged extends Surprise {}
class Stolen extends Surprise {
  step: number
  constructor(reason: string, step: number) { super(reason); this.step = step }
}
function taken(ws: Win[]): string | null {
  const f = desk.front(ws)
  const u = userFront
  if (!f || !target || fronted || f.pid !== target.pid || (u && (f.id === u.id || (f.id === u.owner && !ws.some((w) => w.id === u.id))))) return null
  return `"${f.title || f.app || 'the app'}" brought itself to the front though the plan sent no fronting call: background input cannot keep this app behind`
}

function terms(s: string) { return norm(s).split(/[^a-z0-9]+/).filter((w) => w.length > 1 && !FILLER.has(w)).map((w) => w.length > 3 ? w.replace(/s$/, '') : w) }
function norm(s: string) { return s.toLowerCase().replace(/[_…]|\.\.\.|:$/g, '').replace(/\s+/g, ' ').trim() }
function worded(text: string, part: string) { const p = words(part); return !!p && ` ${words(text)} `.includes(` ${p} `) }
function words(s: string) { return norm(s).split(/[^\p{L}\p{N}]+/u).filter(Boolean).join(' ') }
function slug(s: string) { return norm(s).replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 40) }
function tick(k: string, t0: number) { T[k] = (T[k] ?? 0) + Date.now() - t0 }
async function timed<R>(k: string, f: () => Promise<R>) { const t0 = Date.now(); try { return await f() } finally { tick(k, t0) } }
function* up<N extends { parent: number }>(nodes: N[], from: number): Generator<[number, N]> {
  for (let p = from; p >= 0;) { const n = nodes[p]; if (!n) return; yield [p, n]; p = n.parent }
}
function prob(j: desk.Judgment | undefined): number { return j?.probability ?? 0 }
function spent(e: unknown) { return e instanceof Error && e.message.startsWith(SPENT) }
function unspent(e: unknown): null { if (spent(e)) throw e; return null }
function menus(nodes: Node[], from: number): Node[] {
  const out: Node[] = []
  for (const [, q] of up(nodes, from)) { if (q.role !== 'menu' || (OS === 'win32' && !q.name && q.parent === 0)) break; out.push(q) }
  return out
}
function openMenus(nodes: Node[], among = nodes) { return among.filter((q) => q.role === 'menu' && nodes.some((c) => c.shown && nodes[c.parent] === q)).length }
function winMenus(nodes: Node[]) {
  const kids = new Map<Node, Node[]>(); const mixed = new Set<Node>()
  for (const c of nodes) { const q = nodes[c.parent]; if (!q || !c.shown || q.expanded || c.role === 'separator' || (c.role === 'window' && q.role === 'window')) continue; if (!(c.role === 'menu' || c.role.startsWith('menuitem'))) { mixed.add(q); continue } const k = kids.get(q); if (k) k.push(c); else kids.set(q, [c]) }
  const open = [...kids].filter(([q, cs]) => (q.role === 'toolbar' && !mixed.has(q)) || (q.role === 'window' && q !== nodes[0] && !mixed.has(q) && cs.some((c) => c.role !== 'menu' || !kids.has(c))) || (q.role === 'menu' && cs.some((c) => c.role !== 'menu')))
  const popups = new Set(open.map(([q]) => q.name).filter(Boolean)); const openers = new Set(nodes.filter((o) => o.expanded && o.name).map((o) => o.name))
  return open.length + [...kids].filter(([q, cs]) => q.role === 'menu' && cs.every((c) => c.role === 'menu') && (openers.has(q.name) || cs.some((c) => kids.has(c) || popups.has(c.name)))).length
}

function parse(snap: desk.Snap): Node[] {
  const kids = new Map<number, number>(); for (const n of snap.nodes) kids.set(n.parent, (kids.get(n.parent) ?? 0) + 1)
  const wraps = (n: desk.El) => { const out: desk.El[] = []; for (const [p, a] of up(snap.nodes, n.parent)) { if (kids.get(p) !== 1 || !/^(toolbar|group)$/.test(a.role)) break; out.push(a) } return out }
  const called = (n: desk.El) => {
    if (n.name.trim() || !ACTIVE.has(n.role) || FIELD_ROLES.has(n.role)) return n.name
    const d = n.description?.trim(); if (d) return d
    const w = wraps(n); return w.find((a) => a.name.trim())?.name || w.find((a) => a.description?.trim())?.description || ''
  }
  return snap.nodes.map((n) => ({
    ref: n.ref, id: n.id, depth: n.depth, role: n.role, name: called(n).slice(0, NAME_CUT).trim(), value: n.value ?? '', disabled: n.states.includes('disabled'), parent: n.parent,
    shortcut: n.shortcut ?? '', checked: n.states.includes('checked') || n.states.includes('pressed'), shown: n.states.includes('showing'), focused: n.states.includes('focused'), expanded: n.states.includes('expanded'), bounds: n.bounds,
  }))
}

async function focused() { return frontOf(await desk.windows()) }
async function listNow(): Promise<Win[]> {
  const k = stepWs; stepWs = null
  return k && Date.now() - k.at < LIST_REUSE ? k.ws : desk.windows()
}
async function afterSettle(): Promise<{ ws: Win[]; at: number }> {
  const k = settleWs; settleWs = null
  return k && k.calls === desk.calls.n && Date.now() - k.at < LIST_REUSE ? k : { ws: await desk.windows(), at: Date.now() }
}
function focusedIn(ws: Win[]) {
  const f = desk.front(ws); if (f) return f
  const own = ws.filter((x) => x.title.trim() && ws.some((p) => p.active && !p.title.trim() && p.pid === x.pid))
  return own.find((x) => x.title === lastSeen) ?? own.at(-1) ?? null
}
function frontOf(ws: Win[]) { return BG ? targetIn(ws) : focusedIn(ws) }
function targetIn(ws: Win[]): Win | null {
  listed = ws
  if (!target) return null
  const t = target
  const live = ws.find((x) => x.id === t.id && x.pid === t.pid) ?? null
  if (!live) doubt = `the plan's window "${t.title}" is gone, and background gui_plan never takes another window of that title for it`
  const mine = new Set(live ? [live.id] : [])
  const owned: Win[] = []
  // on macOS the one new ownerless dialog of the target's app belongs to the target
  function belongs(x: Win) {
    if (x.owner !== undefined) return mine.has(x.owner)
    if (OS !== 'darwin' || x.pid !== t.pid || x.role !== 'dialog') return false
    if (adopted.has(x.id)) return true
    const fresh = ws.filter((y) => y.owner === undefined && y.pid === t.pid && y.role === 'dialog' && !targetSince.has(y.id) && !adopted.has(y.id))
    if (fresh.length > 1) { doubt = `${fresh.length} dialogs of the app opened with no owner the OS names, and background gui_plan never guesses which one belongs to the plan's window`; return false }
    if (fresh[0]?.id !== x.id) return false
    adopted.add(x.id); return true
  }
  for (let grew = true; grew;) {
    grew = false
    for (const x of ws) if (!mine.has(x.id) && belongs(x) && (!!x.title.trim() || x.role !== 'window')) { mine.add(x.id); owned.push(x); grew = true }
  }
  const leaves = owned.filter((x) => !owned.some((y) => y.owner === x.id))
  return leaves.find((x) => x.active) ?? leaves.at(-1) ?? live
}
function* chain(w: Win, ws: Win[]) { for (let x: Win | undefined = w, k = 0; x && k <= ws.length; x = ws.find((y) => y.id === x?.owner), k++) yield x }
function host(w: Win, ws: Win[]) { let x = w; for (let o = OS === 'darwin' ? x.owner : undefined; o; o = x.owner) { const up = ws.find((y) => y.id === o); if (!up) break; x = up } return x }
function ours(x: Win, ws: Win[]) { for (const y of chain(x, ws)) if ((y.id === target?.id && y.pid === target.pid) || (adopted.has(y.id) && y.pid === target?.pid)) return true; return false }
function ownerOf(w: Win, ws: Win[]) {
  let x = w; for (const y of chain(w, ws)) x = y
  return x.id !== w.id ? x : ws.find((y) => y.id === target?.id && y.pid === target.pid && y.id !== w.id)
}
async function front(w: Win | null) {
  const to = w ? at(w) : {}
  if (to.window !== undefined) await desk.focus(to.window, to.pid)
  BG = false; fronted = true; foreground.steps += 1
}
function follow(w: Win, ws: Win[]) { target = w; doubt = null; targetSince = new Set(ws.map((x) => x.id)) }
function follows(c: Chain | null, title: string | null, pid: number | null): c is Chain { return !!c && Date.now() - c.at < CHAIN_AGE && ((!!title && c.window === title) || (c.pid !== null && c.pid === pid)) }
function rejoin(c: Chain | null, ws: Win[]) { const [was, twin] = c && Date.now() - c.at < CHAIN_AGE ? ws.filter((w) => w.title === c.window && w.pid === c.pid) : []; if (was && !twin) follow(was, ws) }
// a macOS sheet has no window of its own, so its input goes to the window it hangs on
function at(w: Win | null): desk.Target {
  if (!BG) return FG
  if (!w) return {}
  if (doubt) throw new Surprise(doubt)
  const to = host(w, listed)
  unique(to)
  for (const y of listed) targetSince.add(y.id)
  return { window: to.title, pid: to.pid }
}
function lined(w: Win | null, ws: Win[], text: string): desk.Target {
  if (BG || ANDROID || OS === 'linux' || !w?.active || !/\n[^]/.test(text)) return at(w)
  const to = host(w, ws)
  const under = (y: Win) => { let z: Win | undefined = y; for (let k = 0; z && k <= ws.length; k++, z = ws.find((v) => v.id === z?.owner)) if (z.id === to.id) return true; return false }
  return !to.title.trim() || ws.some((y) => !under(y) && y.pid === to.pid && y.title === to.title) ? FG : { ...FG, window: to.title, pid: to.pid }
}
function alone(w: Win | null | undefined, ws = picked): Win | null {
  return w && MAC && w.owner === undefined && !twinId(w, ws) ? w : null
}
async function windowView(w: Win | undefined, ws = picked): Promise<View | null> {
  const of = alone(w, ws); const b = of?.bounds
  return of && b && !inside(b, await desk.screen()) ? { png: await desk.shot({ window: of.title, pid: of.pid }), area: { left: b[0], top: b[1], width: b[2], height: b[3] }, of } : null
}
async function screenView(): Promise<View> {
  return { area: await desk.screen(), png: await desk.shot() }
}
function inside([x, y, w, h]: [number, number, number, number], { width, height }: { width: number; height: number }) { return x >= 0 && y >= 0 && x + w <= width && y + h <= height }
function crosses([ax, ay, aw, ah]: [number, number, number, number], [bx, by, bw, bh]: [number, number, number, number]) { return ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah }
function unique(w: Win) {
  if (BG && listed.some((y) => y.id !== w.id && y.pid === w.pid && y.title === w.title)) throw new Surprise(`another window of the app is also titled "${w.title}", and background input names its window by title, so it never guesses which one gets it`)
}
function traced(i: number, rec: Rec, s: Step, escalated: boolean): Trace {
  return {
    i, op: rec.op, how: rec.how,
    ...(rec.app ? { app: rec.app } : {}),
    ...(rec.fg || rec.how === 'foreground' ? { input: 'foreground' as const } : {}),
    ms: rec.ms,
    ...(rec.was !== undefined ? { was: rec.was === null ? 'unknown' : typeof rec.was === 'string' ? rec.was : rec.was ? 'on' : 'off', now: rec.noop || s.verify || escalated || !rec.confirmed ? undefined : s.on === false ? 'off' : 'on' } : {}),
    ...(rec.now !== undefined ? { now: rec.now ? 'on' : 'off' } : {}),
    ...(rec.noop ? { noop: true } : {}),
    ...(rec.skipped ? { skipped: true } : {}),
    ...(rec.checked !== undefined ? { ground: { check: rec.checked, p: rec.p, p_zoom: rec.p_zoom, p_full: rec.p_full, hit: rec.ground_hit ?? '' } } : {}),
  }
}

function heard(r: desk.Sent, rec: Rec, s: Step, sent?: string) { const declared = secure(s); if (r.protected) sealStep(); if (r.typed === false) throw new Surprise(`${typedText(s)} did not show in the focused field${sent?.includes('\n') ? ', after all its lines and the Returns between them were sent' : ''}`, {}); if (r.typed === null && !declared) rec.caveat ??= UNCHECKED; if (nooped(r)) rec.caveat ??= NOOP; rec.menu_open ??= r.menu_open; if (BG && r.unverified && (!rec.unverified || (r.unverified.includes(TERMINAL) && !rec.unverified.includes(TERMINAL)))) rec.unverified = secure(s) ? hush(r.unverified) : r.unverified }
function nooped(r: { input?: string; effect?: string }) { return (!BG || r.input === 'foreground') && r.effect === 'suspected_noop' }
function hush(note: string) { return `unverifiable: the password was sent and the target did not confirm it${note.includes(TERMINAL) ? ` (${TERMINAL})` : ''}; do not type it again` }
async function until(ok: (ws: Win[]) => boolean, ms: number, seed?: Win[]) {
  let ws = seed ?? await desk.windows()
  for (const end = Date.now() + ms; !ok(ws) && Date.now() < end;) ws = (await desk.wait(ws, end - Date.now())).windows
  return ws
}
async function current(bound = SETTLE) {
  const k = pressed; pressed = null; const t0 = Date.now()
  const ws = k ? await until((ws) => { const f = frontOf(ws); return !!f && f.title !== k.title }, bound - (t0 - k.at), await listNow()) : await listNow()
  tick('settle', t0)
  if (BG && k) { const r = taken(ws); if (r) throw new Stolen(r, k.step) }
  return ws
}
async function shortcutSettled() {
  const k = pressed; if (!k) return
  const f = frontOf(await current())
  if (Date.now() - k.at < OPENING && (!f || f.title === k.title)) pressed = k
}
function isShell(w: Win) { return !!w.shell || (OS === 'win32' && w.title === 'Program Manager') }
function titledIn(ws: Win[], title: string, pid: number | null, id?: string) { return pid !== null && ws.some((x) => x.title === title && x.pid === pid && (id === undefined || x.id === id)) }
function twinId(w: Win, ws: Win[]) { return ws.some((x) => x.id !== w.id && x.pid === w.pid && x.title === w.title) ? w.id : undefined }
async function snapOf(w: Win, r: Reads = {}): Promise<desk.Snap> {
  return BG ? desk.snapshot(undefined, { id: w.id, ...r }) : desk.snapshot(w.title, { pid: w.pid, ...r })
}
async function readTree(w: Win, r: Reads): Promise<Tree> {
  const snap = await snapOf(w, r)
  return { snap, nodes: parse(snap) }
}
async function answered(w: Win, r: Reads, tree: Tree): Promise<Tree | null> {
  for (const end = Math.min(Date.now() + BUSY_MS, deadline); tree.snap.truncated && tree.nodes.length <= 1; await sleep(VERIFY_POLL)) {
    if (Date.now() >= end) return null
    try { tree = await readTree(w, r) } catch (e: unknown) { await unblocked(e, w); throw e }
  }
  return tree
}
function busy(w: Win, since: number) { return `"${w.title}" gave no answer to the accessibility read for ${((Date.now() - since) / 1000).toFixed(1)} s: its app is busy` }
function targetRole(s: Step) {
  if (s.verify !== undefined) return s.role ?? (s.value !== undefined ? FIELDS : s.on !== undefined ? TOGGLE_ITEMS : undefined)
  return s.role ?? (s.check ? TOGGLE_ITEMS : s.set ? FIELDS : undefined)
}
function reads(s: Step): Reads {
  return { keys: !!(s.menu || s.click), menus: !!s.menu || (!!s.verify && s.on !== undefined) }
}
// the preamble snapshot serves the step's first read, which comes before any action
function reuse(kept: Kept | undefined, w: Win, r: Reads) {
  return kept?.id === w.id && !!kept.keys === !!r.keys && !!kept.menus === !!r.menus && kept.nodes.length > 1 ? kept : null
}
function render(nodes: Node[], max: number, interactive: boolean, limit = Infinity) {
  const q = (s: string) => s.slice(0, max).replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\n/g, '\\n')
  const lines: string[] = []; let size = -1
  for (const n of nodes) {
    if (size >= limit) break
    if (interactive && n.depth !== 0 && !SHOWN_ROLES.has(n.role)) continue
    const line = `${'  '.repeat(n.depth)}- ${n.role}${n.name ? ` "${q(n.name)}"` : ''}${n.disabled ? ' [disabled]' : ''}${n.checked ? ' [checked]' : ''}${n.shortcut ? ` [${n.shortcut}]` : ''}${n.id ? ` [id=${n.id}]` : ''}${n.value ? `: "${q(n.value)}"` : ''}`
    lines.push(line); size += line.length + 1
  }
  return lines.join('\n').slice(0, limit)
}
async function outline(w: Win | null, r: Reads = {}, kept?: Kept, max = 1800) {
  if (!w) return `(${NO_FRONT})`
  return (await look(w, r, kept, max)).text
}
async function look(w: Win, r: Reads = {}, kept?: Kept, max = 1800): Promise<{ text: string; snap?: desk.Snap; nodes?: Node[] }> {
  try { const k = reuse(kept, w, r); const s = k?.snap ?? await snapOf(w, r); const nodes = k?.nodes ?? parse(s); const full = render(nodes, 100, nodes.length > 60, max + 1); return { text: `${full.slice(0, max)}${s.truncated ? TREE_CUT : full.length > max ? TEXT_CUT : ''}`, snap: s, nodes } } catch (e: unknown) { return { text: String(e) } }
}
async function seen(): Promise<Seen> {
  const ws = await desk.windows(); const w = frontOf(ws)
  const windows = ws.filter((x) => x.title && !isShell(x)).map((x) => x.modal ? `${x.title} (modal dialog, ${x.modal})` : x.title)
  return { window: w?.title ?? null, windows, outline: await outline(w, { keys: true }) }
}
// a modal dialog the screen does not show takes its app's input
async function hiddenModal(ws: Win[], f: Win | null) {
  const of = (list: Win[]) => f && list.find((x) => x.modal && x.pid === f.pid)
  if (!of(ws)) return null
  await sleep(200)
  return of(await desk.windows()) ?? null
}
async function pastModal(w: Win, ws: Win[], named: boolean): Promise<{ w: Win; ws: Win[] }> {
  const over = (f: Win, list: Win[]) => list.find((x) => !!x.blocks && x.blocks === f.title && x.pid === f.pid && x.title !== f.title)
  if (!over(w, ws)) return { w, ws }
  await sleep(200)
  const now = await desk.windows(); const front = (named ? now.find((x) => x.id === w.id && x.pid === w.pid) : frontOf(now)) ?? w
  const m = over(front, now); const on = m && over(m, now)
  if (m && (named || m.modal || on)) throw new Surprise(modalBlocks(on ?? m), await seen())
  const f = m ?? front
  if (f.id !== w.id) await calm(f, await outline(f))
  return { w: f, ws: now }
}
async function calm(f: Win, o: string) {
  if (blocked(o)) throw new Surprise(unanswered(f.title), await seen())
  if (isAlert(o) || f.role === 'alert') throw new Surprise(`alert "${f.title}" is in front`, await seen())
}
function modalBlocks(m: Win) { return `modal dialog "${m.title}" is open${m.modal ? ` but ${m.modal}` : ''}, and ${m.blocks ? `"${m.blocks}"` : 'its app'} takes no input until it closes: finish it, or ${m.title.trim() ? `close it with {close: true, window: "${m.title}"}` : OS === 'darwin' ? ALERT_WAYS : `close it with {close: true}, or ${ALERT_DESK}`}` }
function blocked(o: string) { return /AT-SPI peer \S+ is not responding|no accessibility answer within/.test(o) }
async function unblocked(e: unknown, w: Win) { if (blocked(String(e))) throw new Surprise(unanswered(w.title), await seen()) }
function isChooser(o: string) { return isDialog(o) && CHOOSER.test(o) }
async function selectLine(w: Win | null, rec: Rec) { if (OS === 'darwin') rec.menu_open ??= (await desk.key(SELECT_ALL, at(w))).menu_open; else { await desk.key('home', at(w)); await desk.key('shift+end', at(w)) } }
function nameFields(nodes: Node[]) { return nodes.filter((n) => (n.role === 'combobox' || n.role === 'textbox') && /^File name:?$/.test(n.name)) }
async function eraseName(w: Win, read: { nodes?: Node[]; snap?: desk.Snap }) {
  const fields = nameFields(read.nodes ?? []); const els = read.snap?.nodes ?? []; const f = focusOf(els) ?? els.find((n) => n.states.includes('keyboard'))
  if (!f && !w.active && fields.length) return false
  if (!fields.some((n) => n.id === f?.id || (f?.role === 'textbox' && n.ref === f.parent))) throw new Surprise(`the keyboard focus of "${w.title}" is ${f ? `on ${f.role} "${f.name}"` : 'on no element it reports'}, not on its file name field, so nothing was typed`, await seen())
  const most = Math.max(0, ...fields.map((n) => n.value.length))
  await desk.key('end', at(w))
  for (let n = most < VALUE_CHARS ? most : NAME_MAX; n > 0; n -= MAX_REPEAT) await desk.key('backspace', at(w), Math.min(n, MAX_REPEAT))
  return true
}
async function setName(w: Win, name: string, rec: Rec, sub: boolean, t0: number) {
  const r = await desk.chooserName(sub ? `${name}\n` : name, at(w)); tick('act', t0)
  rec.confirmed = true
  if (!sub) return
  rec.submit = true
  if (!await closed(w.title, w.pid, w.id)) throw new Surprise(`"${w.title}" is still open after its file name was set and its ${r.pressed} button was pressed in the background, so the name may not have been taken: read the dialog before sending anything more`, await seen())
}
async function nameShown(w: Win, name: string, rec: Rec, secret: boolean) {
  const said = secret ? 'the password' : `"${name}"`; let got: Node[] = []
  for (let i = 0; i < 10; i++) {
    got = nameFields(parse(await snapOf(w))).filter((n) => n.value)
    if (got.length && got.every((n) => n.value === name && n.value.length < VALUE_CHARS)) { rec.confirmed = true; return }
    await sleep(40)
  }
  const off = got.find((n) => n.value !== name && n.value.length < VALUE_CHARS)
  if (off) throw new Surprise(`${said} did not replace the text of field "${off.name}" in "${w.title}"${secret ? '' : `, which reads "${off.value}"`}, so it was not submitted`, await seen())
  throw new Surprise(`${said} was typed into the file name field of "${w.title}", and the field's whole value could not be read back, so it was not submitted`, await seen())
}
async function echoed(w: Win, line: string, shown: Map<string, Text> | null) {
  let left = 'and it could not be erased: clear it by hand'
  try {
    const mine = async () => { const f = desk.front(await desk.windows()); return f?.id === w.id && f.pid === w.pid }
    const typed = line.replace(/[\r\n]+$/, ''); const flat = (v: string | undefined) => (v ?? '').replace(/[\r\n]/g, '')
    const want = flat(typed).trimEnd() || flat(typed); const cut = (v: string) => { const i = v.lastIndexOf(want); return i < 0 ? v : v.slice(0, i) + v.slice(i + want.length) }
    const before = shown ?? await settled(w)
    let sent = true
    if (BG) for (let n = [...typed].length; n > 0; n -= MAX_REPEAT) await desk.key('backspace', at(w), Math.min(n, MAX_REPEAT))
    else for (const _ of typed) { if (!await mine()) { sent = false; break } await desk.key('backspace', at(w)) }
    const same = (a: string, b: string, part: boolean) => a === b || (part && (a.endsWith(b) || b.endsWith(a)))
    const judge = (after: Map<string, Text> | null) => {
      const read = !!after && after.size > 0 && [...after.values()].every((t) => t.value !== undefined)
      return { read, back: read && [...after].every(([id, t]) => { const was = before?.get(id); return same(flat(t.value).trimEnd(), cut(flat(was?.value)).trimEnd(), !!was && !!(t.cut || was.cut)) }) }
    }
    let { read, back } = judge(sent && before ? await settled(w) : null)
    for (const end = Math.min(Date.now() + ERASE_WAIT, deadline); read && !back && Date.now() < end;) { await sleep(VERIFY_POLL); const next = judge(await settled(w)); if (!next.read) break; ({ read, back } = next) }
    if (sent) left = !read ? 'Backspace was sent over it, unchecked' : back ? 'and it was erased' : left
  } catch {}
  return new Surprise(`the password showed in "${w.title}", so it was not submitted, ${left}`, { window: w.title })
}
function late(w: Win) { return new Surprise(`the password showed in "${w.title}" after its Return was sent; clear it (in a terminal, for example \`clear\`) before any screenshot`, { window: w.title }) }
function changed(w: Win, note: string) { return `"${w.title}" changed while the password was typed, and nothing showed that a prompt took it, so it was not submitted: ${note}` }

function frozen(w: Win, ran: number, i: number, prev: Step | undefined) { return `"${w.title}" stopped answering accessibility${prev ? ` after step ${ran} ${JSON.stringify(unrecorded(prev))}` : ''}: its app is busy or hung; wait and continue from step ${i}, or close it${ACTION_FROZE}` }
function titles(ws: Win[]) { return ws.filter((x) => x.title && !isShell(x)).map((x) => x.title) }
function unlisted(w: Win) { return `"${w.title}" did not answer the window list in time, so where it is now is unknown and nothing was clicked` }
function unresponsive(app: string, w: Win) { return `app "${app}" is not answering accessibility: "${w.title}" (pid ${w.pid ?? 'unknown'}) is busy or hung; wait and retry, or close it; a launch would open a second instance${ACTION_FROZE}` }
function unanswered(title: string) { return `"${title}" answers no accessibility calls (a dialog opened by an accessibility action blocks its app, and a key would deadlock it): close it with {close: true}, then reopen it by its keyboard shortcut` }
function isAlert(o: string) { return /^- alert/.test(o) }
function isDialog(o: string) { return /^- (alert|dialog|file chooser)/.test(o) }
// AT-SPI can map a dialog before its children, so a first read holds its root alone
async function filled(w: Win, kept?: Kept) {
  let o = await look(w, {}, kept, Infinity)
  for (let i = 0; i < 20 && isDialog(o.text) && !o.text.trim().includes('\n'); i++) { await sleep(50); o = await look(w, {}, undefined, Infinity) }
  return o
}

function plus(a: desk.Usage = {}, b: desk.Usage = {}): desk.Usage {
  const out: desk.Usage = structuredClone(a)
  for (const [k, v] of Object.entries(b)) {
    const u = out[k] ??= { calls: 0, input_tokens: 0, output_tokens: 0, cached_tokens: 0 }
    u.calls += v.calls; u.input_tokens += v.input_tokens; u.output_tokens += v.output_tokens; u.cached_tokens += v.cached_tokens
  }
  return out
}

async function decide(state: unknown, q: Record<string, desk.Question>) {
  try { return await timed('jev', () => desk.decide(state, q)) } finally { T.jev_calls = (T.jev_calls ?? 0) + 1 }
}

async function vision(prompt: string, shot: Buffer, field: 'ok' | 'on'): Promise<Vision> {
  return timed('vision', async () => {
    const a = await desk.ask(`${prompt}\nAnswer with one JSON object and nothing else.`, [shot])
    const v = JSON.parse(a.slice(a.indexOf('{'), a.lastIndexOf('}') + 1)) as Vision
    if (typeof v[field] !== 'boolean') throw new Error(`the screen check answered no true or false for "${field}"`)
    return v
  })
}

async function checked(n: Node, verify = false): Promise<boolean | 'mixed' | 'unknown' | null> {
  return timed('state', async () => { try { const r = await desk.read(n.id); return r.states.includes('mixed') ? 'mixed' : r.states.includes('checked') || r.states.includes('pressed') || (verify && OS === 'linux' && !ANDROID && r.role === 'menuitem' && !r.states.includes('checkable') ? 'unknown' : false) } catch { return null } })
}
// a command-line word may extend the app name: gnome-terminal-server for gnome-terminal
function ownedBy(pid: number | null, app: string) {
  if (OS !== 'linux' || !pid) return false
  try { return readFileSync(`/proc/${pid}/cmdline`, 'utf8').toLowerCase().split(/[\0/\s]+/).some((x) => x.startsWith(app)) } catch { return false }
}
function bundles(pids: number[]) {
  const at = new Map<number | null, string>()
  if (!pids.length) return at
  try { for (const [, pid, path = ''] of execFileSync('ps', ['-ww', '-o', 'pid=', '-o', 'comm=', '-p', pids.join(',')], { encoding: 'utf8', timeout: 2000 }).matchAll(/^ *(\d+) (.*?\.app(?=\/)|.*)/gm)) at.set(Number(pid), path) } catch {}
  return at
}
function sameBundle(a: number, b: number) { const at = bundles([a, b]); return at.has(a) && at.get(a) === at.get(b) }
function running(app: string): number[] {
  if (OS !== 'linux') return []
  try { return readdirSync('/proc').filter((d) => /^\d+$/.test(d)).map(Number).filter((pid) => ownedBy(pid, app)) } catch { return [] }
}
// a launcher script such as localc (`soffice --calc "$@"`) stands for the desktop entries run with its arguments
function entryNames(app: string): string[] {
  if (OS !== 'linux') return []
  try {
    const path = (process.env.PATH ?? '').split(':').map((d) => `${d}/${app}`).find((p) => existsSync(p))
    if (!path || statSync(path).size > 2048) return []
    const body = readFileSync(path, 'utf8')
    const args = body.startsWith('#!') ? (body.trim().split('\n').at(-1) ?? '').split(/\s+/).slice(1).filter((a) => !a.startsWith('"$')).join(' ') : ''
    if (!args) return []
    const dir = '/usr/share/applications'
    return readdirSync(dir).filter((f) => f.endsWith('.desktop')).flatMap((f) => {
      const d = readFileSync(`${dir}/${f}`, 'utf8')
      const exec = /^Exec=(.*)$/m.exec(d)?.[1]?.split(/\s+/).slice(1).filter((a) => !a.startsWith('%')).join(' ')
      const name = /^Name=(.*)$/m.exec(d)?.[1]
      return name && exec === args ? [norm(name)] : []
    })
  } catch { return [] }
}
function gdbus(dest: string, path: string, method: string, ...args: string[]) {
  return execFileSync('gdbus', ['call', '--session', '--dest', dest, '--object-path', path, '--method', method, ...args], { encoding: 'utf8', timeout: 2000 })
}
// a GtkApplication menu toggle: its label maps to an action in org.gtk.Menus, whose state org.gtk.Actions reports
function gtkToggle(pid: number | null, label: string): boolean | null {
  if (OS !== 'linux' || pid === null) return null
  const t0 = Date.now()
  try {
    const comm = readFileSync(`/proc/${pid}/comm`, 'utf8').trim().toLowerCase()
    busNames ??= [...gdbus('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus.ListNames').matchAll(/'([\w.-]+)'/g)].map((x) => x[1] ?? '')
    for (const bus of busNames.filter((n) => n.toLowerCase().split('.').at(-1) === comm)) {
      const root = `/${bus.replace(/\./g, '/')}`
      const listing = gdbus(bus, `${root}/menus/menubar`, 'org.gtk.Menus.Start', `[${[...Array(64).keys()].join(',')}]`)
      const actions = [...listing.matchAll(/\{[^{}]*\}/g)].map((x) => x[0]).filter((d) => norm(/'label': <'((?:[^'\\]|\\.)*)'>/.exec(d)?.[1] ?? '') === norm(label))
        .map((d) => /'action': <'([^']+)'>/.exec(d)?.[1]).filter((a): a is string => !!a)
      if (new Set(actions).size !== 1) continue
      const [scope, ...rest] = (actions[0] ?? '').split('.'); const action = rest.join('.')
      const paths = scope === 'app' ? [root] : [...gdbus(bus, `${root}/window`, 'org.freedesktop.DBus.Introspectable.Introspect').matchAll(/<node name="(\d+)"/g)].map((x) => `${root}/window/${x[1]}`)
      const states = new Set(paths.map((p) => /\[<(true|false)>\]/.exec(gdbus(bus, p, 'org.gtk.Actions.Describe', action))?.[1]))
      if (states.size === 1 && !states.has(undefined)) return states.has('true')
    }
    return null
  } catch { return null } finally { tick('state', t0) }
}

async function windowFor(want: string | undefined, ms = 3000, saw?: string, kept?: Kept, to?: Win): Promise<Win> {
  const t0 = Date.now()
  if (!want) {
    const ws = picked = await current(); let w = frontOf(ws)
    if (BG && !w) { tick('wait', t0); throw new Surprise('background gui_plan has no target window: start the plan with an app step, or name the window with a wait step') }
    const [plan, ...twins] = !w && lastSeen ? ws.filter((x) => x.title === lastSeen) : []
    if (plan && !twins.length) { w = plan; await desk.focus(w.title, w.pid, twinId(w, ws)) }
    // an untitled focused window that is no alert (a completion popup) leaves the step in the window the plan was in
    if (w && !w.title.trim() && lastSeen && (kept?.id === w.id || !isAlert(await outline(w)))) { const pid = w.pid; const under = ws.find((x) => x.title === lastSeen && x.pid === pid); if (under && alertIn(w, under)) throw new Surprise(alertText(w, under)); w = under ?? w }
    tick('wait', t0); if (!w) throw new Surprise(NO_FRONT, {}, true); return w
  }
  const end = Date.now() + ms; let asked: string | null = null; let many = 0; let again = false
  for (;;) {
    const ws = picked = await desk.windows(); const w = frontOf(ws); const open = to?.pid != null && ws.some((x) => x.pid === to.pid)
    const alive = !!to && ws.some((x) => x.id === to.id && x.pid === to.pid)
    if (w && (w.id === to?.id || (!alive && awaited(w.title, want, saw) && (!open || w.pid === to.pid)))) return found(w, t0)
    if (Date.now() > missBy && !ws.some((x) => awaited(x.title, want, saw))) { tick('wait', t0); throw new Surprise(`no window "${want}" is open, and no earlier step of this call opens one; nothing was sent`, await seen()) }
    if (BG) {
      const t = target
      const hits = ws.filter((x) => awaited(x.title, want, saw) && (!ifShown || !t || ours(x, ws))); const own = hits.filter((x) => x.pid === t?.pid)
      const pool = own.length || (t && Date.now() - t0 <= 150) ? own : hits; const exact = pool.filter((x) => norm(x.title) === norm(want))
      const [bg, other] = exact.length ? exact : pool; many = exact.length || pool.length
      if (bg && !other) { follow(bg, ws); return found(bg, t0) }
    } else if ((!w || known.has(w.title)) && Date.now() - t0 > 150) {
      const hits = ws.filter((x) => (x.id === to?.id || (!alive && norm(x.title).includes(norm(want)))) && (!!w || x.role !== 'alert') && (!open || x.pid === to.pid))
      const [bg, other] = hits; many = hits.length
      if (bg && !other && w && alertIn(w, bg)) return found(bg, t0)
      if (bg && !other && !again) {
        await desk.focus(bg.title, bg.pid, ANDROID ? bg.id : twinId(bg, ws))
        if (!to) return found(bg, t0)
        again = true
      }
    }
    if (w && !known.has(w.title) && !prior.has(w.id) && w.title !== asked && Date.now() - t0 > 250) {
      asked = w.title
      const o = await outline(w)
      if (blocked(o)) { tick('wait', t0); throw new Surprise(unanswered(w.title), await seen()) }
      if (isAlert(o)) { tick('wait', t0); throw new Surprise(`alert "${w.title}" opened instead of "${want}"`, await seen()) }
      const d = await decide({ window_title: w.title, contents: o.slice(0, 800) }, { is: desk.yes(`The plan expects the "${want}" window in front next. Is this window that one, and not a confirmation, error or other unexpected dialog?`) })
      if (prob(d.is) >= 0.7) return found(w, t0)
      if (prob(d.is) < 0.3) { tick('wait', t0); throw new Surprise(`window "${w.title}" opened instead of "${want}"`, await seen()) }
    }
    if (Date.now() > end) { tick('wait', t0); throw new Surprise(to ? `"${want}" was raised and did not come to the front within ${ms / 1000} s` : many > 1 ? `${many} windows match "${want}", and the step never guesses which one: name the window more exactly` : `expected window "${want}" did not appear`, await seen()) }
    await sleep(30)
  }
}
async function inputWindow(s: Step, rec: Rec, list: () => Promise<Win[]>): Promise<{ w: Win | null; ws: Win[] }> {
  await refocused()
  if (!s.window) { const ws = await list(); const w = frontOf(ws); if (!w) return { w, ws }; behindAlert(w, ws); return pastModal(w, ws, false) }
  const want = s.window; const t0 = Date.now(); const to = await windowFor(want, 3000, s.seen)
  if (to.title.trim()) lastSeen = to.title
  stepWs = { ws: picked, at: t0 }
  let ws = await list()
  const named = (f: Win) => f.id === to.id || (f.pid === to.pid && awaited(f.title, want, s.seen))
  const fits = (f: Win) => named(f) || (f.pid === to.pid && !f.title.trim())
  const inFront = async () => {
    if (!BG) ws = await until((x) => { const f = frontOf(x); return !!f && fits(f) }, FOCUS_MOVE, ws)
    const f = BG ? to : frontOf(ws); return { f, w: f && named(f) ? f : to }
  }
  let { f, w } = await inFront()
  behindAlert(w, ws); const past = await pastModal(w, ws, true)
  if (past.ws !== ws) { ws = past.ws; ({ f, w } = await inFront()) }
  if (!f) throw new Surprise(`no window is in front after "${to.title}", the window this step names, was brought there; nothing was sent`, await seen())
  if (f.id !== to.id && (!fits(f) || (f.title.trim() ? isAlert : isDialog)(await outline(f)))) throw new Surprise(`"${f.title || f.app || f.role}" is in front of "${to.title}", the window this step names; nothing was sent`, await seen())
  rec.seen = w.title; if (w.title.trim()) lastSeen = w.title
  return { w: ws.find((x) => x.id === w.id && x.pid === w.pid) ?? w, ws }
}
function behindAlert(w: Win, ws: Win[]) {
  for (const x of ws) if (alertIn(x, w)) throw new Surprise(alertText(x, w))
  if (aimed && atStart.has(w.id) && lone(w)) throw new Surprise(alertText(w, lastSeen ? ws.find((x) => x.title === lastSeen && x.pid === w.pid) : undefined))
}
function alertText(w: Win, under?: Win) { return `an untitled dialog of "${w.app ?? under?.title ?? 'its app'}" ${under ? `is in front of "${under.title}" and ` : ''}takes all of its app's input until it closes, and a plan never presses a button of such a dialog: ${ALERT_WAYS}; nothing was sent` }
function lone(w: Win) { return OS === 'darwin' && w.role === 'dialog' && !w.title.trim() && w.owner === undefined }
function alertIn(w: Win, under: Win) { return lone(w) && w.pid === under.pid && w.id !== under.id }
function awaited(title: string, want: string, saw?: string) { return norm(title).includes(norm(want)) || (!!saw && title === saw) }
async function listedSoon(want: string, ms: number, saw?: string) {
  const hit = (ws: Win[]) => {
    if (!BG || !target) return ws.some((x) => (stepPid === null || x.pid === stepPid) && awaited(x.title, want, saw))
    targetIn(ws)
    return ws.some((x) => awaited(x.title, want, saw) && ours(x, ws))
  }
  const k = stepWs
  return hit(await until(hit, ms, k && Date.now() - k.at < LIST_REUSE ? k.ws : undefined))
}
function found(w: Win, t0: number): Win { known.add(w.title); tick('wait', t0); return w }

function named(nodes: Node[], i: number) { for (const [, a] of up(nodes, nodes[i]?.parent ?? -1)) if (a.name) return a.name; return '' }
function sibling(nodes: Node[], i: number) { return nodes.slice(Math.max(0, i - 2), i + 3).filter((x) => x.role === 'text' && x.parent === nodes[i]?.parent && x.name).map((x) => x.name)[0] }
function fingerprint(nodes: Node[], h: { n: Node; i: number }): Fp {
  const fp: Fp = { role: h.n.role, name: h.n.name, parent: named(nodes, h.i), nth: 0 }
  const label = sibling(nodes, h.i); if (label) fp.label = label
  const same = matches(nodes, fp); fp.nth = same.findIndex((x) => x.i === h.i)
  if (same.length > 1) fp.of = same.length
  return fp
}
function matches(nodes: Node[], fp: Fp, within?: number) {
  return candidates(nodes, fp.role, within).filter(({ n, i }) => n.name === fp.name && named(nodes, i) === fp.parent && (sibling(nodes, i) ?? '') === (fp.label ?? ''))
}
function byFp(nodes: Node[], fp: Fp | undefined, within?: number): Hit | null {
  if (!fp) return null
  const same = matches(nodes, fp, within)
  const hit = same.length === (fp.of ?? 1) ? same[fp.nth] : undefined
  return hit ? { ...hit, how: 'fp' } : null
}

function candidates(nodes: Node[], role?: string, within?: number) {
  const inside = (i: number) => { if (within === undefined) return true; for (const [p] of up(nodes, nodes[i]?.parent ?? -1)) if (p === within) return true; return false }
  const item = (n: Node) => ITEMS.has(n.role) && LISTS.has(nodes[n.parent]?.role ?? '')
  const roles = role ? new Set(role.split('|')) : null
  return nodes.map((n, i) => ({ n, i })).filter(({ n, i }) => (roles ? roles.has(n.role) : ACTIVE.has(n.role) || item(n)) && inside(i))
}

async function resolve(nodes: Node[], target: string, role?: string, within?: number, bar = 0.5, fp?: Fp, ask = true, w?: Win): Promise<Hit | null> {
  const t0 = Date.now()
  const pinned = byFp(nodes, fp, within)
  if (pinned) { tick('ax', t0); return pinned }
  const placed = nodes.some((n) => !!n.bounds)
  const once = new Set<string>()
  const pool = candidates(nodes, role, within).filter(({ n }) => !once.has(n.id) && once.add(n.id))
  const want = norm(target)
  const covers = (n: Node) => {
    const nm = norm(n.name); if (!nm) return false
    const a = nm.split(' '), b = want.split(' ')
    return (` ${nm} `.includes(` ${want} `) && b.length * 2 >= a.length) || (a.length >= 2 && ` ${want} `.includes(` ${nm} `))
  }
  const said = role || /\b(radio|spin|option|check) button\b/.test(want) ? undefined : Object.entries(SAID).find(([w]) => want.split(' ').includes(w))?.[1]
  const core = want.split(' ').filter((w) => !FILLER.has(w)).join(' ')
  const exact = (n: Node) => norm(n.name) === want || (!!core && norm(n.name) === core)
  const inside = (n: Node, i: number) => { for (const [p] of up(nodes, n.parent)) if (p === i) return true; return false }
  for (const f of [exact, (n: Node) => covers(n) && (!said || said.includes(n.role))]) {
    const all = pool.filter(({ n }) => f(n)); const drawn = all.filter(({ n }) => n.shown && (!!n.bounds || !placed))
    const some = drawn.length ? drawn : all.filter(({ n }) => n.role.startsWith('menu'))
    const hit = some.filter(({ n, i }) => !some.some((o) => o.i !== i && norm(o.n.name) === norm(n.name) && inside(o.n, i)))
    const [one, two] = hit
    if (one && !two) { tick('ax', t0); return { ...one, how: 'ax' } }
  }
  const shown = pool.filter(({ n }) => n.shown)
  tick('ax', t0)
  if (!shown.length || !ask) return null
  const words = want.split(' ')
  const ranked = shown.map((c) => { const all = norm(`${c.n.role} ${c.n.name} ${c.n.value}`); return { c, s: words.filter((x) => all.includes(x)).length } }).sort((a, b) => b.s - a.s).slice(0, 40)
  const label = (c: { n: Node; i: number }) => {
    const sib = sibling(nodes, c.i); const par = nodes[c.n.parent]?.name ?? ''
    return `${c.n.role} "${c.n.name}"${c.n.value ? ` value "${c.n.value}"` : ''}${sib ? ` labelled "${sib}"` : ''}${c.n.shortcut ? ` shortcut ${c.n.shortcut}` : ''}${par ? ` in "${par}"` : ''}`
  }
  const opts: Record<string, string> = { none: 'none of these elements' }
  for (const { c } of ranked) opts[`r${c.n.ref}`] = label(c)
  const { d, viewed } = await pick(target, ranked.map(({ c }) => c.n), opts, w)
  const probs = Object.entries(d.pick?.probabilities ?? {}).sort((a, b) => b[1] - a[1])
  const [top, p1] = probs[0] ?? ['none', 0]; const p2 = probs[1]?.[1] ?? 0
  const hit = ranked.find(({ c }) => `r${c.n.ref}` === top)
  if (!hit || p1 < bar) return null
  const own = terms(`${hit.c.n.name} ${hit.c.n.value} ${sibling(nodes, hit.c.i) ?? ''}`)
  if (!viewed && (!terms(target).some((w) => own.includes(w)) || (hit.c.n.role === 'tab' && !want.split(' ').includes('tab')))) return null
  if (said && !said.includes(hit.c.n.role)) return null
  if (p1 - p2 < PICK_MARGIN) {
    const near = probs.slice(0, 3).map(([k, p]) => `${k === 'none' ? 'none' : opts[k]} ${p.toFixed(2)}`).join('; ')
    throw new Surprise(`ambiguous target "${target}": ${near}; name the element more exactly`, await seen())
  }
  return { ...hit.c, how: `${viewed ? 'jev-image' : 'jev'}(${p1.toFixed(2)})`, p: p1, margin: p1 - p2 }
}

// LibreOffice repeats its menu bar, so a repeated bar entry resolves in the first one
function barMenu(nodes: Node[], name: string): Hit | null {
  const tops = nodes.map((n, i) => ({ n, i })).filter(({ n }) => n.role === 'menu' && norm(n.name) === norm(name) && nodes[n.parent]?.role === 'menubar')
  const [first, second] = tops
  return first && second ? { ...first, how: 'ax' } : null
}

// the screenshot tells apart same-named elements by position
async function pick(target: string, pool: Node[], opts: Record<string, string>, w?: Win) {
  const t0 = Date.now()
  try {
    if (BG) throw new Error(NO_PIXELS)
    const { png, area, of } = await windowView(w) ?? await screenView()
    const [ox, oy] = [area.left ?? 0, area.top ?? 0]
    const at = (n: Node) => n.bounds ? ` at (${((n.bounds[0] + n.bounds[2] / 2 - ox) / area.width).toFixed(2)}, ${((n.bounds[1] + n.bounds[3] / 2 - oy) / area.height).toFixed(2)})` : ''
    const placed: Record<string, string> = { none: opts.none ?? '' }
    for (const n of pool) placed[`r${n.ref}`] = `${opts[`r${n.ref}`]}${at(n)}`
    const image = of ? 'image of the window' : 'screenshot'
    const list = `Elements of the focused window, with their centres as fractions of the ${image}:\n${pool.map((n) => placed[`r${n.ref}`]).join('\n')}`
    const d = await desk.look([list, desk.image(png)], { pick: desk.choice(`Which element is "${target}"? Use the ${image} to tell apart elements with the same name.`, placed) })
    return { d, viewed: true }
  } catch (e: unknown) {
    if (spent(e)) throw e
    return { d: await desk.decide(pool.map((n) => opts[`r${n.ref}`]).join('\n'), { pick: desk.choice(`Which element is "${target}"?`, opts) }), viewed: false }
  } finally { tick('jev', t0); T.jev_calls = (T.jev_calls ?? 0) + 1 }
}

async function spot(r: Recorded | undefined, target: string, w: Win, rec: Rec, again = false, ws = picked): Promise<[number, number]> {
  const same = r?.text === target
  const roots = !!r?.root
  const missed: string[] = []
  let v: View | undefined
  const moved = async (): Promise<[number, number] | null> => {
    const of = v?.of ?? (ANDROID ? undefined : host(w, ws))
    if (!of?.bounds) return null
    const list = await desk.windows(); const get = (x: Win) => list.find((y) => y.id === x.id && y.pid === x.pid)
    const [now, fresh] = [get(of), get(w)]
    if (now?.stale || fresh?.stale) throw new Surprise(unlisted(w), await seen())
    if (now && fresh && isDeepStrictEqual(now.bounds, of.bounds)) return null
    if (!now || !fresh || again) throw new Surprise(`"${w.title}" moved, changed size or closed while its target was found in its shot, so nothing was clicked`, await seen())
    return spot(r, target, fresh, rec, true, list)
  }
  if (same && r.crop) {
    let t0 = Date.now()
    v = await windowView(w, ws) ?? await screenView()
    const { png, area } = v
    const screen = unpng(png), k = screen.w / area.width
    const m = match(screen, unpng(Buffer.from(r.crop, 'base64')), k, r.scale ?? 1)
    const [x, y] = [(area.left ?? 0) + m.x / k + (r.offset?.[0] ?? 0), (area.top ?? 0) + m.y / k + (r.offset?.[1] ?? 0)]
    tick('crop', t0); rec.p = +m.score.toFixed(2)
    t0 = Date.now(); const c = m.score >= MATCH_BAR ? await placed(x, y, w, roots) : null; tick('check', t0)
    if (c?.ok) { rec.how = 'crop'; return await moved() ?? [x, y] }
    missed.push(c ? `the recorded crop matched ${told(c)}` : `the recorded crop matched nothing (best ${rec.p})`)
  }
  try {
    const t0 = Date.now()
    v ??= await windowView(w, ws) ?? await screenView()
    const [x, y] = await desk.ground(v.png, `${target} in the "${w.title}" window`, v.area)
    tick('ground', t0)
    const g = await grounded(x, y, target, w, v, roots)
    rec.ground_hit = g.what.slice(0, 80); rec.checked = g.check; rec.p = g.p; rec.p_zoom = g.p_zoom; rec.p_full = g.p_full
    const c = g.ok ? await placed(x, y, w, roots) : g
    if (c.ok) { rec.how = 'ground'; return await moved() ?? [x, y] }
    const p = await moved(); if (p) return p
    missed.push(`grounding pointed at ${told(c)}`)
  } catch (e: unknown) {
    if (!r || spent(e) || e instanceof Surprise) throw e
    missed.push(`grounding failed: ${e instanceof Error ? e.message : String(e)}`)
  }
  const b = same && r.at && r.size ? (await desk.windows()).find((x) => x.id === w.id && x.pid === w.pid && !x.stale)?.bounds : undefined
  if (same && r.at && r.size && b && Math.abs(b[2] - r.size[0]) <= 2 && Math.abs(b[3] - r.size[1]) <= 2) {
    const [x, y] = [b[0] + r.at[0], b[1] + r.at[1]]
    const t0 = Date.now(); const c = await placed(x, y, w, roots); tick('check', t0)
    if (c.ok) { rec.how = 'point'; return [x, y] }
    missed.push(`the recorded point is on ${told(c)}`)
  }
  throw new (r ? Diverged : Surprise)(`no element matches "${target}"; ${missed.join('; ')}`, {}, true)
}

function pointer(s: Step) {
  return { ...(s.button && s.button !== 'left' ? { button: s.button } : {}), ...(s.count && s.count > 1 ? { count: s.count } : {}), ...(s.mods?.length ? { modifiers: s.mods } : {}) }
}

async function inWindow(w: Win, x: number, y: number, s: Step): Promise<[number, number, desk.Target]> {
  if (!BG) return [x, y, FG]
  const t = at(w); const own = MAC || (OS === 'win32' && !s.mods?.length && s.button !== 'middle')
  const v = own ? (await desk.windows()).find((v) => v.title === t.window && v.pid === t.pid) : undefined
  const to = v?.stale ? undefined : v
  if (!own || !to?.bounds) {
    if (!AUTO) throw new Surprise(!own ? (OS === 'win32' ? `a background click with modifiers or the middle button reaches "${w.title}" only on macOS` : `a background click with a button, count or modifiers does not reach "${w.title}" on this desktop`) : v?.stale ? unlisted(w) : v ? `"${w.title}" has no screen bounds, and a background click with a button, count or modifiers needs them to reach its window` : `"${w.title}" is no longer in the window list, so nothing was clicked`, await seen())
    await front(w); return [x, y, FG]
  }
  const k = (await desk.shot({ window: t.window, pid: t.pid ?? undefined })).readUInt32BE(16) / to.bounds[2]
  return [(x - to.bounds[0]) * k, (y - to.bounds[1]) * k, t]
}

function told(g: Pick<Grounding, 'what' | 'check' | 'why' | 'cover'>) {
  if (g.why) return `a point whose element could not be read: ${g.why}`
  return g.what ? `${g.what.slice(0, 80)}${g.cover !== undefined ? (g.cover ? `, under the window "${g.cover}"` : ', under another window') : REFUSED[g.check] ?? ''}` : 'no accessible element'
}

async function typingInto(want: Focus, w: Win | null) {
  for (const end = Date.now() + OPENING; ; await sleep(100)) {
    const miss = await focusMiss(want, w)
    if (miss === null) return
    if (!w || Date.now() > end) throw new Diverged(miss, await seen())
  }
}

function focusOf(nodes: desk.El[]) { return nodes.filter((n) => n.depth > 0 && n.states.includes('focused')).at(-1) }
async function focusMiss(want: Focus, w: Win | null): Promise<string | null> {
  const said = want.role ? `${want.role} "${want.name ?? ''}"${want.frame ? ` in a ${want.frame}` : ''}` : 'a password field'
  let nodes: desk.El[] = []
  try { if (w) nodes = (await snapOf(w)).nodes } catch {}
  const f = focusOf(nodes)
  if (!f || !w) return `the recording typed into ${said}, and no focused element can be read now, so the text could go anywhere`
  if ((want.role && (f.role !== want.role || norm(f.name) !== norm(want.name ?? ''))) || (want.frame && w.role !== want.frame)) return `the recording typed into ${said}, and the focus is on ${f.role} "${f.name}" in the ${w.role} "${w.title}" now`
  if (want.secure && !f.states.includes('protected')) return `the recording typed into a password field, and the focused ${f.role} "${f.name}" in the ${w.role} "${w.title}" is not one, so the text would show`
  if (want.id && (await desk.read(f.id, { web: true })).dom_id !== want.id) return `the recording typed into the element with DOM id "${want.id}", and the focused ${f.role} "${f.name}" in "${w.title}" has another`
  return null
}

async function openPage(app: string, url: string, rec: Rec) {
  const t0 = Date.now(); const name = norm(app)
  const { pid } = await desk.launch(app, [url])
  const byPid = OS === 'darwin' && pid != null
  const of = (x: Win) => (byPid && x.pid === pid) || [x.app, x.bundle].some((a) => !!a && (norm(a) === name || (!byPid && (norm(a).includes(name) || name.includes(norm(a))))))
  for (const end = Date.now() + PAGE_MS; ; await sleep(250)) {
    const ws = await desk.windows()
    for (const w of ws.filter(of).sort((a, b) => +b.active - +a.active)) {
      let at = ''; try { at = (await page(w)).url } catch {}
      if (!samePage(at, url)) continue
      tick('launch', t0); known.add(w.title); rec.window = lastSeen = w.title
      if (BG) { follow(w, ws); return }
      if (!w.active) await desk.focus(w.title, w.pid, twinId(w, ws))
      await windowFor(w.title); return
    }
    if (Date.now() > end) throw new Surprise(`${app} shows no window at ${url}`, await seen())
  }
}

async function onPage(want: Web, w: Win, tree?: Tree, read: Reads = {}): Promise<Tree> {
  let p = await page(w, tree, read)
  for (const end = Date.now() + ON_PAGE_MS; !samePage(p.url, want.url) && Date.now() < end; await sleep(200)) p = await page(w, undefined, read)
  if (!samePage(p.url, want.url)) throw new Diverged(`the recording acted on ${want.url}, and the plan's window shows ${p.url || 'no address'} now`, await seen())
  return p.tree
}

// the daemon turns the web tree off again when the plan ends
async function page(w: Win, initial?: Tree, read: Reads = {}): Promise<{ tree: Tree; url: string }> {
  let tree = initial ?? await readTree(w, read)
  let doc = tree.nodes.find((n) => n.role === 'document')
  if (!doc && w.pid !== null && !asked.has(w.pid)) {
    asked.add(w.pid)
    const r = await desk.web(w.pid, true).catch(() => null)
    for (const end = Date.now() + WEB_TREE_MS; r && !doc && Date.now() < end; await sleep(200)) { tree = await readTree(w, read); doc = tree.nodes.find((n) => n.role === 'document') }
  }
  return { tree, url: doc ? (await desk.read(doc.id, { web: true })).url ?? '' : '' }
}

function samePage(a: string, b: string) {
  const at = (u: string) => { try { const x = new URL(u); return `${x.origin}${x.pathname}`.replace(/\/+$/, '') } catch { return u.replace(/[?#].*$/, '').replace(/\/+$/, '') } }
  return !!a && at(a) === at(b)
}

async function byDom(nodes: Node[], id: string, hit: Hit | null, target: string, role?: string): Promise<Hit | null> {
  const idOf = async (n: Node) => (await desk.read(n.id, { web: true }).catch(() => null))?.dom_id
  if (hit && await idOf(hit.n) === id) return hit
  const roles = role ? new Set(role.split('|')) : ACTIVE
  const all = nodes.map((n, i) => ({ n, i })).filter(({ n }) => n.id !== hit?.n.id && roles.has(n.role))
  const t = norm(target)
  const named = all.filter(({ n }) => norm(n.name) === t)
  const pool = [...named, ...all.filter(({ n }) => norm(n.name) !== t).slice(0, DOM_READS)]
  if (pool[0] && await idOf(pool[0].n) === id) return { ...pool[0], how: 'dom' }
  for (let k = 1; k < pool.length; k += READS_AT_ONCE) {
    const part = pool.slice(k, k + READS_AT_ONCE)
    const c = part[(await Promise.all(part.map((x) => idOf(x.n)))).indexOf(id)]
    if (c) return { ...c, how: 'dom' }
  }
  return hit
}

async function landed(want: string, ms: number, before: Win[]): Promise<boolean> {
  const t0 = Date.now()
  const opened = (ws: Win[]) => {
    const named = BG ? ws.filter((x) => x.pid === target?.pid && x.role === 'window' && x.owner === undefined && awaited(x.title, want) && !before.some((y) => y.id === x.id && y.title === x.title)) : []
    const exact = named.filter((x) => norm(x.title) === norm(want))
    const [one, other] = exact.length ? exact : named
    return other ? undefined : one
  }
  const ws = await until((ws) => { const f = frontOf(ws); return !!f && awaited(f.title, want) || !!opened(ws) }, ms)
  let f = frontOf(ws)
  const fresh = f && awaited(f.title, want) ? undefined : opened(ws)
  if (fresh) { follow(fresh, ws); f = fresh }
  tick('wait', t0)
  if (!f || !awaited(f.title, want)) throw new Diverged(`after this step the recording saw "${want}" in front, and the replay did not: ${f ? `"${f.title}"` : 'no window'} is in front`, await seen())
  known.add(f.title); lastSeen = f.title
  const w = f
  return !before.some((y) => y.id === w.id && y.title === w.title)
}

async function placed(x: number, y: number, w: Win, roots = false): Promise<Grounding & { found?: desk.El; path?: { id: string }[] }> {
  let under: Awaited<ReturnType<typeof desk.at>>
  try { under = await desk.at(x, y, w.title, w.pid) } catch (e: unknown) { return { what: '', ok: false, check: 'at-error', why: String(e).slice(0, 120) } }
  const what = under.found ? [under.found, ...(under.path ?? []).toReversed()].filter((n, i) => i === 0 || !!n.name).map((n) => n.name ? `${n.role} "${n.name}"` : n.role).join(' under ') : ''
  if (!under.found) return { what, ok: false, check: 'no-hit' }
  if (under.covered) return { what, ok: false, check: 'covered-hit', cover: under.covered.title }
  const path = under.path ?? []
  const inside = path.some((n) => n.id === w.id)
  const others = inside ? [] : path.filter((n) => WINDOW_ROLES.has(n.role)).map((n) => n.id)
  if (others.length) {
    const owned = new Set((await desk.windows()).filter((x) => x.owner === w.id).map((x) => x.id))
    if (!others.every((id) => owned.has(id))) return { what, ok: false, check: 'foreign-hit' }
  } else if (!inside) {
    if (w.pid === null || under.pid == null) return { what, ok: false, check: 'unknown-pid' }
    if (under.pid !== w.pid) return { what, ok: false, check: 'foreign-hit' }
  }
  if (!roots && (ROOT_ROLES.has(under.found.role) || under.found.id === w.id)) return { what, ok: false, check: 'root-hit' }
  return { what, ok: true, check: 'placed', found: under.found, path }
}

async function grounded(x: number, y: number, target: string, w: Win, v: View, roots = false): Promise<Grounding> {
  const t0 = Date.now()
  const { area, of } = v
  const [ox, oy] = [area.left ?? 0, area.top ?? 0]
  const k0 = v.png.readUInt32BE(16) / area.width
  const shoot = (r?: { x: number; y: number; w: number; h: number }) => of ? desk.shot({ window: of.title, pid: of.pid, ...(r && { x: Math.round(r.x * k0), y: Math.round(r.y * k0), w: Math.round(r.w * k0), h: Math.round(r.h * k0) }) }) : desk.shot(r)
  const shown = of ? 'window' : 'screen'
  const fit = (cw: number, ch: number): [number, number] => [Math.max(ox, Math.min(ox + area.width - cw, Math.round(x - cw / 2))), Math.max(oy, Math.min(oy + area.height - ch, Math.round(y - ch / 2)))]
  const yes = async (state: unknown[], question: string) => +prob((await desk.look(state, { on: desk.yes(question) })).on).toFixed(2)
  const peek = async (png: Buffer, at: number[]) => {
    const [px, py] = at.map(Math.round)
    return yes([`A ${png.readUInt32BE(16)}x${png.readUInt32BE(20)} crop of the ${shown}. A click is about to land on its pixel (${px}, ${py}).`, desk.image(png)], `Is the pixel at (${px}, ${py}) of the image on ${target}?`)
  }
  const [cw, ch] = [Math.min(CROP.w, area.width), Math.min(CROP.h, area.height)], [left, top] = fit(cw, ch)
  const shooting = shoot({ x: left - ox, y: top - oy, w: cw, h: ch }); shooting.catch(() => {})
  let what = ''
  try {
    const { found, ...hit } = await placed(x, y, w, roots)
    what = hit.what
    if (!hit.ok || !found) return hit
    const shot = await shooting
    const k = shot.readUInt32BE(16) / cw
    const p = await peek(shot, [(x - left) * k, (y - top) * k])
    const out: Grounding = { what, ok: p >= CROP_BAR, check: 'jev-image', p }
    if (out.ok) return out
    const b = found.bounds ?? (found.id ? (await desk.read(found.id).catch(() => null))?.bounds : undefined)
    const el = b && b[2] > 0 && b[3] > 0 ? b : null
    const screen = unpng(await shoot()), s = screen.w / area.width
    const crop = async (cw: number, ch: number, k: number) => {
      const [left, top] = fit(cw, ch)
      return peek(cut(screen, Math.round((left - ox) * s), Math.round((top - oy) * s), Math.round(cw * s), Math.round(ch * s), k), [(x - left) * s * k, (y - top) * s * k])
    }
    if (!el || el[2] * el[3] < SMALL) {
      const rw = Math.min(area.width, el ? Math.min(384, Math.max(96, Math.round(1.5 * el[2]), Math.round(5 * el[3] * 4 / 3))) : 192)
      const rh = Math.min(area.height, el ? Math.round(rw * 3 / 4) : 144)
      out.check += '+zoom'; out.p_zoom = await crop(rw, rh, Math.max(1, Math.ceil(Math.max(384 / (rw * s), 288 / (rh * s))))).catch(unspent)
      out.ok = (out.p_zoom ?? 0) >= ZOOM_BAR
    }
    if (!out.ok && desk.setting('DESK_FULL_CHECK') !== 'off') {
      const [px, py] = [Math.round((x - ox) * s), Math.round((y - oy) * s)]
      const full = async () => yes([`The ${shown}, ${screen.w}x${screen.h}. A red ring with four ticks marks the spot a click is about to land on, centred at pixel (${px}, ${py}).`, desk.image(ring(screen, px, py, Math.round(RING * s)))], `Is the spot marked by the red ring on ${target}?`)
      out.check += '+full'; out.p_full = await full().catch(unspent)
      out.ok = (out.p_full ?? 0) >= FULL_BAR
    }
    return out
  } catch (e: unknown) {
    if (spent(e)) throw e
    const p = prob((await decide({ element_under_point: what, window_title: w.title }, { is: desk.yes(`Is this element "${target}"?`) })).is)
    return { what, ok: p >= 0.7, check: `jev (${(e instanceof Error ? e.message : String(e)).slice(0, 80)})`, p: +p.toFixed(2) }
  } finally { tick('check', t0) }
}

function unsettled(r: { how?: string; unverified?: string }) { if (BG || (OS === 'darwin' && (!AUTO || r.how === 'action'))) unheard ??= r.unverified }

async function act(n: Node) {
  return timed('act', async () => {
    const r = await desk.press(n.id); pressedId = n.id
    if (!r.ok) throw new Surprise(`"${n.name}" took no ${r.how}`, await seen())
    unsettled(r)
    noop ||= nooped(r)
    if (OS === 'linux' && (r.how === 'action' || r.how === 'select')) actioned = true
    return r.how
  })
}

// a menu entry with a shortcut takes the shortcut, since an AT-SPI action can open a modal dialog that deadlocks the app on the first key
async function choose(nodes: Node[], n: Node, rec: { via?: string }, open: boolean, w: Win) {
  const mods = n.shortcut.split('+').slice(0, -1)
  if (OS !== 'darwin' && n.shortcut && (mods.some((x) => x !== 'shift') || /^f\d+$/.test(n.shortcut)) && await timed('act', async () => {
    const ms = open ? menus(nodes, n.parent) : []
    if (OS === 'win32' ? open : ms.length) await shutMenus(w, OS === 'win32' ? winMenus(nodes) : [n, ...ms.slice(0, -1)].filter((m) => m.shown).length)
    try { const k = await desk.key(n.shortcut, at(w)); if (BG && k.unverified) unheard ??= k.unverified; noop ||= nooped(k); rec.via = 'shortcut'; return true } catch (e: unknown) { if (e instanceof Error && (MAY_HAVE_RUN.some((x) => e.message.includes(x)) || e.message.startsWith('declined by the user'))) throw e; return false }
  })) return
  rec.via = await act(n)
}

async function settle(before: string | undefined) {
  const t0 = Date.now()
  const ws = await until((ws) => frontOf(ws)?.title !== before, SETTLE)
  if (frontOf(ws)) settleWs = { ws, at: Date.now(), calls: desk.calls.n }
  tick('settle', t0); return ws
}

function inert(nodes: Node[], n: Node, el: desk.El | undefined) {
  return !BEHIND && INERT_ROLES.has(n.role) && !el?.states.includes('expanded') && ![...up(nodes, n.parent)].some(([, a]) => a.role === 'document')
}

async function refocused() {
  const a = acted; acted = null
  if (!a) return
  const t0 = Date.now()
  while (Date.now() - a.at < FOCUS_MOVE && (await desk.read(a.id).catch(() => null))?.states.includes('focused')) await sleep(20)
  tick('settle', t0)
}

async function ready(w: Win) {
  const t0 = Date.now()
  for (;;) {
    let nodes: Node[]; try { nodes = parse(await snapOf(w)) } catch { break }
    if (!nodes.filter((n) => n.depth === 1 && n.role === 'button' && n.shown).at(-1)?.disabled || Date.now() - t0 >= 400) break
    await sleep(20)
  }
  tick('ready', t0)
}

// the first Return may only close the completion popup
async function submit(w: Win, chooser = false) {
  if (chooser) await ready(w)
  const t0 = Date.now()
  const [title, pid] = [w.title, w.pid]
  let ws = await desk.windows()
  for (let i = 0; i < 3 && titledIn(ws, title, pid); i++) {
    if (i && frontOf(ws)?.id !== w.id) break
    await desk.key('Return', at(w))
    ws = await until((ws) => !titledIn(ws, title, pid), 600)
  }
  tick('submit', t0)
  if (titledIn(ws, title, pid) && frontOf(ws)?.title === title) throw new Surprise(`"${title}" is still open after Return`, await seen())
}

async function unsure(title: string, c: { unverified?: string }) {
  if (ANDROID && c.unverified) throw new Surprise(`"${title}" may still be open after its close: ${c.unverified}`, await seen())
}
async function closed(title: string, pid: number | null, id?: string) {
  const t0 = Date.now()
  const landed = (ws: Win[]) => { const f = frontOf(ws); return !!f && f.title !== title && f.pid !== null }
  const gone = await until((ws) => !titledIn(ws, title, pid, id), 1000)
  const ws = await until((ws) => titledIn(ws, title, pid, id) || landed(ws), 500, gone)
  tick('settle', t0); return !titledIn(ws, title, pid, id)
}

function shownFields(nodes: Node[], fp: Pick<Fp, 'role' | 'name' | 'label'>) {
  return candidates(nodes, fp.role).filter(({ n, i }) => n.name === fp.name && (sibling(nodes, i) ?? '') === (fp.label ?? '') && n.shown)
}
async function typedInto(w: Win, text: string): Promise<{ fp?: Fp; kept?: Kept }> {
  const t0 = Date.now(); const squash = (v: string) => v.replace(/\s+/g, '')
  try {
    const snap = await snapOf(w); const nodes = parse(snap)
    const kept: Kept = { id: w.id, snap, nodes }
    const hit = candidates(nodes, 'textbox|searchbox').find(({ n }) => n.shown && squash(n.value) === squash(text))
    if (!hit) return { kept }
    const fp: Fp = { role: hit.n.role, name: hit.n.name, parent: '', nth: 0 }
    const label = sibling(nodes, hit.i); if (label) fp.label = label
    fp.nth = shownFields(nodes, fp).findIndex((x) => x.i === hit.i)
    return { fp, kept }
  } catch { return {} } finally { tick('blank', t0) }
}
async function texts(w: Win): Promise<Map<string, Text> | null> { return readTexts(w).catch(() => null) }
async function readTexts(w: Win): Promise<Map<string, Text>> {
  const slot = pool(READS_AT_ONCE)
  const snap = await snapOf(w); const nodes = parse(snap); const textual = (n: Node) => n.role === 'document' || n.role === 'terminal' || FIELD_ROLES.has(n.role); const bare = !nodes.some(textual)
  const all = await Promise.all(nodes.map(async (n, i): Promise<[string, Text][]> => {
    const field = textual(n)
    if (n.value && !(field && n.value.length >= VALUE_CHARS)) return [[n.id, { value: n.value, field, secret: hidden(snap.nodes[i]) || undefined }]]
    if (!field && !(bare && n.role === 'text' && n.focused)) return []
    const r = await slot(() => desk.read(n.id, { text: true, tail: true })).catch(() => null)
    return [[n.id, { value: r?.value, field, cut: r?.truncated, secret: hidden(snap.nodes[i]) || undefined }]]
  }))
  return new Map(all.flat())
}
async function hides(w: Win, read: Map<string, Text> | null) {
  try { return !!read && (await snapOf(w)).nodes.some((n) => hidden(n) && n.value === undefined && read.has(n.id) && read.get(n.id)?.value === undefined) } catch { return false }
}
function secretIn(t: Map<string, Text> | null) { for (const x of t?.values() ?? []) if (x.secret) return true; return false }
function hidden(n: desk.El | undefined) { return !!n?.states.includes('protected') && (n.states.includes('focused') || n.id === lastPress) }
function whole(t: Map<string, Text> | null) { return !!t && [...t.values()].every((x) => !x.cut) }
async function byLine(s: Step, text: string, w: Win, was: Map<string, Text> | null, rec: Rec) {
  const raw = text.split('\n'); const lines = raw.map((l) => l.replace(/\r$/, '')); const k = lines.findIndex(Boolean)
  if (k < 0) { heard(await desk.typeText(text, at(w)), rec, s, text); return undefined }
  let base = was
  const all = lines.length
  const sent = <T,>(p: Promise<T>, done: number, ret: boolean, from = done) => p.catch((e: unknown) => { throw cutShort(e, all, done, ret, from) })
  if (k > 0) { heard(await sent(desk.typeText('\n'.repeat(k), at(w)), 0, false), rec, s, '\n'.repeat(k)); base = await settled(w) }
  const first = await sent(desk.typeText(raw[k] ?? '', at(w)), k, k > 0); heard(first, rec, s)
  if (!first.terminal) {
    if (k + 1 < raw.length) {
      if (secure(s)) { const now = await settled(w); if (shows(base, now, raw[k] ?? '', true)) throw await echoed(w, raw[k] ?? '', now) }
      heard(await sent(desk.typeText(`\n${raw.slice(k + 1).join('\n')}`, at(w)), k + 1, false, k), rec, s, `\n${raw.slice(k + 1).join('\n')}`)
      if (secure(s) && shows(base, await settled(w), raw[k] ?? '', true)) throw late(w)
    }
    return undefined
  }
  const n = lines.length - (text.endsWith('\n') ? 1 : 0); let quiet = false
  for (const [i, line] of lines.entries()) {
    if (i < k) continue
    if (i > k) { heard(await sent(desk.key('Return', at(w)), i, false), rec, s); if (!line) continue; base = await settled(w) }
    const r = i > k ? await sent(desk.typeText(raw[i] ?? '', at(w)), i, true) : first
    if (i > k) heard(r, rec, s)
    if (!r.unverified) { if (secure(s)) throw await echoed(w, raw[i] ?? '', null); continue }
    const now = await texts(w); const shown = shows(base, now, line, true)
    if (!now && !r.unverified.includes(TERMINAL)) { quiet = true; continue }
    if (secure(s) && shown) throw await echoed(w, raw[i] ?? '', now)
    if (secure(s) && !unchanged(base, now)) throw new Surprise(changed(w, hush(r.unverified)), await seen())
    if (!shown && !unchanged(base, now)) throw new Surprise(`${typedText(s)} did not show in "${w.title}" after typing line ${i + 1} of ${n}${i > 1 ? `, after the ${i} lines before it and their Returns were sent` : i ? ', after the line before it and its Return were sent' : ''}: ${r.unverified}`, await seen())
    quiet ||= !shown
  }
  if (quiet && base && secure(s) && text.endsWith('\n')) {
    const after = await settled(w)
    if (shows(base, after, raw[k] ?? '', true)) throw late(w)
    if (moved(base, after)) return false
  }
  return quiet
}
function cutShort(e: unknown, n: number, done: number, ret: boolean, from: number) {
  const m = e instanceof Error ? e.message : String(e)
  const d = /^(\d+) of \d+ lines( and the Return after line \d+)? were typed, then (?:this stopped the rest: ([^]*)|([^]+, so the rest were not sent))$/.exec(m)
  const [i, r] = d ? [from + Number(d[1]), !!d[2]] : [done, ret]
  const then = d?.[4] ?? `${r ? `line ${i + 1}` : `the Return after line ${i}`} failed: ${d ? d[3] ?? '' : m}`
  return i ? new Error(`${i} of ${n} lines${r ? ` and the Return after line ${i}` : ''} were typed, then ${then}`) : e
}
async function settled(w: Win) {
  let away = false
  const read = () => readTexts(w).catch((e: unknown) => { away = String(e).includes(OFF_SPACE); return null })
  let a = await read()
  for (const end = Date.now() + BASE_SETTLE; !away && Date.now() < end;) { const b = await read(); if (unchanged(a, b)) return b; a = b }
  return a
}
function unchanged(before: Map<string, Text> | null, after: Map<string, Text> | null) {
  if (!before || !after || before.size !== after.size) return false
  const all = [...after]
  return all.some(([, t]) => t.field) && all.every(([id, t]) => t.value !== undefined && before.get(id)?.value === t.value)
}
function moved(before: Map<string, Text> | null, after: Map<string, Text> | null) {
  return !!before && !!after && [...after].some(([id, t]) => t.value !== undefined && before.get(id)?.value !== undefined && before.get(id)?.value !== t.value)
}
function masked(before: Map<string, Text> | null, after: Map<string, Text> | null, text: string) {
  const dots = (v: string | undefined) => v === undefined ? -1 : /^[•●*]*$/u.test(v) ? [...v].length : -1
  return !!before && !!after && [...after].some(([id, t]) => t.field && dots(t.value) > 0 && dots(t.value) - Math.max(dots(before.get(id)?.value ?? ''), 0) === [...text].length)
}
function shows(before: Map<string, Text> | null, after: Map<string, Text> | null, text: string, terminal = false) {
  const squash = (v: string) => terminal ? v.replace(/[\r\n]/g, '') : v.replace(/\s+/g, '').toLowerCase()
  const want = terminal ? squash(text).trimEnd() || squash(text) : squash(text)
  const count = (v: string | undefined) => want ? squash(v ?? '').split(want).length - 1 : 0
  return !!before && !!after && [...after].some(([id, t]) => count(t.value) > count(before.get(id)?.value))
}
async function holdsText(w: Win, fp: Fp) {
  const t0 = Date.now()
  try {
    const tree = await answered(w, {}, await readTree(w, {}))
    if (!tree) throw new Surprise(busy(w, t0), await seen())
    const same = shownFields(tree.nodes, fp); const hit = same.length === 1 ? same[0] : same[fp.nth]
    return !!hit && !!hit.n.value.trim()
  } catch (e: unknown) { if (e instanceof Surprise) throw e; return false } finally { tick('blank', t0) }
}

async function documents(w: Win) {
  return timed('verify', async () => {
    const ws = await desk.windows()
    const d = BG ? ownerOf(w, ws) : ws.find((x) => x.title !== w.title && x.pid === w.pid); if (!d) return null
    const ids = parse(await snapOf(d)).filter((n) => n.role === 'textbox').map((n) => n.id)
    return async () => (await Promise.all(ids.map(async (id) => { try { return (await desk.read(id, { text: true })).value ?? '' } catch { return '' } }))).join('\n')
  }).catch(() => null)
}
async function replaced(nodes: Node[], read: () => Promise<string>, before: string | undefined) {
  const t0 = Date.now(); let now = await read()
  for (let i = 0; i < 10 && now === before; i++) { await sleep(30); now = await read() }
  const f = nodes.find((n) => n.role === 'textbox'); let needle = ''
  try { needle = f ? (await desk.read(f.id)).value ?? '' : '' } catch {}
  tick('verify', t0)
  if (now === before && needle && now.includes(needle)) throw new Surprise(`Replace All replaced nothing: "${needle}" is still in the document`, await seen())
}

function holds(role: string, got: string, want: string) {
  if (norm(got) === norm(want)) return true
  const n = /^\s*(-?\d+(?:[.,]\d+)?)\s*[^\d.,]*$/.exec(got)?.[1]
  return (role === 'spinbutton' || role === 'slider') && !!n && !!want.trim() && Number(n.replace(',', '.')) === Number(want.trim().replace(',', '.'))
}

async function setState(s: Step, hit: Hit, rec: Rec, w: Win) {
  const on = s.on ?? true
  let was = await checked(hit.n)
  if (was === null) was = await cropState(hit.n, true, w)
  rec.was = was
  if (was === on) { rec.noop = true; return }
  let now = await flip(hit.n, on)
  if (now !== on && (was === 'mixed' || now === 'mixed')) now = await flip(hit.n, on)
  if (now === null) now = await cropState(hit.n, false, w)
  if (now !== on) throw new Surprise(`"${hit.n.name}" is still ${now === 'mixed' ? 'mixed' : now ? 'on' : 'off'}`, await seen())
  rec.confirmed = true
}

async function flip(n: Node, on: boolean, gtk?: () => boolean | null) {
  const read = async () => gtk ? gtk() : checked(n)
  await act(n)
  let now = await read()
  for (let i = 0; i < 5 && now !== on && (now !== null || gtk); i++) { await sleep(30); now = await read() }
  return now
}

async function shutMenus(w: Win, open: number) {
  for (let left = open; left > 0;) {
    await desk.key('Escape', at(w)); left--
    if (!left || OS !== 'linux') continue
    const end = Date.now() + SETTLE
    let now = openMenus(await menuTree(w, { menus: true }))
    while (now > left && Date.now() < end) { await sleep(20); now = openMenus(await menuTree(w, { menus: true })) }
    left = Math.min(left, now)
  }
}

async function menuToggle(w: Win, nodes: Node[], hit: Hit, on: boolean, rec: Rec, action = gtkToggle(w.pid, hit.n.name)) {
  const bar = OS === 'darwin' && [...up(nodes, hit.n.parent)].some(([, a]) => a.role === 'menubar')
  const own = menus(nodes, hit.n.parent); const top = own.at(-1)
  const count = (among: Node[]) => OS === 'darwin' ? 1 : Math.max(rec.opened ?? 0, OS === 'linux' ? openMenus(nodes, hit.n.shown ? nodes : among) : winMenus(nodes))
  const left = count(nodes.filter((q) => q === top || [...up(nodes, q.parent)].some(([, a]) => a === top)))
  if (action !== null || ((hit.n.role === 'menuitemcheckbox' || hit.n.role === 'menuitemradio') && !bar)) {
    const was = action ?? await checked(hit.n); rec.was = was; rec.state = action === null ? 'atspi' : 'gtk'
    if (was === on) { await shutMenus(w, left); rec.noop = true; unheard = undefined; return }
    if (was !== null) {
      const got = await flip(hit.n, on, action === null ? undefined : () => gtkToggle(w.pid, hit.n.name)); if (action === null) await settle(w.title)
      if (got === null || (got !== on && OS === 'darwin' && nodes[hit.n.parent]?.role !== 'combobox')) { rec.caveat = TOGGLE_UNREAD; return }
      if (got !== on) throw new Surprise(`menu toggle "${hit.n.name}" is still ${got === 'mixed' ? 'mixed' : got ? 'on' : 'off'}`, await seen())
      rec.confirmed = true; return
    }
  }
  const chain = menus(nodes, hit.n.parent).reverse()
  if (!chain.length) throw new Surprise(`"${hit.n.name}" is not inside a menu`, await seen())
  if (OS === 'darwin') {
    const path = [...chain.map((q) => q.name), hit.n.name]
    const locate = (ns: Node[], upto: number): Node | undefined => {
      let at = -1
      for (let k = 0; k <= upto; k++) {
        const want = norm(path[k] ?? '')
        at = ns.findIndex((x) => norm(x.name) === want && (k === 0 ? x.role === 'menu' && ns[x.parent]?.role === 'menubar' : [...up(ns, x.parent)].some(([a]) => a === at)))
        if (at < 0) return undefined
      }
      return ns[at]
    }
    let levels = 0
    const shut = async () => { for (; levels > 0; levels--) await desk.key('Escape', at(w)) }
    let cur = nodes
    const open = async () => {
      for (let k = 0; k < chain.length; k++) {
        const q = locate(cur, k); if (!q) throw new Surprise(`menu "${path[k]}" not found`, await seen())
        await act(q); levels++; await sleep(120)
      }
    }
    const read = async () => {
      try { await open() } catch (e: unknown) { if (!String(e).includes('is gone')) throw e; await shut(); cur = await menuTree(w, { menus: true }); await open() }
      await shut(); cur = await menuTree(w, { menus: true })
      const leaf = locate(cur, chain.length); if (!leaf) throw new Surprise(`menu entry "${hit.n.name}" not found`, await seen())
      return { leaf, on: leaf.checked }
    }
    const was = await read(); rec.was = was.on; rec.state = 'ax-validated'
    if (was.on === on) { rec.noop = true; return }
    await act(was.leaf); await settle(w.title)
    const now = await read()
    if (now.on !== on) throw new Surprise(`menu toggle "${hit.n.name}" is still ${now.on ? 'on' : 'off'}`, await seen())
    rec.confirmed = true; return
  }
  if (BG && (!AUTO || left)) { await shutMenus(w, left); throw new Surprise(`the state of "${hit.n.name}" needs a look at the screen: ${NO_PIXELS}`, await seen()) }
  if (BG) await front(w)
  for (const q of chain.slice(count(own))) { await act(q); await sleep(120) }
  const was = await cropState(hit.n); rec.was = was; rec.state = 'vision'
  if (was === on) { await shutMenus(w, Math.max(left, chain.length)); rec.noop = true; return }
  await act(hit.n); await settle(w.title); rec.caveat = TOGGLE_UNREAD
}

async function option(combo: Node, opts: Node[], value: string, target: string, rec: Rec) {
  const exact = opts.filter((n) => norm(n.name) === norm(value)); const near = opts.filter((n) => norm(n.name).includes(norm(value)))
  const o = exact.length === 1 ? exact[0] : near.length === 1 ? near[0] : null
  if (!o) throw new Surprise(`"${target}" has no option "${value}"; its options: ${opts.map((n) => `"${n.name}"`).join(', ')}`, await seen())
  rec.value = o.name
  if (norm(combo.name) === norm(o.name)) { rec.noop = true; return }
  await act(combo)
  const t0 = Date.now()
  for (let i = 0; i < 25 && !(await desk.read(o.id)).states.includes('showing'); i++) await sleep(20)
  tick('settle', t0); await act(o)
  let got = ''
  for (let i = 0; i < 10; i++) { got = (await desk.read(combo.id)).name; if (norm(got) === norm(o.name)) { rec.confirmed = true; return } await sleep(40) }
  throw new Surprise(`"${target}" reads "${got}" after set`, await seen())
}

async function cropState(n: Node, unsent = true, w?: Win) {
  if (BG && (!AUTO || !unsent)) throw new Surprise(`${unsent ? `the state of "${n.name}"` : `"${n.name}" was pressed, and its state after the press`} needs a look at the screen: ${NO_PIXELS}`, await seen())
  if (BG) await front(frontOf(await desk.windows()))
  const b = (await desk.read(n.id)).bounds ?? n.bounds
  if (!b) throw new Error(`"${n.name}" has no screen position`)
  if (b[2] <= 0 || b[3] <= 0) throw new Surprise(`the state of "${n.name}" cannot be read: it has no size on the screen`, await seen())
  const ws = w?.bounds ? await desk.windows() : []
  const fresh = ws.find((x) => x.id === w?.id && x.pid === w.pid)
  if (w?.bounds && !fresh) throw new Surprise(`"${w.title}" closed before the state of "${n.name}" was read`, await seen())
  const v = await windowView(fresh, ws)
  const area = v?.area ?? await desk.screen(); const [ox, oy] = [b[0] - (area.left ?? 0), b[1] - (area.top ?? 0)]
  if (!crosses([ox, oy, b[2], b[3]], [0, 0, area.width, area.height])) throw new Surprise(`the state of "${n.name}" cannot be read: it lies outside ${v ? 'the shot of its window' : 'the screen shot of the main display'}`, await seen())
  const [x, y] = [Math.max(0, ox - 40), Math.max(0, oy - 4)]
  const r = { x, y, w: Math.min(area.width, ox + b[2] + 40) - x, h: Math.min(area.height, oy + b[3] + 4) - y }
  const img = v && unpng(v.png); const k = img ? img.w / area.width : 1
  const shot = img ? cut(img, Math.round(r.x * k), Math.round(r.y * k), Math.round(r.w * k), Math.round(r.h * k), 1) : await desk.shot(r)
  return (await vision(`This is one control of a desktop app: "${n.name}". Is it switched on (a check mark, tick, filled box or pressed state)? {"on": true or false}`, shot, 'on')).on === true
}

async function run(s: Step, rec: Rec, kept?: Kept) {
  if (s.if_shown && s.window !== undefined) {
    await shortcutSettled()
    if (!await listedSoon(s.window, Math.min(s.timeout_ms ?? OPENING, deadline - Date.now()), s.seen)) { rec.skipped = true; return }
    if (BG && doubt) throw new Surprise(doubt, await seen())
  }
  if (s.app) {
    const ws = await listNow(); const before = new Set(ws.map((w) => w.id)); const pids = new Set(ws.map((w) => w.pid))
    let launched = false; let background = false
    const name = norm(s.title ?? s.app); const word = !s.title && /^[\w.-]+$/.test(s.app)
    const entries = word ? entryNames(s.app) : []
    const app = norm(s.app)
    const pkg = !s.title && ANDROID_PACKAGE.test(s.app)
    const titled = (w: Win) => pkg ? w.title === s.app || w.title.endsWith(` - ${s.app}`) : worded(w.title, name)
    const near = (w: Win) => [w.app, w.bundle].some((a) => !!a && worded(a, app))
    const named = (w: Win) => !s.title && near(w) && !theirs(w)
    const own = (w: Win) => titled(w) || (word && (ownedBy(w.pid, name) || entries.some((e) => worded(w.title, e))))
    const stuck = (w: Win) => own(w) || (!s.title && near(w))
    const rank = (w: Win) => { const of = [w.app, w.bundle].filter((a): a is string => !!a); return (of.some((a) => norm(a) === app) ? 0 : of.some((a) => worded(a, app)) ? 2 : 4) + (norm(w.title) === name ? 0 : 1) }
    let loose = false
    const bundled = new Map<number, boolean>()
    const nested = (pid: number, launched: number) => { const same = bundled.get(pid) ?? sameBundle(pid, launched); bundled.set(pid, same); return same }
    const theirs = (w: Win) => OS === 'darwin' && (!!w.app || !!w.bundle) && !(loose && !s.title) && rank(w) >= (loose ? 4 : 2) && !(started?.pid != null && w.pid !== null && (w.pid === started.pid || (rank(w) < 4 && nested(w.pid, started.pid))))
    const mine = (ws: Win[]) => s.title ? ws.filter((w) => titled(w) && !theirs(w)).sort((a, b) => rank(a) - rank(b)) : [...ws.filter(named).sort((a, b) => rank(a) - rank(b)), ...ws.filter((w) => own(w) && !theirs(w))]
    let started: Awaited<ReturnType<typeof desk.launch>> | undefined; let read = ws
    const opened = (ws: Win[]) => {
      const late = ws.filter((w) => w.title && !before.has(w.id)); const pid = started?.pid
      if (OS === 'darwin' && pid != null) return late.find((w) => w.pid === pid) ?? late.find((w) => !pids.has(w.pid) && near(w))
      return late.find((w) => !pids.has(w.pid) || (!!w.app && terms(w.app).some((x) => terms(app).includes(x))))
    }
    const has = async () => { const ws = read = await desk.windows(); return mine(ws)[0] ?? (s.title ? undefined : started?.running ? ws.find((w) => w.title === started?.title && w.pid === started?.pid) : launched ? opened(ws) : undefined) }
    const owned = mine(ws); let w = (BG ? owned.find((x) => !!x.title.trim()) : undefined) ?? owned[0] ?? (s.url ? ws.find((x) => x.stale && [x.app, x.bundle].some((a) => !!a && ` ${words(app)}`.endsWith(` ${words(a)}`))) : undefined)
    const hung = w ? (w.stale ? w : null) : ws.find((x) => x.stale && stuck(x) && !(s.title && rank(x) >= 4)) ?? await desk.unanswered().catch(() => null)
    if (hung && (hung === w || stuck(hung))) throw new Surprise(unresponsive(s.app, hung), { window: hung.title, windows: titles(ws) })
    if (s.url) { await openPage(s.app, s.url, rec); return }
    if (!w) {
      const kin = ws.filter((x) => near(x) && (!s.title || titled(x))).sort((a, b) => rank(a) - rank(b)); const at = bundles(kin.flatMap((x) => x.pid ?? []))
      w = kin.find((x) => norm(at.get(x.pid) ?? '').endsWith(`/${app}.app`))
    }
    let listed: Awaited<ReturnType<typeof desk.focus>> | null = null; let refused: unknown
    if (!w && word && !BG) for (const pid of running(name)) if ((listed = await desk.focus(s.app, pid).catch((e: unknown) => { if (!String(e).includes('no window "')) refused ??= e; return null }))) break
    if (listed) { known.add(listed.title); rec.window = lastSeen = listed.title; return }
    if (refused) throw refused
    if (!w) {
      const t0 = Date.now(); launched = true
      started = await desk.launch(s.app).catch((e: unknown) => { if (!NAME_REFUSED.some((m) => String(e).includes(m)) || !ws.some((x) => s.title ? titled(x) && rank(x) < 4 : near(x) || own(x))) throw e; loose = true; return undefined })
      background = started?.background === true
      for (const end = Date.now() + 8000; !(w = await has()); await sleep(50)) {
        if (Date.now() > end) throw new Surprise(`app "${s.app}" was opened and showed no window within 8 s; it may still open one: wait for it before opening it again`, await seen())
      }
      tick('launch', t0)
    }
    if (BG) { if (started?.running) userFront = w; follow(w, await desk.windows()); known.add(w.title); rec.window = lastSeen = w.title; return }
    if (background || !w.active) { const t1 = Date.now(); const f = await desk.focus(w.title, w.pid, twinId(w, read)); tick('focus', t1); if (f.path) rec.focused = `${f.path} front ${f.front ?? '-'}` }
    known.add(w.title); rec.window = lastSeen = w.title; await windowFor(w.title, undefined, undefined, undefined, w); return
  }
  if (s.type !== undefined) {
    const nl = s.type.endsWith('\n'); const { w, ws } = await inputWindow(s, rec, () => current(nl ? OPENING : SETTLE)); rec.app = w?.app; const t0 = Date.now()
    if (BG && !w) throw new Surprise('background gui_plan has no target window to type into: start the plan with an app step, or name the window with a wait step')
    if (s.web && w) await onPage(s.web, w)
    if (s.focus && s.focus !== 'unverified') await typingInto(s.focus, w)
    const dialog = !s.type.includes('\n') && !!w && ws.some((x) => x.title !== w.title && x.pid === w.pid)
    const pre = (nl || dialog) && w ? await filled(w, kept) : null; const o = pre?.text ?? ''
    if (pre?.snap?.nodes.some(hidden)) sealStep()
    if (w && blocked(o)) throw new Surprise(unanswered(w.title), await seen())
    const chooser = isChooser(o); const sub = chooser && nl
    const first = !typed; typed = true
    const held = !BG && !sub && nl && secure(s)
    const was = (BG || held) && w ? await texts(w) : null
    if (secretIn(was)) sealStep()
    if (s.blank && w && await holdsText(w, s.blank)) throw new Surprise(`"${w.title}" already holds text where this flow typed into an empty field, and typing would add to it: open a new document (for example {key: "ctrl+n"}) or empty the field in a plan that continues the flow from this step, which saves the fix into the flow`, await seen())
    // GTK preselects a file name only up to its last dot
    const named = chooser && /[/\\]|\.[a-z][a-z0-9]{0,7}\n?$/i.test(s.type); const erase = chooser && OS === 'win32' && BG
    if (erase && /[\r\n]/.test(s.type.replace(/\r?\n$/, ''))) throw new Surprise(`the file name for "${w?.title}" holds a line break, and a file name never does, so nothing was typed`, await seen())
    const text = erase ? s.type.replace(/\r?\n$/, '') : sub ? s.type.slice(0, -1) : s.type; const line = held ? text.slice(0, -1) : text; let quiet: boolean | undefined
    if (erase && w) { if (!await eraseName(w, pre ?? {})) { await setName(w, text, rec, sub, t0); return } } else if (named) await selectLine(w, rec)
    let sent: desk.Sent | undefined
    if (BG && w && text.includes('\n')) quiet = await byLine(s, text, w, was, rec); else heard(sent = await desk.typeText(line, lined(w, ws, line)), rec, s, line)
    if (erase && w) await nameShown(w, text, rec, secure(s))
    if (w && secure(s) && sent?.terminal && !sent.unverified) throw await echoed(w, line, null)
    if (held && w) { const now = await settled(w); if (shows(was, now, line, true)) throw await echoed(w, line, now) }
    if (held) heard(await desk.key('Return', at(w)), rec, s)
    tick('act', t0)
    if (BG && rec.unverified && w && !sub && quiet !== undefined) rec.confirmed = !quiet
    else if (BG && rec.unverified && w && !sub && !erase) {
      const now = await texts(w); const left = !now && nl && isDialog(o) && await closed(w.title, w.pid); if (left) rec.submit = true
      const tty = !!sent?.terminal || rec.unverified.includes(TERMINAL); const dark = !now && tty && !rec.unverified.includes(TERMINAL); const shown = shows(was, now, s.type, tty) || (!tty && secure(s) && masked(was, now, s.type.replace(/\n/g, '')))
      if (tty && secure(s) && shown) throw await echoed(w, s.type, now)
      const sealed = OS === 'win32' && !shown && !tty && secure(s) && !!was && !!now && [...now].every(([id, t]) => t.value === was.get(id)?.value) && await hides(w, now)
      if (AUTO && !tty && !secure(s) && !shown && unchanged(was, now) && whole(was) && whole(now) && !taken(await desk.windows())) {
        await desk.focus(w.title, w.pid, twinId(w, ws))
        const again = await desk.typeText(s.type, FG)
        rec.how = 'foreground'; rec.unverified = undefined; fronted = true; BG = false
        heard(again, rec, s)
      } else if (!dark && tty && secure(s) && !unchanged(was, now)) throw new Surprise(changed(w, rec.unverified), await seen())
      else if (!dark && !left && !shown && !sealed && !(tty && unchanged(was, now))) throw new Surprise(`${typedText(s)} did not show in "${w.title}" after typing: ${rec.unverified}`, await seen())
      if (BG) rec.confirmed = !left && (shown || (!tty && !sealed))
    }
    const blank = recording && first && !chooser && w ? await typedInto(w, s.type) : null
    if (blank) rec.blank = blank.fp
    const v = nl && !sub ? await focused() : null
    const vo = v && v.title !== w?.title ? await outline(v, {}, blank?.kept) : o
    if (v && w && v.id === w.id && !isDialog(vo)) known.add(v.title)
    if (sub && w) { rec.submit = true; await submit(w, true) } else if (v && isDialog(vo) && await closed(v.title, v.pid)) rec.submit = true
    if (dialog && w && !secure(s) && (isDialog(o) || !o.startsWith('- '))) {
      const want = s.type.slice(0, 30).replace(/\\/g, '\\\\').replace(/"/g, '\\"'); let after = ''
      for (let k = 0; k < 5; k++) { after = await outline(w); if (!isDialog(after) || after.split('\n').some((l) => /^\s*- (textbox|searchbox|combobox|spinbutton)\b.*: ".*/.test(l) && l.includes(want))) return; await sleep(40) }
      throw new Surprise(`"${s.type}" reached no text field of "${w.title}" (Tab can land on a button): fill the field with {set: label, value}`, await seen())
    }
    return
  }
  if (s.key) {
    const { w } = await inputWindow(s, rec, listNow); rec.app = w?.app
    if (BG && !w) throw new Surprise('background gui_plan has no target window for the key: start the plan with an app step, or name the window with a wait step')
    const o = /^(enter|return)$/i.test(s.key) && w ? (await filled(w, kept)).text : ''
    if (w && blocked(o)) throw new Surprise(unanswered(w.title), await seen())
    if (w && isChooser(o)) { rec.submit = true; await submit(w, true); return }
    const t0 = Date.now(); heard(await desk.key(s.key, at(w)), rec, s); tick('act', t0)
    pressed = w && /\b(ctrl|control|alt|cmd|command|meta|super)\+|^f\d+$/i.test(s.key) ? { title: w.title, at: Date.now(), step: rec.i } : null
    if (w && isDialog(o) && await closed(w.title, w.pid)) { rec.submit = true; rec.confirmed = true }
    return
  }
  if (s.wait) { const w = await windowFor(s.wait, s.timeout_ms ?? 5000, s.seen); rec.seen = lastSeen = w.title; rec.app = w.app; return }
  if (s.close) {
    // close never shuts an app's main window unless the step names it
    const t0 = Date.now(); const ws = s.window ? [] : await listNow(); let w: Win | null = s.window ? await windowFor(s.window, 3000, s.seen) : frontOf(ws)
    rec.app = w?.app; if (w && s.window) behindAlert(w, picked)
    const many = w && !s.window ? ws.filter((x) => lone(x) && x.pid === w?.pid) : []
    if (w && many.length > 1) throw new Surprise(`${many.length} untitled dialogs of "${w.app ?? w.title}" are open, and a plan never picks one of them: press the button meant with the desk tool (snapshot with that dialog's id from desk windows, then press with the button's id); nothing was sent`)
    const o = w && !s.window ? await outline(w, {}, kept) : ''
    const self = w
    const others = self ? ws.filter((x) => x.pid === self.pid && x.title !== self.title && (!BG || ours(x, ws))) : []
    if (w && blocked(o) && others.length) { rec.seen = w.title; rec.how = 'wm'; unique(w); await unsure(w.title, await desk.close(w.title, w.pid, twinId(w, ws))); await settle(w.title); tick('act', t0); if (!await closed(w.title, w.pid, w.id)) throw new Surprise(`"${w.title}" is still open after a close`, await seen()); return }
    if (w && blocked(o)) throw new Surprise(OS === 'linux' ? `"${w.title}" answers no accessibility calls${ACTION_FROZE}` : unanswered(w.title), await seen())
    if (w && !s.window && !isDialog(o)) {
      let d: Win | null = many.find((x) => x.id !== self?.id) ?? null; if (!d) for (const x of others) if (isDialog(await outline(x))) { d = x; break }
      const pid = w.pid
      if (BG && !d && OS === 'darwin' && ws.some((x) => x.pid === pid && x.owner === undefined && x.role === 'dialog' && !adopted.has(x.id))) throw new Surprise(`a dialog of "${w.title}"'s app has no owner the OS names, and background close never guesses whether it belongs to the plan's window: name it with {close: true, window}`, await seen())
      w = d
    }
    const hung = self ? undefined : ws.find((x) => x.stale && !isShell(x))
    if (hung) throw new Surprise(`no window is in front, and "${hung.title || hung.app}" is listed as not answering accessibility, as an app hung behind its own dialog leaves it: nothing was sent; wait for it, or close the app${ACTION_FROZE}`, await seen())
    if (!w) { rec.noop = true; tick('act', t0); return }
    const [title, pid, id, twin] = [w.title, w.pid, w.id, ANDROID ? w.id : twinId(w, s.window ? picked : ws)]; rec.seen = title; if (!w.active && !BG) await desk.focus(title, pid, twin); if (!ANDROID) await desk.key('Escape', at(w))
    if (ANDROID || titledIn(await settle(w.title), title, pid, id)) { unique(w); const one = w; await unsure(title, await desk.close(title, pid, twin).catch((e: unknown) => { throw lone(one) ? new Surprise(`${e instanceof Error ? e.message : String(e)}, and the Escape sent before it did not close the dialog: ${ALERT_DESK}`) : e })) }
    tick('act', t0); if (!await closed(title, pid, id)) throw new Surprise(`"${title}" is still open after ${ANDROID ? '' : 'Escape and '}a close`, await seen())
    return
  }
  if (s.window && !s.if_shown) await shortcutSettled()
  let w = await windowFor(s.window, 3000, s.seen, kept)
  if (s.click || s.check || s.set || s.menu) { behindAlert(w, picked); ({ w, ws: picked } = await pastModal(w, picked, !!s.window)) }
  rec.seen = w.title; rec.app = w.app; if (w.title.trim()) lastSeen = w.title
  let t0 = Date.now(); let tree: Tree
  const r = reads(s)
  try { tree = reuse(kept, w, r) ?? await readTree(w, r) } catch (e: unknown) { await unblocked(e, w); throw e }
  tick('snap', t0)
  const aim = s.verify ?? s.click ?? s.check
  let read = r
  if (OS === 'darwin' && !r.menus && !s.gone && aim !== undefined) {
    const near = await resolve(tree.nodes, aim, targetRole(s), undefined, 0.7, s.fp, false)
    if (!near || (near.how !== 'fp' && norm(near.n.name) !== norm(aim))) { read = { ...r, menus: true }; tree = await readTree(w, read) }
  }
  if (s.web) tree = await onPage(s.web, w, tree, read)
  if (s.expect) {
    const t1 = Date.now(); const got = await answered(w, read, tree)
    if (got) {
      const full = render(got.nodes, 60, false, 4001)
      const d = await decide({ window_title: w.title, contents: `${full.slice(0, 4000)}${got.snap.truncated ? TREE_CUT : full.length > 4000 ? TEXT_CUT : ''}` }, { ok: desk.yes(s.expect) })
      rec.p = +prob(d.ok).toFixed(2)
      if (prob(d.ok) >= 0.5) return
      if (BG && !AUTO) throw new Surprise(`expectation not met in the window's tree: ${s.expect}; ${NO_PIXELS}`, await seen())
    } else if (BG && !AUTO) throw new Surprise(`${busy(w, t1)}; ${NO_PIXELS}`, await seen())
    else if (Date.now() >= deadline) throw new Surprise(busy(w, t1), await seen())
    if (BG) await front(w)
    const ws = MAC ? await desk.windows() : []
    const now = ws.find((x) => x.active)
    const over = (f: Win) => ws.some((x) => x.id !== f.id && x.pid === f.pid && !x.title.trim() && !!x.bounds && !!f.bounds && crosses(x.bounds, f.bounds))
    const me = ws.find((x) => x.id === w.id && x.pid === w.pid)
    if (MAC && !me) throw new Surprise(`${w.owner === undefined ? '' : 'the sheet listed as '}"${w.title}" closed before the condition was checked: ${s.expect}`, await seen())
    const b = me && host(me, ws).bounds
    const off = MAC && !(b && inside(b, await desk.screen()))
    const of = off && now?.id === w.id && now.pid === w.pid && !over(now) ? alone(now, ws) : null
    if (off && !of) throw new Surprise(`the condition cannot be checked: the screen shot of the main display cannot show every window the check needs: ${s.expect}`, await seen())
    const mine = me ?? w
    const who = mine.title.trim() ? `the app window "${mine.title}"${mine.app ? ` of the app "${mine.app}"` : ''}` : mine.app ? `the untitled ${mine.role} of the app "${mine.app}"` : ''
    const what = of ? `the app window "${of.title}", which the image shows alone` : who ? `${who}, with its menus and pop-ups, on a computer screen that can show other windows too` : 'a computer screen, on which the window to check is unknown'
    const v = await vision(`You check the state of ${what}.\nCondition: ${s.expect}\n{"ok": true or false, "why": "one short sentence"}`, await desk.shot(of ? { window: of.title, pid: of.pid } : {}), 'ok'); rec.verdict = v
    if (!v.ok) throw new Surprise(`expectation not met: ${s.expect} (${v.why})`, await seen())
    return
  }
  if (s.verify) {
    const want = s.verify
    let observed = false
    const miss = async (ask: boolean) => {
      const { nodes, snap } = tree
      if (s.gone) {
        const kept = nodes.find((n) => n.shown && norm(n.name) === norm(want.slice(0, NAME_CUT).trim()))
        if (kept) { observed = true; return `verify: "${kept.name}" is still there` }
        return snap.truncated ? `verify: snapshot is truncated; cannot confirm "${want}" is gone` : ''
      }
      const hit = await resolve(nodes, want, targetRole(s), undefined, 0.7, s.fp, ask, w)
      if (!hit) { observed ||= !snap.truncated || (OS === 'darwin' && !!read.menus && nodes.some((n) => n.role === 'menubar' && n.depth === 1 && n.parent === 0)); return `verify: no element matches "${want}"` }
      rec.how = hit.how; rec.fp = fingerprint(nodes, hit)
      const bad: string[] = []
      if (s.value !== undefined) { let v = ''; let url: string | undefined; try { const r = await desk.read(hit.n.id); url = r.url; v = r.url ?? r.value ?? '' } catch (e: unknown) { await unblocked(e, w); v = hit.n.value }; if (url !== undefined ? url !== s.value : !holds(hit.n.role, v, s.value)) bad.push(`reads "${v}"`) }
      if (s.enabled !== undefined && hit.n.disabled === s.enabled) bad.push(hit.n.disabled ? 'is disabled' : 'is enabled')
      if (s.on !== undefined) { const c = gtkToggle(w.pid, hit.n.name) ?? (await checked(hit.n, true)) ?? (ask ? await cropState(hit.n, true, w) : null); rec.was = c; if (c !== s.on) bad.push(c === 'unknown' ? 'has an unknown state: the accessibility tree shows no check state for it' : c === 'mixed' ? 'is mixed' : c ? 'is on' : 'is off') }
      return bad.length ? `verify: "${hit.n.name || want}" ${bad.join(', ')}` : ''
    }
    const end = Math.min(Date.now() + (s.timeout_ms ?? 0), deadline)
    for (;;) {
      const last = Date.now() >= end
      const why = await miss(last)
      if (!why) { rec.waited = observed && (s.gone || rec.how === 'ax' || rec.how === 'fp'); return }
      if (last) throw new Surprise(why, await seen())
      await sleep(Math.min(VERIFY_POLL, end - Date.now()))
      tree = s.web ? await onPage(s.web, w, undefined, read) : await readTree(w, read)
    }
  }
  let nodes = tree.nodes
  if (s.menu) {
    if (BG && OS === 'darwin' && !AUTO) throw new Surprise(`the macOS menu bar belongs to the front app, and an app behind it runs no menu entry: background gui_plan cannot run "${s.menu}" in "${w.title}"`, await seen())
    if (BG && OS === 'darwin') { await front(w); nodes = parse(await snapOf(w, r)) }
    const entry = await menuEntry(w, nodes, s.menu, s.fp, rec)
    const hit = entry.hit; nodes = entry.nodes
    rec.fp = fingerprint(nodes, hit)
    if (hit.p !== undefined) rec.pick = [hit.p, hit.margin ?? 0]
    if (s.on === undefined) { if (rec.opened) rec.via = await act(hit.n); else await choose(nodes, hit.n, rec, false, w); await settle(w.title); const now = gtkToggle(w.pid, hit.n.name); if (now !== null) rec.now = now; return }
    await menuToggle(w, nodes, hit, s.on, rec); return
  }
  const target = s.click ?? s.check ?? s.set ?? ''
  const least = s.set ? 0.5 : 0.7
  const ask = !s.check || !!s.role
  let hit = await resolve(nodes, target, targetRole(s), undefined, least, s.fp, ask && !s.web?.id, w)
  if (s.web?.id) hit = await byDom(nodes, s.web.id, hit, target, targetRole(s)) ?? await resolve(nodes, target, targetRole(s), undefined, least, s.fp, ask, w)
  if (!ask && (!hit || (hit.how !== 'fp' && hit.n.role === 'menuitem' && !hit.n.shown))) {
    const entry = hit && norm(hit.n.name) === norm(target) ? hit : null
    const box = await resolve(nodes, target, TOGGLES, undefined, least, undefined, !entry, w)
    hit = box && (box.n.shown || !entry) ? box : waits ? null : entry
  }
  if (!hit) {
    if (!s.click) throw new Surprise(`no element matches "${target}"`, {}, true)
    if (BG && !AUTO) throw new Surprise(`no element of "${w.title}" matches "${target}", and finding it on the screen is out: ${NO_PIXELS}`, {}, true)
    if (BG) await front(w)
    const [x, y] = await spot(s.recorded, target, w, rec)
    t0 = Date.now(); const sent = await desk.click(x, y, { ...pointer(s), ...at(w) }); unsettled(sent); if (nooped(sent)) noop = true; tick('act', t0)
    if (!s.recorded) rec.unsaved = true
    await settle(w.title); return
  }
  rec.how = hit.how; rec.ref = `${hit.n.role} "${hit.n.name}"`; rec.fp = fingerprint(nodes, hit)
  if (hit.p !== undefined) rec.pick = [+hit.p.toFixed(2), +(hit.margin ?? 0).toFixed(2)]
  const bar = BG && OS === 'darwin' && !!(s.click || s.check) && hit.n.role.startsWith('menuitem') && [...up(nodes, hit.n.parent)].some(([, a]) => a.role === 'menubar')
  if (bar && !AUTO) throw new Surprise(`the macOS menu bar belongs to the front app, and an app behind it runs no menu entry: background gui_plan cannot ${s.click ? 'click' : 'set'} "${hit.n.name}" in "${w.title}"`, await seen())
  const plain = !!s.check && hit.n.role === 'menuitem' && !tree.snap.nodes[hit.i]?.states.includes('checkable')
  if (bar && !plain) await front(w)
  if (hit.n.disabled && !(bar && plain)) {
    t0 = Date.now(); let on = false
    for (let i = 0; i < 15 && !on; i++) { await sleep(40); on = !(await desk.read(hit.n.id)).states.includes('disabled') }
    tick('enable', t0)
    if (!on) throw new Surprise(`${rec.ref} is disabled`, await seen())
  }
  if (s.click && hit.how !== 'fp' && norm(hit.n.name) !== norm(target) && TOGGLE_ROLES.has(hit.n.role))
    throw new Surprise(`"${target}" is closest to ${hit.n.role} "${hit.n.name}" (${hit.how}), and a click would flip it; use {check: "${hit.n.name}", on: ...} for it, or name the element you mean exactly`, await seen())
  if (s.click && Object.keys(pointer(s)).length) {
    const b = (await desk.read(hit.n.id)).bounds ?? hit.n.bounds
    if (!b) throw new Surprise(`${rec.ref} has no screen position for a ${s.button ?? ''} click`, await seen())
    const [x, y, into] = await inWindow(w, b[0] + b[2] / 2, b[1] + b[3] / 2, s)
    const c = into === FG && (ANDROID || !hit.n.role.startsWith('menu')) ? await placed(x, y, w) : null
    if (c && (c.check === 'covered-hit' || c.check === 'foreign-hit' || (ANDROID && ![c.found, ...(c.path ?? [])].some((n) => n?.id === hit.n.id)))) throw new Surprise(`the centre of ${rec.ref} is on ${told(c)}, so the click was not sent`, await seen())
    t0 = Date.now(); const sent = await desk.click(x, y, { ...pointer(s), ...into }); pressedId = hit.n.id; tick('act', t0)
    unsettled(sent)
    noop ||= nooped(sent)
    await settle(w.title); return
  }
  if (s.click && hit.n.role === 'menuitem') {
    await choose(nodes, hit.n, rec, true, w); await settle(w.title); return
  }
  if (s.click) {
    const read = norm(hit.n.name) === 'replace all' ? await documents(w) : null; const before = await read?.()
    const had = nodes.filter((n) => n.focused).at(-1)
    if (await act(hit.n) === 'action' && OS === 'linux' && had) acted = { id: had.id, at: Date.now() }
    if (read) await replaced(nodes, read, before); else if (inert(nodes, hit.n, tree.snap.nodes[hit.i])) rec.inert = true; else await settle(w.title)
    return
  }
  if (s.check) {
    const k = OS === 'win32' && ['window', 'toolbar'].includes(nodes[hit.n.parent]?.role ?? '') ? nodes.findLastIndex((x) => x.id === hit.n.id && menus(nodes, x.parent).length) : -1; const twin = nodes[k]; const h = twin ? { ...hit, n: twin, i: k } : hit
    const chain = h.n.role.startsWith('menuitem') ? menus(nodes, h.n.parent) : []
    const action = chain.length || plain ? gtkToggle(w.pid, h.n.name) : null
    if (plain && action === null) {
      const form = chain.length ? `: if it is a toggle, name its menus to set it, {menu: "${[...chain.map((q) => q.name).reverse(), h.n.name].join(' > ')}", on: ${s.on ?? true}}` : ''
      throw new Surprise(`${rec.ref} shows no on or off state, so a check could run it as a command; nothing was sent${form}`, await seen())
    }
    if (!chain.length && !(MAC && h.n.role === 'menuitemcheckbox')) { await setState(s, h, rec, w); return }
    rec.opened = OS === 'win32' ? winMenus(nodes) : openMenus(nodes)
    await menuToggle(w, nodes, h, s.on ?? true, rec, action); return
  }
  const raw = s.value
  if (raw === undefined) throw new Surprise(`set "${target}" needs a value`, await seen())
  const guarded = !!tree.snap.nodes[hit.i]?.states.includes('protected')
  if (guarded || secure(s)) sealStep()
  const value = raw.endsWith('\n') ? raw.slice(0, -1) : raw
  const same = (v: string | undefined) => v !== undefined && holds(hit.n.role, v, value)
  const f = hit.n.role === 'combobox' ? nodes.find((x) => x.parent === hit.i && x.role === 'textbox') ?? hit.n : hit.n
  const opts = f === hit.n && hit.n.role === 'combobox' ? candidates(nodes, 'menuitem|option', hit.i) : []
  if (opts.length) { await option(hit.n, opts.map(({ n }) => n), value, target, rec); return }
  const lines = ((await desk.read(f.id, { text: true })).value ?? '').includes('\n')
  if (hit.how.startsWith('jev') && lines) throw new Surprise(`"${target}" is closest to a multi-line text (${hit.how}), and set would replace all of it: wait for the window with that field, or name it exactly`, await seen())
  t0 = Date.now()
  if (!(await desk.act(f.id, 'focus')).ok) throw new Surprise(`"${target}" takes no focus, and set would type into another field`, await seen())
  pressedId = f.id
  if (f.role === 'textbox' && !lines) await selectLine(w, rec); else rec.menu_open ??= (await desk.key(SELECT_ALL, at(w))).menu_open; if (value) await desk.typeText(value, at(w)); else await desk.key('delete', at(w)); if (hit.n.role === 'spinbutton' || hit.n.role === 'slider') { await desk.key('tab', at(w)); await desk.key('shift+tab', at(w)) }
  tick('act', t0)
  t0 = Date.now(); let got: string | undefined
  const back = (v: string | undefined) => same(v) || (!!rec.secret && !!v && /^[•●*]+$/u.test(v) && [...v].length === [...value].length)
  for (let i = 0; i < 10; i++) { try { got = (await desk.read(f.id)).value ?? '' } catch (e: unknown) { await unblocked(e, w); got = undefined }; if (back(got)) break; await sleep(40) }
  tick('verify', t0); if (!rec.secret) rec.value = got
  if (back(got)) rec.confirmed = true
  else if (guarded && !got) rec.caveat = UNREAD_SECRET
  else throw new Surprise(rec.secret ? `"${target}" does not read back the value after set` : `"${target}" reads "${got}" after set`, await seen())
  if (raw.endsWith('\n')) { rec.submit = true; await submit(w, isChooser(render(nodes, 100, false))) }
}

async function menuTree(w: Win, r: Reads) {
  for (let t = 0; ; t++) {
    try { return parse(await snapOf(w, r)) } catch (e: unknown) { if (t >= 4 || !String(e).includes('window list is stale')) throw e; await sleep(150) }
  }
}

async function menuEntry(w: Win, nodes: Node[], menu: string, fp: Fp | undefined, rec: Rec, tries = OS === 'darwin' ? 2 : 0): Promise<{ hit: Hit; nodes: Node[] }> {
  const pinned = byFp(nodes, fp)
  if (pinned) { rec.how = 'fp'; return { hit: pinned, nodes } }
  const parts = menu.split(MENU_PATH).map((x) => x.trim())
  const soft = async (target: string, role: string | undefined, inside?: number) => { try { return await resolve(nodes, target, role, inside, 0.7) } catch (e: unknown) { if (e instanceof Surprise) return null; throw e } }
  const plain = (target: string, role: string | undefined, inside?: number) => resolve(nodes, target, role, inside, 0.7, undefined, false)
  let within: number | undefined
  let hit: Hit | null = null
  const path: Node[] = []
  for (const [k, part] of parts.entries()) {
    const prev = hit
    // a Windows menu lists its entries only while it is open
    if (OS === 'win32' && prev?.n.role === 'menu' && !nodes.some((x) => x.parent === prev.i)) {
      await act(prev.n); rec.opened = (rec.opened ?? 0) + 1; within = undefined
      for (let t = 0; t < 10; t++) { nodes = parse(await snapOf(w, { keys: true, menus: true })); if (candidates(nodes).some(({ n }) => norm(n.name) === norm(part))) break; await sleep(30) }
    }
    const role = k < parts.length - 1 ? 'menu' : undefined
    if (tries && path.length && !(role && await plain(part, role, within)) && !await plain(part, undefined, within)) {
      let opened = 0; let gone = false
      try { for (const q of path) { await act(q); opened++; await sleep(120) } } catch (e: unknown) { if (!String(e).includes('is gone')) throw e; gone = true } finally { for (let j = 0; j < opened; j++) await desk.key('Escape', at(w)) }
      return menuEntry(w, await menuTree(w, { keys: true, menus: true }), menu, fp, rec, gone ? tries - 1 : 0)
    }
    hit = (k === 0 && role ? barMenu(nodes, part) : null) ?? await soft(part, role, within) ?? (role ? await soft(part, undefined, within) : null)
    if (!hit) {
      const leaf = await resolve(nodes, parts.at(-1) ?? part, MENU_ROLES, undefined, 0.5, undefined, false)
      if (leaf?.how !== 'ax') throw new Surprise(`menu entry "${part}" not found`, await seen())
      rec.how = 'ax-anywhere'; rec.path = menus(nodes, leaf.n.parent).map((q) => q.name).reverse()
      return { hit: leaf, nodes }
    }
    within = hit.i; rec.how = hit.how; path.push(hit.n)
    if (k === parts.length - 1) return { hit, nodes }
  }
  throw new Surprise(`menu "${menu}" names no entry`, await seen())
}

async function menuHolds(menu: string, step: number, want: string): Promise<string> {
  const w = await focused().catch(() => undefined)
  const nodes = w ? await menuTree(w, { menus: true }).catch(() => []) : []
  const items = nodes.flatMap((n, i) => n.role === 'menu' && n.name === menu ? candidates(nodes, MENU_ROLES, i) : []).filter(({ n }) => n.shown && n.name)
  const wanted = norm(want)
  if (items.some(({ n }) => norm(n.name) === wanted)) return ''
  const names = [...new Set(items.map(({ n }) => `${n.role} "${n.name}"`))].slice(0, MENU_SHOWN)
  return names.length ? `; the menu "${menu}" that step ${step} opened holds ${names.join(', ')}; a {menu: "${menu} > entry"} step runs one of them, and with on sets a toggle` : ''
}

function fill(s: Step, p: Record<string, string>): Step {
  const sub = (v: string) => v.replace(/\{\{(\w+)(:base)?\}\}/g, (all: string, n: string, b: string | undefined) => { const x = p[n]; return x === undefined ? all : b ? win32.basename(x) : x })
  const out = Object.fromEntries(Object.entries(s).map(([k, v]) => [k, typeof v === 'string' ? sub(v) : k === 'web' ? { ...(v as Web), url: sub((v as Web).url) } : v])) as Step
  if (!pinned(s)) { delete out.fp; delete out.seen }
  return out
}

function oddWait(v: string | undefined): v is string { return !!v && (TITLED.test(v) || PAUSE.test(v)) }
function waitMisuse(v: string) {
  return TITLED.test(v) ? `wait takes the window title alone, as {wait: "${v.replace(TITLED, '')}"}` : `wait takes a window title, and "${v}" is a pause: a plan has no pause step, since each step waits for the window and element it acts on, and {verify, timeout_ms} waits for an element`
}

function malformed(s: Step, limit: number) {
  const key = TEXTS.find((k) => s[k] !== undefined && typeof s[k] !== 'string' && (s[k] !== null || k === 'type'))
  if (key) return `${key} takes a string`
  if (s.secret !== undefined && typeof s.secret !== 'boolean') return 'secret takes true or false'
  if (s.if_shown !== undefined && typeof s.if_shown !== 'boolean') return 'if_shown takes true or false'
  if (s.if_shown && (!s.window || s.app || s.wait || s.expect || s.verify)) return 'if_shown needs window, and goes on a menu, click, check, set, type, key or close step'
  if ((s.verify !== undefined || s.if_shown) && s.timeout_ms !== undefined && (!Number.isInteger(s.timeout_ms) || s.timeout_ms < 1 || s.timeout_ms > limit)) return `timeout_ms takes a whole number of milliseconds from 1 to ${limit}, the run's limit`
  if (s.gone !== undefined && typeof s.gone !== 'boolean') return 'gone takes true or false'
  if (s.gone && (s.value ?? s.on ?? s.enabled) !== undefined) return 'gone takes no value, on or enabled: the element it waits on is no longer there'
  if (s.secret === true && typeof s.type === 'string' && s.type.replace(/\n$/, '').includes('\n')) return 'a secret step holds only the password line; put the command in its own type step'
  return undefined
}

function pinned(s: Step) { return !PINNED.some((k) => s[k]?.includes('{{')) }

function templated(steps: Step[], params: Record<string, string>) {
  const p = { ...params }; const used = new Set([...JSON.stringify(steps).matchAll(/\{\{(\w+)/g)].map((m) => m[1]))
  const from: Record<string, number> = {}
  const out = steps.map((s) => {
    const t = secure(s) ? unsaid(s) : { ...s }
    for (const k of ['value', 'type'] as const) {
      const v = t[k]; if (v === undefined || PLACEHOLDER.test(v) || !v.replace(/\n$/, '')) continue
      const body = v.replace(/\n$/, ''); const have = Object.entries(p).find(([, x]) => x === body)
      let name = have?.[0] ?? (slug(k === 'value' ? t.set ?? 'value' : 'text').replace(/-/g, '_') || 'value')
      for (let n = 2; !have && (name in p || used.has(name)); n++) name = `${name.replace(/_\d+$/, '')}_${n}`
      p[name] = body; t[k] = `{{${name}}}${v.endsWith('\n') ? '\n' : ''}`
    }
    return t
  })
  for (const [i, t] of out.entries()) for (const v of [t.type, t.value]) for (const [, n] of (v ?? '').matchAll(/\{\{(\w+)/g)) if (n) from[n] ??= i
  const pieces = Object.entries(p).flatMap(([n, x]) => {
    const base = win32.basename(x)
    return [
      ...x.length > 2 ? [{ n, x, to: `{{${n}}}`, whole: true }] : [],
      ...(/[\\/]/.test(x) && base.length > 2 ? [{ n, x: base, to: `{{${n}:base}}`, whole: false }] : []),
    ]
  }).sort((a, b) => b.x.length - a.x.length || Number(b.whole) - Number(a.whole))
  const named = (text: string, before = Infinity) => {
    let v = text; const matched = new Set<string>()
    for (const { n, x, to, whole } of pieces) {
      if ((!whole && matched.has(n)) || (from[n] ?? -1) >= before) continue
      const next = outside(v, edged(x), to)
      if (whole && next !== v) matched.add(n)
      v = next
    }
    return v
  }
  for (const [i, t] of out.entries()) {
    for (const k of ['wait', 'expect', 'verify', 'window', 'after', 'url'] as const) { const v = t[k]; if (v) t[k] = named(v) }
    if (t.web?.url) t.web = { ...t.web, url: named(t.web.url, i) }
  }
  return { steps: out, params: unsecret(out, p) }
}

export function edged(x: string) {
  return new RegExp(`(?<![A-Za-z0-9](?=[\\p{L}\\p{N}]))${x.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?!(?<=[\\p{L}\\p{N}])[A-Za-z0-9])`, 'gu')
}

function unsecret(steps: Step[], params: Record<string, string>) {
  const out = { ...params }
  for (const s of steps) if (secure(s)) for (const v of [s.type, s.value]) for (const [, n] of (v ?? '').matchAll(/\{\{(\w+)/g)) if (n) delete out[n]
  return out
}

function secure(s: Step) { return s.secret === true || (typeof s.focus === 'object' && !!s.focus.secure) }

function typedText(s: Step) { return secure(s) ? 'the password' : `"${s.type}"` }

function sealed(c: Chain, plan: Step[]): Chain {
  const named = templated(c.steps, c.params).steps
  const steps = c.steps.map((s, i) => secure(s) ? { ...unsaid(s), type: named[i]?.type ?? s.type, value: named[i]?.value ?? s.value } : s)
  return { ...c, steps, params: unsecret([...steps, ...plan], c.params) }
}

function git(...args: string[]) {
  gitWorks ??= OS !== 'darwin' || developerTools()
  if (!gitWorks) return
  try { execFileSync('git', ['-c', 'commit.gpgsign=false', '-C', FLOWS, ...args], { stdio: 'ignore', timeout: 5000 }) } catch {}
}

function developerTools() {
  try { execFileSync('xcode-select', ['-p'], { stdio: 'ignore', timeout: 2000 }); return true } catch { return false }
}

function repo() {
  if (!existsSync(`${FLOWS}/.git`)) {
    git('init', '-q'); writeFileSync(`${FLOWS}/.gitignore`, '.runs.jsonl\n.pending.json\n', PRIVATE)
    git('config', 'user.name', 'gui_plan'); git('config', 'user.email', 'gui_plan@localhost')
  }
}

function writeIndex() {
  const rows = readdirSync(FLOWS).filter((x) => x.endsWith('.json') && !x.startsWith('.')).map((x) => { try { return JSON.parse(readFileSync(`${FLOWS}/${x}`, 'utf8')) as Flow } catch { return null } })
    .filter((x): x is Flow => !!x?.name && typeof x.saved_at === 'string' && !!x.params && Array.isArray(x.steps)).sort((a, b) => b.saved_at.localeCompare(a.saved_at))
  writeFileSync(INDEX, `${rows.map((x) => `${x.name}(${Object.keys(x.params).join(', ')})${x.idempotent ? '' : ' once'}: ${summary(x.steps)}`).join('\n')}\n`, PRIVATE)
}

function saveFlow(f: Flow, why: string) {
  repo()
  writeFileSync(`${FLOWS}/${f.name}.json`, `${JSON.stringify(f, null, 1)}\n`, PRIVATE)
  writeIndex()
  git('add', '-A'); git('commit', '-q', '-m', `${f.name}: ${why}`)
}

function summary(steps: Step[]) {
  const out = steps.filter((s) => !s.app && !s.wait && !s.close && !s.verify).map((s) => s.menu ?? (s.check ? `${s.check} ${s.on === false ? 'off' : 'on'}` : s.set ? `${s.set}=${s.value}` : s.type !== undefined ? `type ${s.type.replace(/\n$/, '')}` : s.key ? `key ${s.key}` : s.click))
  const text = out.join(', ')
  return text.length > 100 ? `${text.slice(0, 99)}…` : text
}

function idempotent(steps: Step[]) { return steps.every((s) => s.type === undefined && (!s.key || /^(esc|escape|tab|shift\+tab)$/i.test(s.key))) }
function bare(s: Step, p: Record<string, string>, hide = secure(s)) { return JSON.stringify(Object.entries(fill(s, p)).filter(([k]) => k !== 'fp' && k !== 'seen' && k !== 'blank' && !(k === 'secret' && hide)).map(([k, v]) => (k === 'type' || k === 'value') && hide && typeof v === 'string' ? [k, v.endsWith('\n')] : [k, v]).sort()) }

function store(chain: Chain) {
  const tpl = templated(chain.steps, chain.params)
  const targets = chain.steps.filter((s) => s.menu || s.check || s.set || s.click || SHORTCUT_VERBS[s.key?.toLowerCase() ?? '']).slice(-2).map((s) => s.key ? SHORTCUT_VERBS[s.key.toLowerCase()] : (s.menu ?? s.check ?? s.set ?? s.click ?? '').split(MENU_PATH).at(-1))
  const base = slug([chain.steps[0]?.app, ...targets].filter((x): x is string => !!x).map((x) => x.split(' ').slice(0, 3).join(' ')).join(' ')) || undefined
  let auto = base
  for (let n = 2; !chain.named && base && auto && (byName(auto) || othersHold(auto)); n++) auto = slug(`${base.slice(0, 39 - String(n).length)}-${n}`)
  if (!chain.named && auto && chain.name && auto !== chain.name && !byName(chain.name)) rmSync(`${FLOWS}/${chain.name}.json`, { force: true })
  if (!chain.named) chain.name = auto
  if (chain.name) saveFlow({ name: chain.name, ...(chain.named ? { named: true } : {}), params: tpl.params, steps: tpl.steps, idempotent: idempotent(chain.steps), saved_at: new Date().toISOString(), usage: chain.usage ?? {} }, `saved from ${chain.steps.length} passing steps`)
  return chain.name
}

function othersHold(name: string) {
  return Object.entries(chains()).some(([k, c]) => k !== caller() && Date.now() - c.at < CHAIN_AGE && c.name === name)
}

function byName(name: string) {
  try { return (JSON.parse(readFileSync(`${FLOWS}/${name}.json`, 'utf8')) as Flow).named === true } catch { return false }
}

async function promote(name: string, params: Record<string, string> = {}, rerun = false) {
  const c = pending()
  if (!c || Date.now() - c.at >= CHAIN_AGE || !(c.saved || c.escalated) || c.dirty || !c.steps.some((s) => !s.app) || !slug(name))
    return { ok: false, reason: 'nothing to save: the last gui_plan run of the last 10 minutes must start at an app step, pass, and click no target found by vision' }
  if (c.escalated || rerun) {
    const ws = await desk.windows(); if (BG) rejoin(c, ws)
    const f = frontOf(ws); const o = f ? await outline(f) : ''
    if (!f || f.title !== c.window || blocked(o) || isDialog(o)) return { ok: false, reason: `the last plan stopped at a surprise and "${f?.title ?? 'no window'}" is in front: continue it with gui_plan from the failing step, and the passing run is saved` }
  }
  const old = c.saved && !c.named ? c.name : undefined
  c.name = slug(name); c.named = true; c.params = { ...c.params, ...params }
  if (old && old !== c.name && !byName(old)) rmSync(`${FLOWS}/${old}.json`, { force: true })
  store(c); c.saved = true; c.escalated = false
  putPending(c)
  return { ok: true, saved: c.name, params: templated(c.steps, c.params).params, ...(idempotent(c.steps) ? {} : { note: 'a replay of this flow types again' }) }
}

function pending(): Chain | null { return chains()[caller()] ?? null }

function putPending(c: Chain | null, plan: Step[] = []) {
  const all = Object.fromEntries(Object.entries(chains()).filter(([k, x]) => k !== caller() && Date.now() - x.at < CHAIN_AGE))
  if (c) all[caller()] = sealed(c, plan)
  try { writeFileSync(PENDING, JSON.stringify(all), PRIVATE) } catch {}
}

function chains(): Record<string, Chain> {
  try { const v = JSON.parse(readFileSync(PENDING, 'utf8')) as Record<string, Chain> | Chain | null; return !v ? {} : Array.isArray(v.steps) ? { '': v as Chain } : v as Record<string, Chain> } catch { return {} }
}

function caller() { return process.env.SHUTTLE_CALLER ?? '' }

function loadFlow(name: string): Flow {
  const path = `${FLOWS}/${slug(name)}.json`
  if (!existsSync(path)) throw new Surprise(`no saved flow "${name}"; saved: ${existsSync(INDEX) ? readFileSync(INDEX, 'utf8').trim().split('\n').join(', ') : 'none'}`)
  return JSON.parse(readFileSync(path, 'utf8')) as Flow
}

async function find(request: string) {
  const rows = existsSync(INDEX) ? readFileSync(INDEX, 'utf8').trim().split('\n').filter(Boolean) : []
  if (!rows.length) return { ok: false, flows: [] }
  const opts: Record<string, string> = { none: 'none of these flows does it' }
  rows.forEach((r, i) => { opts[`f${i}`] = r })
  const d = await decide({ request }, { pick: desk.choice('Which saved GUI flow does this request?', opts) })
  const probs = d.pick?.probabilities ?? {}; const k = d.pick?.choice ?? 'none'; const p = probs[k] ?? 0
  const next = Object.values(probs).sort((a, b) => b - a)[1] ?? 0
  if (k === 'none' || p < 0.6 || p - next < MARGIN) return { ok: false, flow: null, p: +p.toFixed(2) }
  return { ok: true, flow: (rows[Number(k.slice(1))] ?? '').replace(/\(.*$/, ''), p: +p.toFixed(2) }
}

// a LibreOffice toolbar docked in its frame draws a menu bar's height below its extents until the frame first relays out
function drawnShift(nodes: Node[], i: number): number | null {
  const docked = (j: number) => nodes[j]?.depth === 2 && (nodes[j]?.role === 'toolbar' || nodes[j]?.role === 'tablist')
  let top = i; for (const [p, n] of up(nodes, i)) { top = p; if (n.depth <= 2 || n.parent < 0) break }
  if (!docked(top) || !nodes.some((n) => n.role === 'menubar')) return 0
  const bar = nodes.map((n, j) => n.role === 'menubar' ? nodes.flatMap((c) => c.parent === j && c.bounds ? [c.bounds] : []) : []).filter((m) => m.length)
    .map((m) => ({ y: Math.min(...m.map((b) => b[1])), h: Math.max(...m.map((b) => b[3])) })).sort((a, b) => b.h - a.h)[0]
  const rows = nodes.flatMap((n, j) => n.role === 'toolbar' && docked(j) ? nodes.flatMap((c) => c.parent === j && c.bounds && c.shown ? [c.bounds[1]] : []) : [])
  if (!bar || !rows.length) return null
  return Math.min(...rows) < bar.y + bar.h / 2 ? bar.h : 0
}

async function locate(target: string, press: boolean) {
  const calls = desk.served.length
  const out = await located(target, press)
  return desk.served.length > calls ? { ...out, served: desk.served.slice(calls) } : out
}

async function located(target: string, press: boolean) {
  const t0 = Date.now()
  const w = focusedIn(await desk.windows())
  if (!w) return { found: false, why: 'no focused window', ms: Date.now() - t0 }
  let nodes = parse(await desk.snapshot(w.title, { pid: w.pid, bounds: true, menus: true }))
  let hit: Hit | null = null
  let at = w
  try {
    hit = await resolve(nodes, target, undefined, undefined, 0.7)
    const shell = OS === 'linux' && !hit && SHELL_TARGET.test(target) ? (await desk.windows()).filter((x) => x.id !== w.id && (isShell(x) || (!x.title.trim() && x.role === 'window'))) : []
    for (const x of shell) {
      nodes = parse(await desk.snapshot(x.title, { id: x.id, bounds: true, menus: true }))
      hit = await resolve(nodes, target, undefined, undefined, 0.7)
      if (hit) { at = x; break }
    }
  } catch (e: unknown) { if (!(e instanceof Surprise)) throw e; return { found: false, why: e.reason, window: w.title, ms: Date.now() - t0 } }
  if (!hit) return { found: false, why: `no element of "${w.title}" matches`, window: w.title, ms: Date.now() - t0 }
  const out: Record<string, unknown> = { found: true, how: hit.how, role: hit.n.role, name: hit.n.name, bounds: hit.n.bounds ?? null, shown: hit.n.shown, shift: drawnShift(nodes, hit.i), window: at.title, pid: at.pid }
  if (press) {
    unheard = undefined
    if (hit.n.role === 'menuitem') await choose(nodes, hit.n, out, true, w); else out.via = await act(hit.n)
    if (unheard) out.unverified = unheard
    await settle(w.title)
  }
  return { ...out, ms: Date.now() - t0 }
}
