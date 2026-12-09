import { randomBytes, timingSafeEqual } from 'node:crypto'
import { createServer, type Socket } from 'node:net'
import { createAigitMessage } from './payload.js'
import type { DshAgent, DshContext, WakeAddress, WakeServer } from './types.js'
import { isRecord } from './types.js'

const MAX_REQUEST_BYTES = 1024 * 1024
const READ_TIMEOUT_MS = 5_000

type WakeResponse = { ok: true } | { ok: false; why: string }

function logWakeError(ctx: DshContext, err: unknown): void {
  const detail = err instanceof Error ? err.message : String(err)
  const msg = `aigit-agent: 叫醒入口启动失败（不影响 hook）：${detail}`
  if (typeof ctx.logger?.warn === 'function') {
    try {
      ctx.logger.warn(msg)
      return
    } catch {
      // Fall through to stderr.
    }
  }
  try {
    process.stderr.write(`${msg}\n`)
  } catch {
    // Ignore stderr errors.
  }
}

function tokenMatches(expected: string, given: string): boolean {
  const a = Buffer.from(expected, 'utf8')
  const b = Buffer.from(given, 'utf8')
  return a.length === b.length && timingSafeEqual(a, b)
}

export function handleWakeRequest(
  ctx: DshContext,
  expectedToken: string,
  rawLine: string,
): WakeResponse {
  let parsed: unknown
  try {
    parsed = JSON.parse(rawLine)
  } catch {
    return { ok: false, why: '叫醒请求 JSON 格式不对' }
  }
  if (!isRecord(parsed)) {
    return { ok: false, why: '叫醒请求必须是 JSON 对象' }
  }
  if (typeof parsed.token !== 'string' || !tokenMatches(expectedToken, parsed.token)) {
    return { ok: false, why: '叫醒口令不对' }
  }
  if (typeof parsed.session !== 'string' || parsed.session.length === 0) {
    return { ok: false, why: '缺少会话号' }
  }
  if (typeof parsed.text !== 'string' || parsed.text.length === 0) {
    return { ok: false, why: '缺少要转交的内容' }
  }

  const agents = ctx.get?.('agents')
  const agent =
    typeof agents?.get === 'function'
      ? (agents.get(parsed.session) as DshAgent | undefined)
      : undefined
  if (!agent) {
    return { ok: false, why: '会话不在当前 dsh 进程里（可能已关闭，或 dsh 重启后尚未打开）' }
  }
  if (agent.status !== 'idle') {
    return { ok: false, why: `会话正忙（状态：${String(agent.status ?? 'unknown')}），不打断` }
  }
  if (typeof agent.followup !== 'function') {
    return { ok: false, why: '当前 dsh 会话不支持 followup' }
  }

  try {
    agent.followup(createAigitMessage(parsed.text))
    return { ok: true }
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    return { ok: false, why: `调用 dsh followup 失败：${detail}` }
  }
}

function handleSocket(socket: Socket, ctx: DshContext, expectedToken: string): void {
  let done = false
  const chunks: Buffer[] = []
  let totalBytes = 0

  const reply = (body: WakeResponse, destroyAfter = false) => {
    if (done) return
    done = true
    const wire = `${JSON.stringify(body)}\n`
    try {
      if (destroyAfter) {
        socket.pause()
        socket.end(wire, () => socket.destroy())
      } else {
        socket.end(wire)
      }
    } catch {
      if (destroyAfter) socket.destroy()
    }
  }

  socket.on('error', () => {
    done = true
  })

  socket.setTimeout(READ_TIMEOUT_MS, () => {
    reply({ ok: false, why: '读取叫醒请求超时' }, true)
  })

  socket.on('data', (chunk: Buffer) => {
    if (done) return
    const nl = chunk.indexOf(0x0a)
    if (nl !== -1) {
      if (totalBytes + nl > MAX_REQUEST_BYTES) {
        reply({ ok: false, why: '叫醒请求超过 1 MiB 限制' }, true)
        return
      }
      if (nl > 0) {
        chunks.push(chunk.subarray(0, nl))
      }
      const line = Buffer.concat(chunks).toString('utf8').replace(/\r$/, '')
      reply(handleWakeRequest(ctx, expectedToken, line))
      return
    }
    totalBytes += chunk.length
    if (totalBytes > MAX_REQUEST_BYTES) {
      reply({ ok: false, why: '叫醒请求超过 1 MiB 限制' }, true)
      return
    }
    chunks.push(chunk)
  })

  socket.on('end', () => {
    if (done) return
    if (totalBytes === 0) {
      done = true
      socket.end()
      return
    }
    const line = Buffer.concat(chunks).toString('utf8').replace(/\r$/, '')
    reply(handleWakeRequest(ctx, expectedToken, line))
  })
}

export function startWakeServer(ctx: DshContext): WakeServer {
  const token = randomBytes(32).toString('hex')
  let settled = false
  let closed = false
  let current: WakeAddress | undefined
  let resolveReady!: (addr: WakeAddress | undefined) => void
  const ready = new Promise<WakeAddress | undefined>(resolve => {
    resolveReady = resolve
  })

  const settle = (addr: WakeAddress | undefined) => {
    if (settled) return
    settled = true
    current = closed ? undefined : addr
    resolveReady(current)
  }

  const server = createServer(socket => handleSocket(socket, ctx, token))
  server.on('error', err => {
    logWakeError(ctx, err)
    settle(undefined)
  })
  server.on('listening', () => {
    const addr = server.address()
    if (addr && typeof addr === 'object' && typeof addr.port === 'number' && addr.port > 0) {
      settle({ port: addr.port, token })
    } else {
      settle(undefined)
    }
  })

  try {
    server.listen(0, '127.0.0.1')
    server.unref()
  } catch (err) {
    logWakeError(ctx, err)
    settle(undefined)
  }

  const close = () => {
    if (closed) return
    closed = true
    current = undefined
    settle(undefined)
    try {
      server.close()
    } catch {
      // Already closed.
    }
  }

  if (typeof ctx.effect === 'function') {
    try {
      ctx.effect(() => close)
    } catch {
      // Ignore if test context has a stubbed effect.
    }
  }

  return {
    async getAddress(): Promise<WakeAddress | undefined> {
      if (closed) return undefined
      if (!settled) await ready
      return closed ? undefined : current
    },
    close,
  }
}
