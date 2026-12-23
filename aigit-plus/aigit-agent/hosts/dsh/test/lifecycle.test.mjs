import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync, chmodSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { apply, wire } from '../lib/index.js'

function createHarness({ jobsService = undefined, agentsList = [] } = {}) {
  const handlers = new Map()
  const disposers = []
  const agents = new Map(agentsList.map(a => [a.id, a]))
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
          list() {
            return [...agents.values()]
          },
          isOwnedBy() {
            return false
          },
        }
      }
      if (key === 'jobs') return jobsService
      return undefined
    },
    effect(fn) {
      const dispose = fn()
      if (typeof dispose === 'function') disposers.push(dispose)
    },
  }
  return {
    ctx,
    handlers,
    agents,
    close() {
      for (const dispose of disposers) dispose()
    },
  }
}

function deferred() {
  let resolve
  let reject
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

test('aborted turn-stopping and post-execute still deliver hooks without AbortSignal', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const calls = []
  wire(ctx, async (hook, payload, cwd, signal) => {
    calls.push({ hook, payload, cwd, signal })
    return { action: 'nothing' }
  })

  const session = { id: 'sess-s14', header: { cwd: '/tmp' } }
  const agent = { id: 'sess-s14', session }
  const ac = new AbortController()
  ac.abort()

  await handlers.get('tools/post-execute')(
    { name: 'edit', callId: 'c1', arguments: { file_path: 'a.txt' }, agent, signal: ac.signal },
    { isError: true, value: { aborted: true } },
    async () => ({ kind: 'accept', additionalContexts: [] }),
  )

  await handlers.get('agent/turn-stopping')({ agent, turn: 1, signal: ac.signal })

  assert.equal(calls.length, 2, `expected after-tool + turn-end, got ${JSON.stringify(calls)}`)
  assert.equal(calls[0].hook, 'after-tool')
  assert.equal(calls[0].signal, undefined, 'after-tool must not receive exec.signal')
  assert.equal(calls[1].hook, 'turn-end')
  assert.equal(calls[1].payload.stop_reason, 'aborted')
  assert.equal(calls[1].signal, undefined, 'turn-end must not receive turn AbortSignal')
})

test('failed turn-stopping does not suppress fallback turn/end', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'aigit-dsh-s14-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const counterFile = join(dir, 'count.txt')
  const script = join(dir, 'fake-agent.sh')
  writeFileSync(
    script,
    `#!/bin/sh
n=0
if [ -f "${counterFile}" ]; then n=$(cat "${counterFile}"); fi
n=$((n + 1))
echo "$n" > "${counterFile}"
cat >/dev/null
if [ "$n" -eq 1 ]; then exit 1; fi
echo '{"action":"nothing"}'
`,
  )
  chmodSync(script, 0o755)

  const { ctx, handlers, close } = createHarness()
  t.after(close)
  apply(ctx, { executable: script })

  const session = { id: 'sess-s14-fallback', header: { cwd: dir } }
  const agent = { id: session.id, session }

  // First turn-end via agent/turn-stopping fails (exit 1) -> must NOT set lastStoppingTurn.
  await handlers.get('agent/turn-stopping')({ agent, turn: 3 })
  // Subsequent session/event turn/end must still run as fallback!
  await handlers.get('session/event')(session, {
    type: 'turn/end',
    data: { turn: 3, reason: { kind: 'aborted' } },
  })

  const { readFileSync } = await import('node:fs')
  const count = Number(readFileSync(counterFile, 'utf8').trim())
  assert.equal(count, 2, 'fallback turn/end must run when agent/turn-stopping failed')
})

test('concurrent turn/end and session/disposed serialize and do not resurrect disposed session', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const order = []
  const gate = deferred()
  wire(ctx, async hook => {
    order.push(`start:${hook}`)
    if (hook === 'turn-end') {
      await gate.promise
    }
    order.push(`end:${hook}`)
    return { action: 'nothing' }
  })

  const session = { id: 'sess-m15-order', header: { cwd: '/tmp' } }
  const pTurnEnd = handlers.get('session/event')(session, {
    type: 'turn/end',
    data: { turn: 1, reason: { kind: 'completed' } },
  })
  const pDisposed = handlers.get('session/disposed')(session)

  // Allow microtasks to queue both handlers before releasing turn-end.
  await Promise.resolve()
  await Promise.resolve()
  gate.resolve()
  await Promise.all([pTurnEnd, pDisposed])

  assert.deepEqual(
    order,
    ['start:turn-end', 'end:turn-end', 'start:session-end', 'end:session-end'],
    'turn-end must finish before session-end starts',
  )

  // Late turn/end arriving after session/disposed must be dropped.
  await handlers.get('session/event')(session, {
    type: 'turn/end',
    data: { turn: 2, reason: { kind: 'completed' } },
  })
  assert.equal(order.length, 4, 'late turn/end after session/disposed must not run')
})

test('concurrent local subagent turn-stopping and parent subagent/end only report once', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const turnEnds = []
  const gate = deferred()
  wire(ctx, async (hook, payload) => {
    if (hook === 'turn-end') {
      turnEnds.push(payload.dsh_event)
      if (payload.dsh_event === 'agent/turn-stopping') {
        await gate.promise
      }
    }
    return { action: 'nothing' }
  })

  const subListeners = new Map()
  const parentSession = { id: 'parent-m15', header: { cwd: '/tmp' } }
  const parentAgent = {
    id: parentSession.id,
    session: parentSession,
    ctx: {
      on(event, fn) {
        subListeners.set(event, fn)
        return () => subListeners.delete(event)
      },
    },
  }
  const childSession = {
    id: 'child-m15',
    header: { cwd: '/tmp', origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
  }
  const childAgent = { id: childSession.id, session: childSession }

  await handlers.get('agent/created')({ agent: parentAgent, source: 'startup' })
  subListeners.get('subagent/start')({ runId: 'r1', id: childSession.id, local: true })

  const pStopping = handlers.get('agent/turn-stopping')({ agent: childAgent, turn: 1 })
  await Promise.resolve()
  const pSubEnd = subListeners.get('subagent/end')({
    runId: 'r1',
    id: childSession.id,
    local: true,
    stopReason: 'completed',
  })
  gate.resolve()
  await Promise.all([pStopping, pSubEnd])

  assert.deepEqual(turnEnds, ['agent/turn-stopping'], 'subagent/end must be deduplicated while turn-stopping is in flight')
})

test('missing jobs service reports active_jobs=0 while throwing jobs.list reports null', async t => {
  const hMissing = createHarness({ jobsService: undefined })
  t.after(hMissing.close)
  const missingPayloads = []
  wire(hMissing.ctx, async (_hook, payload) => {
    missingPayloads.push(payload)
    return { action: 'nothing' }
  })
  const session = { id: 'sess-l07', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }
  await hMissing.handlers.get('agent/turn-stopping')({ agent, turn: 1 })
  assert.equal(missingPayloads[0].active_jobs, 0, 'unloaded jobs service must report 0')

  const hBroken = createHarness({
    jobsService: {
      list() {
        throw new Error('boom')
      },
    },
  })
  t.after(hBroken.close)
  const brokenPayloads = []
  wire(hBroken.ctx, async (_hook, payload) => {
    brokenPayloads.push(payload)
    return { action: 'nothing' }
  })
  await hBroken.handlers.get('agent/turn-stopping')({ agent, turn: 1 })
  assert.equal(brokenPayloads[0].active_jobs, null, 'throwing jobs.list must report null')
})

test('tools/pre-execute forwards holds and write intents and injects context', async t => {
  const savedLog = process.env.AIGIT_AGENT_LOG
  const savedReply = process.env.AIGIT_AGENT_REPLY
  delete process.env.AIGIT_AGENT_LOG
  delete process.env.AIGIT_AGENT_REPLY
  t.after(() => {
    if (savedLog !== undefined) process.env.AIGIT_AGENT_LOG = savedLog
    if (savedReply !== undefined) process.env.AIGIT_AGENT_REPLY = savedReply
  })

  const { ctx, handlers, close } = createHarness()
  t.after(close)
  const seenTools = []
  const injected = []
  wire(ctx, async (hook, payload) => {
    if (hook === 'before-tool') seenTools.push(payload.tool_name)
    if (payload.tool_name === 'edit') return { action: 'context', text: 'new source' }
    return { action: 'nothing' }
  })

  const session = { id: 'sess-pre', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session, inject: message => injected.push(message) }
  const preTool = handlers.get('tools/pre-execute')

  for (const [name, args] of [
    ['read', { file_path: 'a.txt' }],
    ['edit', { file_path: 'a.txt' }],
    ['str_replace_editor', { command: 'view', path: 'a.txt' }],
    ['str_replace_editor', { command: 'insert', path: 'a.txt' }],
    ['write', { file_path: 'a.txt' }],
    ['bash', { command: 'cargo test' }],
    ['pwsh', { command: 'Get-ChildItem' }],
    ['terminal_send', { text: 'ls\n' }],
    ['run_code', { code: '1+1' }],
    ['apply_patch', { patch: '' }],
    ['subagent_custom', {}],
    ['custom_bg', { run_in_background: true }],
  ]) {
    await preTool({ name, callId: `c-${name}`, arguments: args, agent }, async () => ({ kind: 'allow' }))
  }

  assert.equal(injected.length, 1)
  assert.match(JSON.stringify(injected), /new source/)
  assert.deepEqual(seenTools, [
    'edit',
    'str_replace_editor',
    'write',
    'bash',
    'pwsh',
    'terminal_send',
    'run_code',
    'apply_patch',
    'custom_bg',
  ])
})

test('tools/pre-execute returns deny decision when before-tool replies deny', async t => {
  const savedLog = process.env.AIGIT_AGENT_LOG
  const savedReply = process.env.AIGIT_AGENT_REPLY
  delete process.env.AIGIT_AGENT_LOG
  delete process.env.AIGIT_AGENT_REPLY
  t.after(() => {
    if (savedLog !== undefined) process.env.AIGIT_AGENT_LOG = savedLog
    if (savedReply !== undefined) process.env.AIGIT_AGENT_REPLY = savedReply
  })

  const { ctx, handlers, close } = createHarness()
  t.after(close)
  wire(ctx, async (hook, payload) => {
    if (hook === 'before-tool' && payload.tool_name === 'write') {
      return { action: 'deny', reason: '请先读一遍再写' }
    }
    return { action: 'nothing' }
  })

  const session = { id: 'sess-pre-deny', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }
  const res = await handlers.get('tools/pre-execute')(
    { name: 'write', callId: 'c-write', arguments: { file_path: 'f.txt' }, agent },
    async () => ({ kind: 'allow' }),
  )
  assert.deepEqual(res, { kind: 'deny', reason: '请先读一遍再写' })
})

test('same-tick local subagent turn-stopping and parent subagent/end deduplicate', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const turnEnds = []
  wire(ctx, async (hook, payload) => {
    if (hook === 'turn-end') turnEnds.push(payload.dsh_event)
    return { action: 'nothing' }
  })

  const subListeners = new Map()
  const parentSession = { id: 'parent-m04-tick', header: { cwd: '/tmp' } }
  const parentAgent = {
    id: parentSession.id,
    session: parentSession,
    ctx: {
      on(event, fn) {
        subListeners.set(event, fn)
        return () => subListeners.delete(event)
      },
    },
  }
  const childSession = {
    id: 'child-m04-tick',
    header: { cwd: '/tmp', origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
  }
  const childAgent = { id: childSession.id, session: childSession }

  await handlers.get('agent/created')({ agent: parentAgent, source: 'startup' })
  subListeners.get('subagent/start')({ runId: 'r-tick', id: childSession.id, local: true })

  // Fire BOTH in the exact same tick (no `await Promise.resolve()` in between).
  const pStopping = handlers.get('agent/turn-stopping')({ agent: childAgent, turn: 1 })
  const pSubEnd = subListeners.get('subagent/end')({
    runId: 'r-tick',
    id: childSession.id,
    local: true,
    stopReason: 'completed',
  })
  await Promise.all([pStopping, pSubEnd])

  assert.deepEqual(
    turnEnds,
    ['agent/turn-stopping'],
    `M-04(1): same-tick turn-stopping + subagent/end must emit turn-end only once, got ${JSON.stringify(turnEnds)}`,
  )
})

test('tools/post-execute serializes with session/disposed and drops late tool hooks', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const order = []
  const gate = deferred()
  wire(ctx, async hook => {
    order.push(`start:${hook}`)
    if (hook === 'after-tool') await gate.promise
    order.push(`end:${hook}`)
    return { action: 'nothing' }
  })

  const session = { id: 'sess-m04-tools', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }
  const pAfter = handlers.get('tools/post-execute')(
    { name: 'bash', callId: 'c1', arguments: { command: 'ls' }, agent },
    { isError: false, value: { kind: 'foreground', exitCode: 0 } },
    async () => ({ kind: 'accept', additionalContexts: [] }),
  )
  await Promise.resolve()
  const pDisposed = handlers.get('session/disposed')(session)
  await Promise.resolve()
  gate.resolve()
  await Promise.all([pAfter, pDisposed])

  assert.deepEqual(
    order,
    ['start:after-tool', 'end:after-tool', 'start:session-end', 'end:session-end'],
    `M-04(2): after-tool must finish before session-end starts, got ${JSON.stringify(order)}`,
  )

  // Late tools/pre-execute and tools/post-execute after session/disposed must be ignored.
  await handlers.get('tools/pre-execute')(
    { name: 'bash', callId: 'c2', arguments: { command: 'ls' }, agent },
    async () => ({ kind: 'allow' }),
  )
  await handlers.get('tools/post-execute')(
    { name: 'bash', callId: 'c2', arguments: { command: 'ls' }, agent },
    { isError: false, value: { kind: 'foreground', exitCode: 0 } },
    async () => ({ kind: 'accept', additionalContexts: [] }),
  )
  assert.equal(order.length, 4, 'M-04(2): late tool hooks after session/disposed must not run')
})

test('downstream deny in tools/pre-execute skips before-tool hook', async t => {
  const savedLog = process.env.AIGIT_AGENT_LOG
  const savedReply = process.env.AIGIT_AGENT_REPLY
  delete process.env.AIGIT_AGENT_LOG
  delete process.env.AIGIT_AGENT_REPLY
  t.after(() => {
    if (savedLog !== undefined) process.env.AIGIT_AGENT_LOG = savedLog
    if (savedReply !== undefined) process.env.AIGIT_AGENT_REPLY = savedReply
  })

  const { ctx, handlers, close } = createHarness()
  t.after(close)
  const hooks = []
  wire(ctx, async (hook, payload) => {
    hooks.push(`${hook}:${payload.tool_name}`)
    return { action: 'nothing' }
  })

  const session = { id: 'sess-m04-deny', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }
  const res = await handlers.get('tools/pre-execute')(
    { name: 'bash', callId: 'c-deny', arguments: { command: 'rm -rf /' }, agent },
    async () => ({ kind: 'deny', reason: 'forbidden' }),
  )
  assert.equal(res.kind, 'deny')
  assert.deepEqual(hooks, [], `M-04(3): denied tool must not trigger before-tool: ${JSON.stringify(hooks)}`)
})

test('subagent/end retains cached standalone child cwd after child agent is removed', async t => {
  const { ctx, handlers, agents, close } = createHarness()
  t.after(close)

  const sent = []
  wire(ctx, async (hook, payload, cwd) => {
    if (hook === 'turn-end') sent.push({ payload, cwd })
    return { action: 'nothing' }
  })

  const subListeners = new Map()
  const parentSession = { id: 'parent-m04-cwd', header: { cwd: '/work/parent' } }
  const parentAgent = {
    id: parentSession.id,
    session: parentSession,
    ctx: {
      on(event, fn) {
        subListeners.set(event, fn)
        return () => subListeners.delete(event)
      },
    },
  }
  const childSession = {
    id: 'child-m04-cwd',
    header: { cwd: '/work/child-wt', origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
  }
  const childAgent = { id: childSession.id, session: childSession }
  agents.set(childAgent.id, childAgent)

  await handlers.get('agent/created')({ agent: parentAgent, source: 'startup' })
  subListeners.get('subagent/start')({ runId: 'r-cwd', id: childSession.id, local: false })

  // Child agent is removed from `agents` registry BEFORE `subagent/end` fires.
  agents.delete(childAgent.id)
  await subListeners.get('subagent/end')({
    runId: 'r-cwd',
    id: childSession.id,
    local: false,
    stopReason: 'completed',
  })

  assert.equal(sent.length, 1)
  assert.equal(
    sent[0].payload.cwd,
    '/work/child-wt',
    `M-04(4): subagent/end payload.cwd must keep child worktree, got ${JSON.stringify(sent[0])}`,
  )
  assert.equal(
    sent[0].cwd,
    '/work/child-wt',
    `M-04(4): subagent/end spawnCwd must keep child worktree, got ${JSON.stringify(sent[0])}`,
  )
})
