import assert from 'node:assert/strict'
import test from 'node:test'
import { summarizeToolResult, wire } from '../lib/index.js'
import { buildSubagent, buildSubagentEndPayload, resolveCwd, resolveSubagentParent } from '../lib/payload.js'

function createHarness({ workingDirectory = undefined, agentsList = [] } = {}) {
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
      if (key === 'workingDirectory') return workingDirectory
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

test('tools/post-execute creates accept object when downstream is undefined and logs on non-object', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  wire(ctx, async () => ({ action: 'context', text: 'important reminder' }))
  const session = { id: 'sess-post', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }
  const postTool = handlers.get('tools/post-execute')

  // 1. downstream === undefined -> synthesize `{ kind: 'accept', additionalContexts: [msg] }`
  const resUndef = await postTool(
    { name: 'edit', callId: 'c1', arguments: { file_path: 'a.rs' }, agent },
    { isError: false, value: {} },
    async () => undefined,
  )
  assert.equal(resUndef.kind, 'accept')
  assert.equal(resUndef.additionalContexts.length, 1)
  assert.equal(resUndef.additionalContexts[0].content[0].text, 'important reminder')

  // 2. non-object downstream -> preserved as-is, logs diagnostic to stderr without throwing
  const logged = []
  const origError = console.error
  console.error = (...args) => logged.push(args.join(' '))
  t.after(() => {
    console.error = origError
  })
  const resPrim = await postTool(
    { name: 'edit', callId: 'c2', arguments: { file_path: 'a.rs' }, agent },
    { isError: false, value: {} },
    async () => 'primitive-downstream',
  )
  assert.equal(resPrim, 'primitive-downstream')
  assert.equal(logged.length, 1)
  assert.match(logged[0], /non-object downstream/)
})

test('compaction/end treats error:null as success and non-null error as failure', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const hooks = []
  wire(ctx, async (hook, payload) => {
    hooks.push({ hook, dsh_event: payload.dsh_event })
    return { action: 'nothing' }
  })
  const session = { id: 'sess-compact', header: { cwd: '/tmp' } }
  const onEvent = handlers.get('session/event')

  await onEvent(session, { type: 'compaction/end', data: { error: null } })
  await onEvent(session, { type: 'compaction/end', data: {} })
  await onEvent(session, { type: 'compaction/end', data: { error: 'failed' } })

  assert.equal(hooks.length, 2, `expected error:null and omitted error to emit: ${JSON.stringify(hooks)}`)
  assert.equal(hooks[0].hook, 'session-start')
  assert.equal(hooks[1].hook, 'session-start')
})

test('turn/end does not re-emit after successful turn-stopping and forwards unknown raw when unpaired', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const turnEnds = []
  wire(ctx, async (hook, payload) => {
    if (hook === 'turn-end') turnEnds.push({ event: payload.dsh_event, reason: payload.stop_reason })
    return { action: 'nothing' }
  })

  // Session without seq/eventAt -> inferOpenTurnStopReason returns 'unknown'
  const session = { id: 'sess-unknown', header: { cwd: '/tmp' } }
  const agent = { id: session.id, session }

  await handlers.get('agent/turn-stopping')({ agent, turn: 1 })
  await handlers.get('session/event')(session, {
    type: 'turn/end',
    data: { turn: 1, reason: 'unknown' },
  })
  assert.deepEqual(turnEnds, [{ event: 'agent/turn-stopping', reason: 'unknown' }])

  // Unpaired turn/end with 'unknown' forwards raw to Rust.
  await handlers.get('session/event')(session, {
    type: 'turn/end',
    data: { turn: 2, reason: 'unknown' },
  })
  assert.deepEqual(turnEnds, [
    { event: 'agent/turn-stopping', reason: 'unknown' },
    { event: 'turn/end', reason: 'unknown' },
  ])
})

test('parent_is_root uses one shared rule across buildSubagent and buildSubagentEndPayload', async t => {
  const rootSession = { id: 'root-1', header: { cwd: '/work' } }
  const rootAgent = { id: 'root-1', session: rootSession }
  const subParentSession = {
    id: 'sub-1',
    header: { cwd: '/work', origin: 'subagent', parentSession: 'root-1', delegationDepth: 1 },
  }
  const subParentAgent = { id: 'sub-1', session: subParentSession }

  // Child missing delegationDepth whose parent is root -> parent_is_root: true in BOTH builders.
  const childNoDepth = {
    id: 'child-nd',
    header: { cwd: '/work', origin: 'subagent', parentSession: 'root-1' },
  }
  const childNoDepthAgent = { id: 'child-nd', session: childNoDepth }
  const { ctx, handlers, close } = createHarness({
    agentsList: [rootAgent, subParentAgent, childNoDepthAgent],
  })
  t.after(close)

  const direct = buildSubagent(childNoDepth, rootSession)
  assert.equal(direct.parent_is_root, true)
  assert.equal(direct.root_session, 'root-1')
  assert.equal(direct.parent, undefined)

  const stateOf = () => ({
    continuedFallback: false,
    disposed: false,
    lifecycleTail: Promise.resolve(),
    subagents: new Map(),
    subagentListenersAttached: false,
  })
  const { payload } = buildSubagentEndPayload(
    ctx,
    rootAgent,
    stateOf(rootSession),
    stateOf,
    { stopReason: 'completed' },
    childNoDepth.id,
  )
  assert.equal(payload.subagent.parent_is_root, true)
  assert.equal(payload.subagent.root_session, 'root-1')
  assert.equal(payload.subagent.parent, undefined)

  // Also verify hook basePayload resolves parent_is_root via ctx.get('agents') when depth is missing.
  const sent = []
  wire(ctx, async (_hook, p) => {
    sent.push(p)
    return { action: 'nothing' }
  })
  await handlers.get('tools/post-execute')(
    { name: 'read', callId: 'c1', arguments: { file_path: 'a.rs' }, agent: childNoDepthAgent },
    { isError: false, value: {} },
    async () => ({ kind: 'accept', additionalContexts: [] }),
  )
  assert.equal(sent[0].subagent.parent_is_root, true)
  assert.equal(sent[0].subagent.root_session, 'root-1')
  assert.equal(sent[0].subagent.parent, undefined)

  // Child missing delegationDepth whose parent is a subagent -> parent: 'sub-1', no parent_is_root.
  const grandChild = {
    id: 'grand-nd',
    header: { cwd: '/work', origin: 'subagent', parentSession: 'sub-1' },
  }
  const grandDirect = buildSubagent(grandChild, subParentSession)
  assert.equal(grandDirect.parent, 'sub-1')
  assert.equal(grandDirect.parent_is_root, undefined)
  assert.equal(grandDirect.root_session, undefined)
})

test('only a proven direct root gives a root session ID', () => {
  const parent = (depth, id, observed) => resolveSubagentParent(
    { id: 'child', header: { origin: 'subagent', delegationDepth: depth, parentSession: id } },
    observed,
  )
  assert.deepEqual(parent(1, 'root'), { parent_is_root: true, root_session: 'root' })
  assert.deepEqual(parent(1, undefined), { parent_is_root: true })
  assert.deepEqual(parent(2, 'sub'), { parent: 'sub' })
  assert.deepEqual(parent(undefined, 'unknown'), {})
  for (const bad of ['', '  ', ' child ', 'child', 'sub\nid', 'x\0y']) {
    for (const depth of [1, 2, undefined]) assert.deepEqual(parent(depth, bad, { id: 'root' }), {})
    assert.deepEqual(parent(1, bad), {})
  }
  for (const depth of [0, -1, 1.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1, '1', null]) {
    assert.deepEqual(parent(depth, 'root', { id: 'root' }), {})
  }
  assert.deepEqual(parent(1, 'root', { id: 'other' }), {})
  assert.deepEqual(parent(2, 'root', { id: 'root' }), {})
  assert.deepEqual(parent(1, 'sub', { id: 'sub', header: { origin: 'subagent' } }), {})
  assert.deepEqual(parent(undefined, undefined, { id: 'child' }), {})
})

test('summarizeToolResult omits the 12 unread fields', () => {
  const res = summarizeToolResult('apply_patch', {
    isError: false,
    value: {
      kind: 'foreground',
      exitCode: 0,
      signal: 'SIGTERM',
      timedOut: false,
      aborted: false,
      stopped: null,
      timeoutMs: 5000,
      jobId: 'j1',
      runId: 'r1',
      subagentId: 's1',
      cwd: '/tmp/work',
      sandbox: { denied: false },
      waitReason: 'exit',
      sessionStatus: { kind: 'exited', exitCode: 0, signal: null },
      phase: 'commit',
      cancelled: false,
      affectedPaths: ['a.rs'],
      operations: [
        { index: 0, kind: 'update', path: 'a.rs', destination: 'b.rs', status: 'completed', code: 0 },
      ],
    },
    meta: {
      kind: 'foreground',
      exitCode: 0,
      signal: 'SIGINT',
      cwd: '/tmp/work',
      timedOut: false,
    },
  })

  for (const dropped of ['signal', 'timeoutMs', 'jobId', 'runId', 'subagentId', 'cwd', 'affectedPaths']) {
    assert.equal(dropped in res.value, false, `value must not include unread field ${dropped}`)
  }
  assert.deepEqual(res.value.operations, [{ status: 'completed' }])
  assert.equal('signal' in res.meta, false)
  assert.equal('cwd' in res.meta, false)
  assert.equal(res.value.exitCode, 0)
  assert.equal(res.value.phase, 'commit')
})

test('resolveCwd calls workingDirectory.get even when state.cwd and header.cwd are absent', () => {
  const { ctx, close } = createHarness({
    workingDirectory: {
      get(session) {
        return session?.id === 'sess-live' ? '/work/from-projection' : undefined
      },
    },
  })
  try {
    const emptyState = {
      continuedFallback: false,
      disposed: false,
      lifecycleTail: Promise.resolve(),
      subagents: new Map(),
      subagentListenersAttached: false,
    }
    const cwd = resolveCwd(ctx, { id: 'sess-live', header: {} }, emptyState)
    assert.equal(cwd, '/work/from-projection')
  } finally {
    close()
  }
})

test('subagents 512 limit refreshes LRU order and evicts only ended subagents', async t => {
  const { ctx, handlers, agents, close } = createHarness()
  t.after(close)

  const sent = []
  wire(ctx, async (hook, payload, cwd) => {
    if (hook === 'turn-end') sent.push({ id: payload.session_id, cwd })
    return { action: 'nothing' }
  })

  const subListeners = new Map()
  const parentSession = { id: 'parent-lru', header: { cwd: '/work/parent' } }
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
  await handlers.get('agent/created')({ agent: parentAgent, source: 'startup' })

  // Start 515 LIVE subagents (all running). Oldest live subagent `sub-0` must NOT be evicted!
  for (let i = 0; i < 515; i += 1) {
    const id = `sub-live-${i}`
    const sess = {
      id,
      header: { cwd: `/work/sub-${i}`, origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
    }
    agents.set(id, { id, status: 'running', session: sess })
    subListeners.get('subagent/start')({ runId: `run-${i}`, id, local: false })
  }

  // Remove `sub-live-0` from `agents` before `subagent/end`: its cached cwd MUST still be present!
  agents.delete('sub-live-0')
  await subListeners.get('subagent/end')({
    runId: 'run-0',
    id: 'sub-live-0',
    local: false,
    stopReason: 'completed',
  })
  assert.equal(sent.length, 1)
  assert.equal(sent[0].id, 'sub-live-0')
  assert.equal(sent[0].cwd, '/work/sub-0', 'live subagent #0 must not have been evicted past 512')
})

test('subagents 512 limit refreshes LRU recency on update and evicts oldest ended entry', async t => {
  const { ctx, handlers, close } = createHarness()
  t.after(close)

  const sent = []
  wire(ctx, async (hook, payload, cwd) => {
    if (hook === 'turn-end') sent.push({ id: payload.session_id, cwd })
    return { action: 'nothing' }
  })

  const subListeners = new Map()
  const parentSession = { id: 'parent-lru-ended', header: { cwd: '/work/parent' } }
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
  await handlers.get('agent/created')({ agent: parentAgent, source: 'startup' })

  // Create 512 disposed (ended) subagents, refresh the oldest (`sub-ended-0`) so it becomes
  // most-recently-used, then add 2 more ended subagents: `sub-ended-1` is evicted, `sub-ended-0` survives!
  const endedSessions = []
  for (let i = 0; i < 512; i += 1) {
    const id = `sub-ended-${i}`
    const sess = {
      id,
      header: { cwd: `/work/ended-${i}`, origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
    }
    endedSessions.push(sess)
    await handlers.get('session/event')(sess, {
      type: 'working-directory/change',
      data: { cwd: `/work/ended-${i}` },
    })
    await handlers.get('session/disposed')(sess)
  }
  // Refresh `sub-ended-0` recency in subagentCwds before adding new entries.
  await handlers.get('session/event')(endedSessions[0], {
    type: 'working-directory/change',
    data: { cwd: '/work/ended-0-refreshed' },
  })
  for (let i = 512; i < 514; i += 1) {
    const sess = {
      id: `sub-ended-${i}`,
      header: { cwd: `/work/ended-${i}`, origin: 'subagent', parentSession: parentSession.id, delegationDepth: 1 },
    }
    await handlers.get('session/event')(sess, {
      type: 'working-directory/change',
      data: { cwd: `/work/ended-${i}` },
    })
    await handlers.get('session/disposed')(sess)
  }

  // Fire subagent/end for refreshed `sub-ended-0` -> its refreshed cwd must still be cached!
  await subListeners.get('subagent/end')({
    runId: 'run-e0',
    id: 'sub-ended-0',
    local: false,
    stopReason: 'completed',
  })
  const e0 = sent.find(s => s.id === 'sub-ended-0')
  assert.equal(e0.cwd, '/work/ended-0-refreshed', 'recently updated ended subagent must survive LRU eviction')

  // Fire subagent/end for unrefreshed oldest `sub-ended-1` -> evicted from cache, falls back to parent spawnCwd.
  await subListeners.get('subagent/end')({
    runId: 'run-e1',
    id: 'sub-ended-1',
    local: false,
    stopReason: 'completed',
  })
  const e1 = sent.find(s => s.id === 'sub-ended-1')
  assert.equal(e1.cwd, '/work/parent', 'oldest unrefreshed ended subagent should have been evicted')
})
