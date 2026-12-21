import { writeFileSync } from 'node:fs'
import { createConnection } from 'node:net'

export type Win = { id: string; title: string; role: string; pid: number | null; active: boolean; app?: string; bundle?: string; owner?: string; modal?: string; blocks?: string; shell?: boolean; bounds?: [number, number, number, number]; stale?: boolean }
export type El = {
  ref: number; id: string; parent: number; depth: number; role: string; name: string; states: string[]
  value?: string; keys?: string; shortcut?: string; mnemonic?: string; native_role?: string; description?: string; bounds?: [number, number, number, number]
  url?: string; dom_id?: string; truncated?: boolean
}
export type Snap = { window: Win; nodes: El[]; truncated: boolean; ms: number }
export type Question = { type: 'noul'; instructions: string } | { type: 'choice'; instructions: string; criteria: Record<string, string> }
export type Judgment = { probability?: number; choice?: string; confidence?: number; probabilities?: Record<string, number> }
export type Usage = Record<string, { calls: number; input_tokens: number; output_tokens: number; cached_tokens: number }>
export type ImagePart = { type: 'image_url'; image_url: { url: string } }
export type Served = { model: string; image: boolean; build: string | null; id: string | null }
export type Size = { left?: number; top?: number; width: number; height: number }
/** The window background input goes to, by title or process; required with `[desk] input = "background"`. */
export type Target = { window?: string; pid?: number | null; app?: string; delivery_mode?: 'foreground' }
/** Background input the driver could not confirm carries `unverified`. */
export type Sent = { ok: boolean; chars?: number; unverified?: string; menu_open?: string; input?: 'foreground'; terminal?: boolean; effect?: string; typed?: boolean | null; protected?: boolean }
type Output = { text: string; is_error: boolean; image_b64?: string }
type Metered = { usage: { model: string; input_tokens: number; output_tokens: number; cached_tokens: number } }
type Decided = Metered & { answers: Record<string, Judgment>; served: Omit<Served, 'image'> }

/** How many inputs `[desk] input = "auto"` ran in the foreground after a refusal. */
export const foreground = { runs: 0 }
export const usage: Usage = {}
/** One entry per decide or look call, with the model, build and id that answered. */
export const served: Served[] = []
export const calls = { n: 0 }
const LOOK_TIMEOUT = 5_000

let screenSize: Size | null = null

export function call<T>(op: string, args: Record<string, unknown> = {}): Promise<T> {
  return request<T>(`desk_${op}`, args)
}

export const windows = (): Promise<Win[]> => call('windows')
/** The active window of an app that lists no window, as a hung app leaves it; null when there is none. */
export const unanswered = (): Promise<Win | null> => call('unanswered')
export const wait = (since: Win[], timeout_ms: number): Promise<{ changed: boolean; windows: Win[] }> =>
  call('wait', { since, timeout_ms: Math.max(0, Math.round(timeout_ms)) })
export const front = (ws: Win[]): Win | null => ws.find((w) => w.active && (w.title !== '' || w.role !== 'window')) ?? null
export const focused = async (): Promise<Win | null> => front(await windows())
export const snapshot = (window?: string, o: { pid?: number | null; id?: string; keys?: boolean; menus?: boolean; bounds?: boolean; urls?: boolean } = {}): Promise<Snap> =>
  call('snapshot', { window, pid: o.pid ?? undefined, id: o.id, keys: o.keys, menus: o.menus, bounds: o.bounds, urls: o.urls })
export const outline = async (window?: string): Promise<string> => (await call<{ text: string }>('snapshot', { window, text: true })).text
export const find = (name: string, o: { role?: string; window?: string; id?: string; urls?: boolean } = {}): Promise<{ window: Win; found: El[] }> => call('find', { name, ...o })
export const read = (id: string, o: { text?: boolean; tail?: boolean; web?: boolean } = {}): Promise<El> => call('read', { id, text: o.text, tail: o.tail, web: o.web })
export const press = async (id: string): Promise<{ ok: boolean; how: string; unverified?: string; input?: 'foreground'; effect?: string }> => ran(await call('press', { id }))
export const act = async (id: string, action: 'click' | 'action' | 'select' | 'focus'): Promise<{ ok: boolean; unverified?: string; input?: 'foreground' }> => ran(await call('act', { id, action }))
export const at = (x: number, y: number, window?: string, pid?: number | null): Promise<{ found: El | null; path?: { id: string; role: string; name: string }[]; pid?: number | null; covered?: { title: string; pid: number | null } }> => call('at', { x: Math.round(x), y: Math.round(y), window, pid: pid ?? undefined })
export const key = async (keys: string, to: Target = {}, repeat?: number): Promise<Sent> => ran(await call('key', { keys, ...target(to), repeat }))
export const typeText = async (text: string, to: Target = {}): Promise<Sent> => ran(await call('type', { text, ...target(to) }))
/** Sets the File name field of a Windows file chooser, and with a final line break presses its Save or Open button, named in `pressed`. */
export const chooserName = async (text: string, to: Target): Promise<Sent & { pressed?: string }> => ran(await call('type', { text, ...target(to), chooser: true }))
export const click = async (x: number, y: number, o: { button?: string; count?: number; modifiers?: string[] } & Target = {}): Promise<Sent> => ran(await call('click', { x, y, ...o, pid: o.pid ?? undefined }))
export const focus = (window: string, pid?: number | null, id?: string): Promise<{ ok: boolean; title: string; pid: number | null; path?: string; front?: number | null }> => call('focus', { window, pid: pid ?? undefined, id })
export const close = (window: string, pid?: number | null, id?: string): Promise<{ unverified?: string }> => call('close', { window, pid: pid ?? undefined, id })
export const launch = (app: string, args?: string[]): Promise<{ ok: boolean; launched: string; background?: boolean; running?: boolean; title?: string; pid?: number | null }> => call('launch', { app, args })
/** Turns a browser's web accessibility tree on or off; `was` is its state before. */
export const web = (pid: number, on: boolean): Promise<{ ok: boolean; was: boolean }> => call('web', { pid, on })
export async function screen(): Promise<Size> {
  screenSize ??= await call<Size>('screen')
  return screenSize
}

export async function shot(r: { x?: number; y?: number; w?: number; h?: number; window?: string; pid?: number | null } = {}): Promise<Buffer> {
  const out = await exchange('desk_shot', r)
  if (out.image_b64 === undefined) throw new Error('desk_shot returned no image')
  return Buffer.from(out.image_b64, 'base64')
}

/** An empty environment value reads as unset. */
export function setting(k: string): string | undefined {
  return process.env[k] || undefined
}

export const yes = (instructions: string): Question => ({ type: 'noul', instructions })
export const choice = (instructions: string, criteria: Record<string, string>): Question => ({ type: 'choice', instructions, criteria })

/** A yes question answers {probability}; a choice answers {choice, confidence, probabilities}. */
export const decide = (state: unknown, questions: Record<string, Question>): Promise<Record<string, Judgment>> => judge(state, questions, false)

/** As decide, over a state with image parts, within 5 s. */
export const look = (state: unknown[], questions: Record<string, Question>): Promise<Record<string, Judgment>> => judge(state, questions, true, LOOK_TIMEOUT)

export function image(png: Buffer): ImagePart {
  return { type: 'image_url', image_url: { url: `data:image/png;base64,${png.toString('base64')}` } }
}

export async function ask(prompt: string, images: Buffer | Buffer[] = []): Promise<string> {
  const pngs = Buffer.isBuffer(images) ? [images] : images
  return (await model<Metered & { text: string }>('model_ask', { prompt, images: pngs.map((p) => p.toString('base64')) })).text
}

/** The point, in desk coordinates, of a described element in a PNG of the desk rectangle `area`. */
export async function ground(png: Buffer, target: string, area: Size): Promise<[number, number]> {
  const r = await model<Metered & { x: number; y: number }>('model_ground', { png_b64: png.toString('base64'), target, area })
  return [r.x, r.y]
}

async function request<T>(tool: string, args: Record<string, unknown>): Promise<T> {
  const out = await exchange(tool, args)
  try { return JSON.parse(out.text) as T } catch { return out.text as T }
}

function exchange(tool: string, args: Record<string, unknown>): Promise<Output> {
  calls.n += 1
  return new Promise((resolve, reject) => {
    const socket = process.env.SHUTTLE_SOCKET
    if (!socket) return reject(new Error('SHUTTLE_SOCKET names no daemon endpoint'))
    const s = createConnection(socket)
    const body = Buffer.from(JSON.stringify({ agent_id: process.env.SHUTTLE_AGENT ?? 'desk', tool, args }))
    const head = Buffer.alloc(4)
    head.writeUInt32BE(body.length)
    const chunks: Buffer[] = []
    let got = 0; let want = -1
    s.on('connect', () => { s.write(head); s.write(body) })
    s.on('data', (d: Buffer) => {
      chunks.push(d); got += d.length
      if (want < 0 && got >= 4) want = 4 + (chunks.length === 1 ? d : Buffer.concat(chunks)).readUInt32BE(0)
      if (want < 0 || got < want) return
      s.destroy()
      const out = JSON.parse(Buffer.concat(chunks, got).subarray(4, want).toString()) as Output
      if (out.is_error) return reject(new Error(out.text))
      resolve(out)
    })
    s.on('end', () => reject(new Error(`${tool}: the daemon closed the connection mid-frame`)))
    s.on('error', reject)
  })
}

async function model<T extends Metered>(tool: string, args: Record<string, unknown>): Promise<T> {
  const r = await request<T>(tool, args)
  const u = usage[r.usage.model] ??= { calls: 0, input_tokens: 0, output_tokens: 0, cached_tokens: 0 }
  u.calls += 1
  u.input_tokens += r.usage.input_tokens
  u.output_tokens += r.usage.output_tokens
  u.cached_tokens += r.usage.cached_tokens
  if (process.env.SHUTTLE_RUN) writeFileSync(`${process.env.SHUTTLE_RUN}/usage.json`, JSON.stringify(usage))
  return r
}

async function judge(state: unknown, questions: Record<string, Question>, image: boolean, timeout_ms?: number): Promise<Record<string, Judgment>> {
  const rec: Served = { model: image ? 'verify' : 'decide', image, build: null, id: null }
  served.push(rec)
  const r = await model<Decided>('model_decide', { state, questions, image, timeout_ms })
  Object.assign(rec, r.served)
  return r.answers
}

function ran<T extends { input?: string }>(r: T): T {
  if (r.input === 'foreground') foreground.runs += 1
  return r
}

function target(to: Target) { return { window: to.window, pid: to.pid ?? undefined, app: to.app, delivery_mode: to.delivery_mode } }
