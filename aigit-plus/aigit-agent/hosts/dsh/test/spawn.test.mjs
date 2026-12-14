import assert from 'node:assert/strict'
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { spawnHookDetailed } from '../lib/spawn.js'
import { apply } from '../lib/index.js'

function writeMockAdapter(dir, recordPath, reply) {
  const adapterPath = join(dir, 'hook.cjs')
  writeFileSync(
    adapterPath,
    `#!/usr/bin/env node
const { appendFileSync } = require('node:fs')
let payload = ''
process.stdin.setEncoding('utf8')
process.stdin.on('data', chunk => { payload += chunk })
process.stdin.on('end', () => {
  appendFileSync(${JSON.stringify(recordPath)}, JSON.stringify({ argv: process.argv.slice(2), payload }) + '\\n')
  process.stdout.write(JSON.stringify(${JSON.stringify(reply)}))
})
`,
  )
  chmodSync(adapterPath, 0o755)
  return adapterPath
}

function applyBundle(t, executable) {
  const handlers = new Map()
  const disposers = []
  const ctx = {
    on(event, handler) {
      handlers.set(event, handler)
    },
    get() {
      return undefined
    },
    effect(createDisposer) {
      const dispose = createDisposer()
      if (typeof dispose === 'function') disposers.push(dispose)
    },
  }
  apply(ctx, { executable })
  t.after(() => disposers.forEach(dispose => dispose()))
  return handlers
}

test('spawns the configured standalone adapter with the native event and original payload', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'aigit-dsh-adapter-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const recordPath = join(dir, 'invocation.json')
  const adapterPath = writeMockAdapter(dir, recordPath, { action: 'context', text: 'native reply' })

  const payload = {
    hook: 'agent/created',
    dsh_event: 'agent/created',
    session_id: 'session-1',
    source: 'startup',
  }
  const outcome = await spawnHookDetailed(
    { executable: adapterPath },
    'session-start',
    payload,
    dir,
  )

  assert.deepEqual(outcome, { reply: { action: 'context', text: 'native reply' }, ok: true })
  assert.deepEqual(JSON.parse(readFileSync(recordPath, 'utf8')), {
    argv: ['hook', 'agent/created'],
    payload: JSON.stringify(payload),
  })
})

test('bundle sends each native event as both the hook argument and payload fields', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'aigit-dsh-events-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const log = join(dir, 'invocations.jsonl')
  const handlers = applyBundle(t, writeMockAdapter(dir, log, { action: 'nothing' }))
  const session = { id: 'parent', header: { cwd: dir } }
  const listeners = new Map()
  const agent = { session, ctx: { on: (name, fn) => listeners.set(name, fn) } }
  const tool = { name: 'write', callId: 'write-1', arguments: { file_path: 'a.txt' }, agent }
  const child = { runId: 'run-1', id: 'child', local: false, cwd: dir }

  await handlers.get('agent/created')({ agent })
  await handlers.get('session/event')(session, { type: 'compaction/end', data: {} })
  for (const step of [1, 2]) {
    await handlers.get('agent/pre-step')({ agent, step, turn: 1 }, async () => ({
      kind: 'enter', messages: [{ role: 'user' }],
    }))
  }
  await handlers.get('tools/pre-execute')(tool, async () => ({ kind: 'allow' }))
  await handlers.get('tools/post-execute')(tool, { isError: false }, async () => ({ kind: 'accept' }))
  await handlers.get('agent/turn-stopping')({ agent, turn: 1 })
  await handlers.get('session/event')(session, { type: 'turn/end', data: { turn: 2, reason: 'aborted' } })
  listeners.get('subagent/start')(child)
  await listeners.get('subagent/end')({ ...child, stopReason: 'completed' })
  await handlers.get('session/disposed')(session)

  const calls = readFileSync(log, 'utf8').trim().split('\n').map(line => JSON.parse(line))
  const expected = [
    'agent/created', 'compaction/end', 'agent/pre-step', 'agent/pre-step',
    'tools/pre-execute', 'tools/post-execute', 'agent/turn-stopping', 'turn/end',
    'subagent/end', 'session/disposed',
  ]
  assert.deepEqual(calls.map(call => call.argv), expected.map(event => ['hook', event]))
  const payloads = calls.map(call => JSON.parse(call.payload))
  assert.deepEqual(payloads.map(p => p.hook), expected)
  assert.deepEqual(payloads.map(p => p.dsh_event), expected)
  assert.deepEqual(payloads.filter(p => p.hook === 'agent/pre-step').map(p => p.step), [1, 2])
  const end = payloads.find(p => p.hook === 'subagent/end')
  assert.equal(end.session_id, child.id)
  assert.equal(end.subagent.root_session, session.id)
})

test('does not invoke the adapter when a native event name is absent', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'aigit-dsh-adapter-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const recordPath = join(dir, 'invocation.json')
  const adapterPath = writeMockAdapter(dir, recordPath, { action: 'nothing' })

  const outcome = await spawnHookDetailed(
    { executable: adapterPath },
    'after-tool',
    { hook: 'after-tool', tool_name: 'edit' },
    dir,
  )

  assert.deepEqual(outcome, { reply: { action: 'nothing' }, ok: false })
  assert.equal(existsSync(recordPath), false)
})

test('ordinary before-tool events do not start the adapter process', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'aigit-dsh-fast-path-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const originalLog = process.env.AIGIT_AGENT_LOG
  const originalReply = process.env.AIGIT_AGENT_REPLY
  delete process.env.AIGIT_AGENT_LOG
  delete process.env.AIGIT_AGENT_REPLY
  t.after(() => {
    if (originalLog !== undefined) process.env.AIGIT_AGENT_LOG = originalLog
    if (originalReply !== undefined) process.env.AIGIT_AGENT_REPLY = originalReply
  })

  const recordPath = join(dir, 'invocation.json')
  const adapterPath = writeMockAdapter(dir, recordPath, { action: 'nothing' })

  const handlers = applyBundle(t, adapterPath)
  const session = { id: 'session-1', header: { cwd: dir } }
  const result = await handlers.get('tools/pre-execute')(
    { name: 'read', arguments: { file_path: 'src/main.rs' }, agent: { session } },
    async () => ({ kind: 'allow' }),
  )

  assert.deepEqual(result, { kind: 'allow' })
  assert.equal(existsSync(recordPath), false)
})
