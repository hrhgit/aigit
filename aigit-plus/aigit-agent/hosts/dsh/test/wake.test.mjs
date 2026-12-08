import assert from 'node:assert/strict'
import { createConnection } from 'node:net'
import test from 'node:test'
import { wire } from '../lib/index.js'

function sendLine(port, raw) {
  return new Promise((resolve, reject) => {
    const sock = createConnection({ host: '127.0.0.1', port })
    let buf = ''
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      try {
        resolve(JSON.parse(buf.trim()))
      } catch (err) {
        reject(new Error(`invalid response ${JSON.stringify(buf)}: ${err}`))
      }
    }
    sock.setEncoding('utf8')
    sock.on('data', chunk => {
      buf += chunk
    })
    sock.on('error', err => {
      if (buf.includes('\n')) return finish()
      if (!settled) {
        settled = true
        reject(err)
      }
    })
    sock.on('end', finish)
    sock.on('close', () => {
      if (buf.length > 0) finish()
    })
    sock.write(raw)
  })
}

async function setupBridge() {
  const handlers = new Map()
  const disposers = []
  const agents = new Map()
  const payloads = []
  const ctx = {
    on(event, fn) {
      handlers.set(event, fn)
    },
    get(key) {
      if (key === 'agents') {
        return {
          get(id) {
            return agents.get(id)
          },
        }
      }
      return undefined
    },
    effect(fn) {
      const dispose = fn()
      if (typeof dispose === 'function') disposers.push(dispose)
    },
  }

  wire(ctx, async (_hook, payload) => {
    payloads.push(payload)
    return { action: 'nothing' }
  })

  const followups = []
  const idleAgent = {
    id: 'session-idle',
    status: 'idle',
    session: { id: 'session-idle', header: { cwd: '/tmp' } },
    followup(msg) {
      followups.push(msg)
    },
  }
  const busyAgent = {
    id: 'session-busy',
    status: 'running',
    session: { id: 'session-busy', header: { cwd: '/tmp' } },
    followup(msg) {
      followups.push(msg)
    },
  }
  agents.set('session-idle', idleAgent)
  agents.set('session-busy', busyAgent)

  await handlers.get('agent/created')({ agent: idleAgent, source: 'startup' })
  assert.equal(payloads.length, 1)
  const wake = payloads[0].aigit_wake
  assert.equal(typeof wake?.port, 'number')
  assert.ok(wake.port > 0)
  assert.equal(typeof wake?.token, 'string')
  assert.equal(wake.token.length, 64)

  return {
    wake,
    followups,
    close() {
      for (const dispose of disposers) dispose()
    },
  }
}

test('wake server validates token, JSON, session, busy state, size limit, and calls followup when idle', async t => {
  const { wake, followups, close } = await setupBridge()
  t.after(close)

  const badJson = await sendLine(wake.port, 'not-json\n')
  assert.equal(badJson.ok, false)
  assert.ok(badJson.why.length > 0)

  const badToken = await sendLine(
    wake.port,
    JSON.stringify({ token: '0'.repeat(64), session: 'session-idle', text: 'hi' }) + '\n',
  )
  assert.equal(badToken.ok, false)
  assert.ok(badToken.why.includes('口令'))
  assert.equal(followups.length, 0)

  const missing = await sendLine(
    wake.port,
    JSON.stringify({ token: wake.token, session: 'session-gone', text: 'hi' }) + '\n',
  )
  assert.equal(missing.ok, false)
  assert.ok(missing.why.includes('会话'))
  assert.equal(followups.length, 0)

  const busy = await sendLine(
    wake.port,
    JSON.stringify({ token: wake.token, session: 'session-busy', text: 'hi' }) + '\n',
  )
  assert.equal(busy.ok, false)
  assert.ok(busy.why.includes('忙'))
  assert.equal(followups.length, 0)

  const ok = await sendLine(
    wake.port,
    JSON.stringify({ token: wake.token, session: 'session-idle', text: 'aigit 转交：修一下' }) + '\n',
  )
  assert.deepEqual(ok, { ok: true })
  assert.equal(followups.length, 1)
  assert.equal(typeof followups[0].id, 'string')
  assert.ok(followups[0].id.length > 0)
  assert.equal(followups[0].role, 'user')
  assert.deepEqual(followups[0].content, [{ type: 'text', text: 'aigit 转交：修一下' }])
  assert.deepEqual(followups[0].source, { kind: 'aigit' })

  const big = await sendLine(
    wake.port,
    JSON.stringify({ token: wake.token, session: 'session-idle', text: 'x'.repeat(1024 * 1024 + 64) }) + '\n',
  )
  assert.equal(big.ok, false)
  assert.ok(big.why.includes('1 MiB'))
  assert.equal(followups.length, 1)
})
