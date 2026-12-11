import { mkdtempSync, rmSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { setTimeout as sleep } from 'node:timers/promises'

import type { El } from '../lib/desk.mts'
import type { main } from '../lib/gui_plan.mts'
import { png } from '../lib/png.mts'

export type Call = { tool: string; args: Record<string, unknown> }
export type Reply = string | { text: string; error?: boolean; image?: string }
export type W = { id: string; title: string; role: string; pid: number; active: boolean; owner?: string; app?: string; bounds?: number[] }

export const BUILD = 'typesafe/jev-1.14-20261014'
export const endpoint = (dir: string): string => process.platform === 'win32' ? `\\\\.\\pipe\\${dir.replace(/[\\/:]/g, '-')}` : `${dir}/daemon.sock`
export const user = (): W => ({ id: 'c', title: 'Calculator', role: 'window', pid: 9, active: true })
export const notepad = (): W => ({ id: '1', title: 'Untitled - Notepad', role: 'window', pid: 4, active: false })
export const root = (role: string, name: string): El => ({ ref: 0, id: '1/1', parent: -1, depth: 0, role, name, states: ['showing'] })

export async function daemon(t: { after(fn: () => void): void }, answer: (c: Call) => Reply | Promise<Reply>): Promise<void> {
  const server = createServer((s) => {
    let buf = Buffer.alloc(0)
    s.on('error', () => {})
    const take = async (d: Buffer) => {
      buf = Buffer.concat([buf, d])
      if (buf.length < 4 || buf.length < 4 + buf.readUInt32BE(0)) return
      const c = JSON.parse(buf.subarray(4).toString()) as Call
      let r: Reply
      try { r = c.tool === 'desk_wait' ? await wait(answer, c.args) : c.tool === 'desk_unanswered' ? unanswered(await answer(c)) : await answer(c) } catch (e: unknown) { r = { text: String(e), error: true } }
      const body = Buffer.from(JSON.stringify(typeof r === 'string' ? { text: r, is_error: false } : { text: r.text, is_error: r.error ?? false, image_b64: r.image }))
      const head = Buffer.alloc(4)
      head.writeUInt32BE(body.length)
      s.end(Buffer.concat([head, body]))
    }
    s.on('data', (d: Buffer) => { void take(d) })
  })
  const dir = mkdtempSync(`${tmpdir()}/daemon-`)
  await new Promise<void>((r) => server.listen(endpoint(dir), r))
  t.after(() => { server.close(); rmSync(dir, { recursive: true, force: true }) })
  Object.assign(process.env, { SHUTTLE_SOCKET: endpoint(dir), HOME: dir, USERPROFILE: dir })
}

export async function onDevice(mode: string): Promise<typeof main> {
  process.env.SHUTTLE_DESK = 'android'
  try { return ((await import(`../lib/gui_plan.mts?${mode}`)) as { main: typeof main }).main } finally { delete process.env.SHUTTLE_DESK }
}

export function gray(w: number, h: number, tone = 128): Buffer {
  return png(w, h, 6, 4, Buffer.alloc(w * h * 4, tone))
}

function unanswered(r: Reply): Reply {
  return r === '{"ok":true}' ? 'null' : r
}

async function wait(answer: (c: Call) => Reply | Promise<Reply>, args: Record<string, unknown>): Promise<Reply> {
  await sleep(Math.min(Number(args.timeout_ms), 10))
  const r = await answer({ tool: 'desk_windows', args: { waiting: true } })
  const text = typeof r === 'string' ? r : r.text
  return JSON.stringify({ changed: text !== JSON.stringify(args.since), windows: JSON.parse(text) })
}

process.env.SHUTTLE_FLOWS = `${mkdtempSync(`${tmpdir()}/flows-`)}/flows`
