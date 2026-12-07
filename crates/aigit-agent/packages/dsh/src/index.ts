// Runtime imports use only Node.js built-ins so the bundle works offline in
// every dsh profile (headless, web, acp, sdk, sdk-minimal, desktop) and under
// --patch or standalone Node tests without external runtime dependencies.
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { existsSync } from 'node:fs'

export const name = 'aigit-agent'
export const inject = ['tools', 'sessions']

export interface AigitDshConfig {
  /** Path or name of the aigit-agent executable; defaults to `aigit-agent` on PATH. */
  executable?: string
  /** Timeout in milliseconds for ordinary hooks; defaults to 10000. */
  timeoutMs?: number
  /** Timeout in milliseconds for `turn-end` (which may wait for landing); defaults to 30000. */
  turnEndTimeoutMs?: number
}

export interface DshUserMessage {
  id: string
  role: 'user'
  content: { type: 'text'; text: string }[]
  source: { kind: string }
}

export type HookReply =
  | { action: 'nothing' }
  | { action: 'deny'; reason: string }
  | { action: 'context'; text: string }
  | { action: 'continue'; reason: string }

export type HookCaller = (
  hook: string,
  payload: Record<string, unknown>,
  cwd: string | undefined,
  signal?: AbortSignal,
) => HookReply | Promise<HookReply>

export interface DshSession {
  id?: string
  header?: {
    cwd?: string
    origin?: string
    agentPreset?: string
  }
  seq?: number
  eventAt?: (seq: number) => { type?: string; data?: unknown } | undefined
}

export interface DshAgent {
  id?: string
  status?: string
  session: DshSession
  ctx?: {
    on?: (event: string, listener: (...args: any[]) => unknown) => () => void
  }
  inject?: (message: DshUserMessage) => void
  steer?: (message: DshUserMessage) => void
}

export interface DshContext {
  on: (event: string, listener: (...args: any[]) => unknown) => unknown
  get?: (key: string) => any
}

interface TrackedSubagent {
  id: string
  local: boolean
}

interface SessionState {
  cwd?: string
  continuedTurn?: number
  continuedFallback: boolean
  lastStoppingTurn?: number
  subagents: Map<string, TrackedSubagent>
  subagentListenersAttached: boolean
}

const NOTHING: HookReply = { action: 'nothing' }
const DEFAULT_TIMEOUT_MS = 10_000
const DEFAULT_TURN_END_TIMEOUT_MS = 30_000
const PERSISTENT_STATUS_TAIL_CHARS = 256

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function createAigitMessage(text: string): DshUserMessage {
  return {
    id: randomUUID(),
    role: 'user',
    content: [{ type: 'text', text }],
    source: { kind: 'aigit' },
  }
}

function attachSubagentTracking(agent: DshAgent, state: SessionState): void {
  if (state.subagentListenersAttached || typeof agent.ctx?.on !== 'function') return
  state.subagentListenersAttached = true
  agent.ctx.on('subagent/start', (info: unknown) => {
    if (!isRecord(info) || typeof info.runId !== 'string' || typeof info.id !== 'string') return
    state.subagents.set(info.runId, { id: info.id, local: info.local === true })
  })
  agent.ctx.on('subagent/end', (info: unknown) => {
    if (!isRecord(info) || typeof info.runId !== 'string') return
    state.subagents.delete(info.runId)
  })
}

function resolveCwd(ctx: DshContext, session: DshSession | undefined, state: SessionState): string | undefined {
  const headerCwd = typeof session?.header?.cwd === 'string' && session.header.cwd.length > 0
    ? session.header.cwd
    : undefined
  const known = state.cwd ?? headerCwd
  if (known === undefined) return undefined
  const wd = ctx.get?.('workingDirectory')
  if (wd && typeof wd.get === 'function') {
    try {
      const current = wd.get(session)
      if (typeof current === 'string' && current.length > 0) return current
    } catch {
      // Fall back to tracked session directory when projection is not ready.
    }
  }
  return known
}

function countActiveJobs(ctx: DshContext, sessionId: string | undefined): number | null {
  if (!sessionId) return null
  try {
    const list = ctx.get?.('jobs')?.list(sessionId)
    if (!Array.isArray(list)) return null
    return list.filter(
      (job: unknown) =>
        isRecord(job) && job.owner === sessionId && (job.status === 'running' || job.status === 'stopping'),
    ).length
  } catch {
    return null
  }
}

function countActiveSubagents(ctx: DshContext, agent: DshAgent | undefined, state: SessionState): number | null {
  if (!agent || !state.subagentListenersAttached) return null
  try {
    const agents = ctx.get?.('agents')
    if (!agents) return null
    const active = new Set<string>()
    for (const entry of state.subagents.values()) {
      if (!entry.local || agents.get(entry.id)?.status === 'running') active.add(entry.id)
    }
    for (const child of agents.list()) {
      if (child.status === 'running' && agents.isOwnedBy(child.id, agent)) active.add(child.id)
    }
    return active.size
  } catch {
    return null
  }
}

function inferOpenTurnStopReason(session: DshSession | undefined, turn: number | undefined): string {
  if (!session || typeof session.seq !== 'number' || typeof session.eventAt !== 'function') {
    return 'unknown'
  }
  for (let seq = session.seq - 1; seq >= 0; seq -= 1) {
    const event = session.eventAt(seq)
    if (!event) continue
    if (event.type === 'turn/start') {
      if (turn === undefined || (isRecord(event.data) && event.data.turn === turn)) break
    }
    if (event.type === 'assistant/message' && isRecord(event.data)) {
      if (turn !== undefined && event.data.turn !== turn) continue
      const stream = event.data.stream
      if (Array.isArray(stream)) {
        for (let i = stream.length - 1; i >= 0; i -= 1) {
          const item = stream[i]
          const chunk = isRecord(item) && isRecord(item.chunk) ? item.chunk : item
          if (
            isRecord(chunk) &&
            chunk.type === 'finish' &&
            isRecord(chunk.reason) &&
            chunk.reason.kind === 'max-tokens'
          ) {
            return 'max-tokens'
          }
        }
      }
    }
  }
  return 'completed'
}

export function summarizeToolResult(
  toolName: string,
  result: unknown,
  downstream?: unknown,
): Record<string, unknown> {
  const blocked = isRecord(downstream) && downstream.kind === 'block'
  const isError = blocked || (isRecord(result) && result.isError === true)
  const summary: Record<string, unknown> = { is_error: isError }
  if (!isRecord(result)) return summary

  const val = result.value
  if (isRecord(val)) {
    const picked: Record<string, unknown> = {}
    for (const key of [
      'kind',
      'exitCode',
      'signal',
      'timedOut',
      'aborted',
      'stopped',
      'timeoutMs',
      'jobId',
      'runId',
      'subagentId',
      'cwd',
      'sandbox',
      'waitReason',
      'sessionStatus',
      'phase',
      'cancelled',
      'affectedPaths',
    ]) {
      if (val[key] !== undefined) picked[key] = val[key]
    }
    if (Array.isArray(val.operations)) {
      picked.operations = val.operations.filter(isRecord).map(op => ({
        ...(op.index !== undefined ? { index: op.index } : {}),
        ...(op.kind !== undefined ? { kind: op.kind } : {}),
        ...(op.path !== undefined ? { path: op.path } : {}),
        ...(op.destination !== undefined ? { destination: op.destination } : {}),
        ...(op.status !== undefined ? { status: op.status } : {}),
        ...(op.code !== undefined ? { code: op.code } : {}),
      }))
    }
    summary.value = picked
  } else if (typeof val === 'string' && (toolName === 'bash' || toolName === 'pwsh')) {
    summary.status_tail = val.slice(-PERSISTENT_STATUS_TAIL_CHARS)
  }

  if (isRecord(result.meta)) {
    const metaPicked: Record<string, unknown> = {}
    for (const key of ['kind', 'exitCode', 'signal', 'timedOut', 'aborted', 'stopped', 'cwd']) {
      if (result.meta[key] !== undefined) metaPicked[key] = result.meta[key]
    }
    if (Object.keys(metaPicked).length > 0) summary.meta = metaPicked
  }

  return summary
}

function basePayload(
  hook: string,
  dshEvent: string,
  session: DshSession | undefined,
  cwd: string | undefined,
): Record<string, unknown> {
  const isSubagent = session?.header?.origin === 'subagent'
  return {
    hook,
    dsh_event: dshEvent,
    ...(typeof session?.id === 'string' && session.id.length > 0 ? { session_id: session.id } : {}),
    ...(typeof cwd === 'string' && cwd.length > 0 ? { cwd } : {}),
    ...(typeof session?.header?.origin === 'string' ? { origin: session.header.origin } : {}),
    ...(isSubagent
      ? { subagent: { id: session?.id, kind: session?.header?.agentPreset } }
      : {}),
  }
}

export function wire(ctx: DshContext, callHook: HookCaller): void {
  const states = new WeakMap<object, SessionState>()

  function stateOf(session: DshSession | undefined): SessionState {
    if (!session) {
      return {
        continuedFallback: false,
        subagents: new Map(),
        subagentListenersAttached: false,
      }
    }
    let state = states.get(session)
    if (!state) {
      state = {
        continuedFallback: false,
        subagents: new Map(),
        subagentListenersAttached: false,
      }
      states.set(session, state)
    }
    return state
  }

  ctx.on('agent/created', async (payload: unknown) => {
    if (!isRecord(payload) || !isRecord(payload.agent)) return
    const agent = payload.agent as unknown as DshAgent
    const session = agent.session
    const state = stateOf(session)
    attachSubagentTracking(agent, state)
    const cwd = resolveCwd(ctx, session, state)
    const source = typeof payload.source === 'string' ? payload.source : 'startup'
    const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined
    const reply = await callHook(
      'session-start',
      {
        ...basePayload('session-start', 'agent/created', session, cwd),
        source,
      },
      cwd,
      signal,
    )
    if (reply.action === 'context' && reply.text) {
      agent.inject?.(createAigitMessage(reply.text))
    }
  })

  ctx.on('session/event', async (rawSession: unknown, rawEvent: unknown) => {
    if (!isRecord(rawSession) || !isRecord(rawEvent)) return
    const session = rawSession as unknown as DshSession
    const state = stateOf(session)
    const type = rawEvent.type
    const data = rawEvent.data

    if (type === 'working-directory/change' && isRecord(data) && typeof data.cwd === 'string') {
      state.cwd = data.cwd
      return
    }

    if (type === 'compaction/end') {
      if (isRecord(data) && data.error !== undefined) return
      const cwd = resolveCwd(ctx, session, state)
      const reply = await callHook(
        'session-start',
        {
          ...basePayload('session-start', 'compaction/end', session, cwd),
          source: 'compact',
        },
        cwd,
      )
      if (reply.action === 'context' && reply.text && typeof session.id === 'string') {
        const agent = ctx.get?.('agents')?.get?.(session.id) as DshAgent | undefined
        agent?.inject?.(createAigitMessage(reply.text))
      }
      return
    }

    if (type === 'turn/end') {
      const turn = isRecord(data) && typeof data.turn === 'number' ? data.turn : undefined
      const reason = isRecord(data) ? data.reason : undefined
      const continued = turn === undefined ? state.continuedFallback : state.continuedTurn === turn
      if (turn === undefined || state.continuedTurn === turn) {
        state.continuedTurn = undefined
      }
      state.continuedFallback = false

      if (turn !== undefined && state.lastStoppingTurn === turn) {
        state.lastStoppingTurn = undefined
        return
      }
      state.lastStoppingTurn = undefined

      const cwd = resolveCwd(ctx, session, state)
      const agent = typeof session.id === 'string'
        ? (ctx.get?.('agents')?.get?.(session.id) as DshAgent | undefined)
        : undefined
      await callHook(
        'turn-end',
        {
          ...basePayload('turn-end', 'turn/end', session, cwd),
          ...(turn !== undefined ? { turn } : {}),
          ...(reason !== undefined ? { stop_reason: reason } : {}),
          active_jobs: countActiveJobs(ctx, session.id),
          active_subagents: countActiveSubagents(ctx, agent, state),
          continued,
        },
        cwd,
      )
    }
  })

  ctx.on('session/disposed', async (rawSession: unknown) => {
    if (!isRecord(rawSession)) return
    const session = rawSession as unknown as DshSession
    const state = stateOf(session)
    const cwd = resolveCwd(ctx, session, state)
    await callHook(
      'session-end',
      basePayload('session-end', 'session/disposed', session, cwd),
      cwd,
    )
  })

  ctx.on('agent/pre-step', async (payload: unknown, next: () => Promise<any>) => {
    const decision = await next()
    if (!isRecord(payload) || !isRecord(payload.agent) || !isRecord(decision) || decision.kind !== 'enter') {
      return decision
    }
    const agent = payload.agent as unknown as DshAgent
    const session = agent.session
    const state = stateOf(session)
    attachSubagentTracking(agent, state)

    const step = typeof payload.step === 'number' && payload.step >= 1 ? payload.step : 1
    const turn = typeof payload.turn === 'number' ? payload.turn : undefined
    const decisionMessages = Array.isArray(decision.messages) ? decision.messages : []
    const claimedMessages = Array.isArray(payload.messages) ? payload.messages : []
    if (step === 1 && decisionMessages.length === 0 && claimedMessages.length === 0) {
      return decision
    }

    const hook = step === 1 ? 'turn-start' : 'before-model'
    const cwd = resolveCwd(ctx, session, state)
    const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined
    const reply = await callHook(
      hook,
      {
        ...basePayload(hook, 'agent/pre-step', session, cwd),
        ...(turn !== undefined ? { turn } : {}),
        step,
      },
      cwd,
      signal,
    )
    if (reply.action === 'context' && reply.text) {
      return {
        ...decision,
        messages: [...decisionMessages, createAigitMessage(reply.text)],
      }
    }
    return decision
  })

  ctx.on('tools/pre-execute', async (exec: unknown, next: () => Promise<any>) => {
    if (!isRecord(exec) || typeof exec.name !== 'string') return next()
    const agent = isRecord(exec.agent) ? (exec.agent as unknown as DshAgent) : undefined
    const session = agent?.session
    const state = stateOf(session)
    if (agent) attachSubagentTracking(agent, state)
    const cwd = resolveCwd(ctx, session, state)
    const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined
    const reply = await callHook(
      'before-tool',
      {
        ...basePayload('before-tool', 'tools/pre-execute', session, cwd),
        tool_name: exec.name,
        ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
        tool_input: isRecord(exec.arguments) ? exec.arguments : {},
      },
      cwd,
      signal,
    )
    if (reply.action === 'deny') {
      return { kind: 'deny', reason: reply.reason }
    }
    if (reply.action === 'context' && reply.text) {
      agent?.inject?.(createAigitMessage(reply.text))
    }
    return next()
  })

  ctx.on('tools/post-execute', async (exec: unknown, result: unknown, next: () => Promise<any>) => {
    const downstream = await next()
    if (!isRecord(exec) || typeof exec.name !== 'string') return downstream
    const agent = isRecord(exec.agent) ? (exec.agent as unknown as DshAgent) : undefined
    const session = agent?.session
    const state = stateOf(session)
    if (agent) attachSubagentTracking(agent, state)
    const cwd = resolveCwd(ctx, session, state)
    const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined
    const reply = await callHook(
      'after-tool',
      {
        ...basePayload('after-tool', 'tools/post-execute', session, cwd),
        tool_name: exec.name,
        ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
        tool_input: isRecord(exec.arguments) ? exec.arguments : {},
        tool_result: summarizeToolResult(exec.name, result, downstream),
      },
      cwd,
      signal,
    )
    if (reply.action === 'context' && reply.text && isRecord(downstream)) {
      const existing = Array.isArray(downstream.additionalContexts) ? downstream.additionalContexts : []
      return {
        ...downstream,
        additionalContexts: [...existing, createAigitMessage(reply.text)],
      }
    }
    return downstream
  })

  ctx.on('agent/turn-stopping', async (payload: unknown) => {
    if (!isRecord(payload) || !isRecord(payload.agent)) return
    const agent = payload.agent as unknown as DshAgent
    const session = agent.session
    const state = stateOf(session)
    attachSubagentTracking(agent, state)

    const turn = typeof payload.turn === 'number' ? payload.turn : undefined
    if (turn !== undefined) state.lastStoppingTurn = turn
    const continued = turn !== undefined ? state.continuedTurn === turn : state.continuedFallback
    const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined
    const stopReason = signal?.aborted ? 'aborted' : inferOpenTurnStopReason(session, turn)
    const cwd = resolveCwd(ctx, session, state)

    const reply = await callHook(
      'turn-end',
      {
        ...basePayload('turn-end', 'agent/turn-stopping', session, cwd),
        ...(turn !== undefined ? { turn } : {}),
        stop_reason: stopReason,
        active_jobs: countActiveJobs(ctx, session?.id),
        active_subagents: countActiveSubagents(ctx, agent, state),
        continued,
      },
      cwd,
      signal,
    )

    if (reply.action === 'continue' && reply.reason) {
      if (turn !== undefined) {
        state.continuedTurn = turn
        state.lastStoppingTurn = undefined
      } else {
        state.continuedFallback = true
      }
      agent.steer?.(createAigitMessage(reply.reason))
    } else if (turn === undefined) {
      state.continuedFallback = false
    }
  })
}

function parseReply(raw: string): HookReply {
  const trimmed = raw.trim()
  if (!trimmed) return NOTHING
  try {
    const parsed: unknown = JSON.parse(trimmed)
    if (!isRecord(parsed) || typeof parsed.action !== 'string') return NOTHING
    switch (parsed.action) {
      case 'nothing':
        return NOTHING
      case 'deny':
        return typeof parsed.reason === 'string' ? { action: 'deny', reason: parsed.reason } : NOTHING
      case 'context':
        return typeof parsed.text === 'string' ? { action: 'context', text: parsed.text } : NOTHING
      case 'continue':
        return typeof parsed.reason === 'string' ? { action: 'continue', reason: parsed.reason } : NOTHING
      default:
        return NOTHING
    }
  } catch {
    return NOTHING
  }
}

export function spawnHook(
  config: AigitDshConfig,
  hook: string,
  payload: Record<string, unknown>,
  cwd: string | undefined,
  signal?: AbortSignal,
): Promise<HookReply> {
  if (signal?.aborted) return Promise.resolve(NOTHING)
  const executable = config.executable ?? 'aigit-agent'
  const limitMs =
    hook === 'turn-end'
      ? (config.turnEndTimeoutMs ?? DEFAULT_TURN_END_TIMEOUT_MS)
      : (config.timeoutMs ?? DEFAULT_TIMEOUT_MS)
  const spawnCwd = typeof cwd === 'string' && cwd.length > 0 && existsSync(cwd) ? cwd : undefined
  const detached = process.platform !== 'win32'

  return new Promise<HookReply>(done => {
    let child
    try {
      child = spawn(executable, ['hook', 'dsh', hook], {
        ...(spawnCwd ? { cwd: spawnCwd } : {}),
        detached,
        stdio: ['pipe', 'pipe', 'ignore'],
      })
    } catch {
      done(NOTHING)
      return
    }

    let settled = false
    const killChild = () => {
      if (detached && child.pid) {
        try {
          process.kill(-child.pid, 'SIGKILL')
          return
        } catch {
          // Fall back to direct child kill.
        }
      }
      try {
        child.kill('SIGKILL')
      } catch {
        // Process already exited.
      }
    }

    const onAbort = () => {
      killChild()
      finish(NOTHING)
    }

    const finish = (reply: HookReply) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      signal?.removeEventListener('abort', onAbort)
      done(reply)
    }

    const timer = setTimeout(() => {
      killChild()
      finish(NOTHING)
    }, limitMs)

    signal?.addEventListener('abort', onAbort, { once: true })

    let stdout = ''
    child.stdout.setEncoding('utf8')
    child.stdout.on('data', (chunk: string) => {
      stdout += chunk
    })
    child.on('error', () => finish(NOTHING))
    child.stdin.on('error', () => {
      // Broken pipe settles via close or timeout.
    })
    child.on('close', code => {
      if (code !== 0) {
        finish(NOTHING)
        return
      }
      finish(parseReply(stdout))
    })
    child.stdin.end(JSON.stringify(payload))
  })
}

export function apply(ctx: DshContext, config: AigitDshConfig = {}): void {
  wire(ctx, (hook, payload, cwd, signal) => spawnHook(config, hook, payload, cwd, signal))
}

export default { name, inject, apply }
