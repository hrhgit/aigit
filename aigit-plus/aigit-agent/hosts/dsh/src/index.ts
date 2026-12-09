// Runtime imports use only Node.js built-ins so the bundle works offline in
// every dsh profile (headless, web, acp, sdk, sdk-minimal, desktop) and under
// --patch or standalone Node tests without external runtime dependencies.
import type {
  AigitDshConfig,
  DshAgent,
  DshContext,
  DshSession,
  DshSessionHeader,
  DshUserMessage,
  HookCaller,
  HookOutcome,
  HookReply,
  SessionState,
  WakeAddress,
  WakeServer,
} from './types.js'
import { NOTHING, isRecord, nonEmptyString } from './types.js'
import {
  basePayload,
  buildSubagentEndPayload,
  countActiveJobs,
  countActiveSubagents,
  createAigitMessage,
  inferOpenTurnStopReason,
  resolveCwd,
  subagentIdOf,
  summarizeToolResult,
} from './payload.js'
import { spawnHook, spawnHookDetailed } from './spawn.js'
import { handleWakeRequest, startWakeServer } from './wake.js'

export type {
  AigitDshConfig,
  DshAgent,
  DshContext,
  DshSession,
  DshSessionHeader,
  DshUserMessage,
  HookCaller,
  HookOutcome,
  HookReply,
  WakeAddress,
  WakeServer,
}
export {
  createAigitMessage,
  handleWakeRequest,
  spawnHook,
  spawnHookDetailed,
  startWakeServer,
  summarizeToolResult,
}

export const name = 'aigit-agent'
export const inject = ['tools', 'sessions', 'agents']

const MAX_REPORTED_LOCAL_SUBAGENTS = 512

/** Foreground tools that acquire `aigit hold` before running (matches `src/hosts/dsh/tools.rs`). */
const FOREGROUND_HOLD_TOOLS = new Set(['bash', 'pwsh', 'terminal_send', 'run_code', 'apply_patch'])

type OutcomeCaller = (
  hook: string,
  payload: Record<string, unknown>,
  cwd: string | undefined,
  signal?: AbortSignal,
) => Promise<HookOutcome>

interface BridgeRuntime {
  ctx: DshContext
  sendHook: OutcomeCaller
  stateOf: (session: DshSession | undefined) => SessionState
  attachSubagentTracking: (agent: DshAgent, state: SessionState) => void
  markLocalSubagentEnded: (session: DshSession | undefined) => boolean
  unmarkLocalSubagentEnded: (session: DshSession | undefined) => void
}

function shouldForwardBeforeTool(toolName: string, toolInput: Record<string, unknown>): boolean {
  if (process.env.AIGIT_AGENT_LOG || process.env.AIGIT_AGENT_REPLY) return true
  if (toolInput.run_in_background === true) return true
  if (toolName === 'subagent' || toolName.startsWith('subagent_')) return true
  return FOREGROUND_HOLD_TOOLS.has(toolName)
}

function isAbnormalTurnEndReason(reason: unknown): boolean {
  if (reason === undefined || reason === null) return false
  if (typeof reason === 'string') return reason !== 'completed'
  if (isRecord(reason) && typeof reason.kind === 'string') return reason.kind !== 'completed'
  return false
}

function enqueueLifecycle(state: SessionState, task: () => Promise<void>): Promise<void> {
  const next = state.lifecycleTail.then(task, task)
  state.lifecycleTail = next.catch(() => {})
  return next
}

function createRuntime(ctx: DshContext, callOutcome: OutcomeCaller): BridgeRuntime {
  const wake = startWakeServer(ctx)
  const states = new WeakMap<object, SessionState>()
  const reportedLocalSubagentEnd = new Set<string>()

  async function sendHook(
    hook: string,
    payload: Record<string, unknown>,
    cwd: string | undefined,
    signal?: AbortSignal,
  ): Promise<HookOutcome> {
    const addr = await wake.getAddress()
    const enriched = addr ? { ...payload, aigit_wake: addr } : payload
    return callOutcome(hook, enriched, cwd, signal)
  }

  function newState(): SessionState {
    return {
      continuedFallback: false,
      disposed: false,
      lifecycleTail: Promise.resolve(),
      subagents: new Map(),
      subagentListenersAttached: false,
    }
  }

  function stateOf(session: DshSession | undefined): SessionState {
    if (!session) return newState()
    let state = states.get(session)
    if (!state) {
      state = newState()
      states.set(session, state)
    }
    return state
  }

  function markLocalSubagentEnded(session: DshSession | undefined): boolean {
    if (session?.header?.origin !== 'subagent') return false
    const id = subagentIdOf(session)
    if (id === undefined) return false
    if (reportedLocalSubagentEnd.size >= MAX_REPORTED_LOCAL_SUBAGENTS) {
      const oldest = reportedLocalSubagentEnd.values().next().value
      if (oldest !== undefined) reportedLocalSubagentEnd.delete(oldest)
    }
    reportedLocalSubagentEnd.add(id)
    return true
  }

  function unmarkLocalSubagentEnded(session: DshSession | undefined): void {
    if (session?.header?.origin !== 'subagent') return
    const id = subagentIdOf(session)
    if (id !== undefined) reportedLocalSubagentEnd.delete(id)
  }

  function attachSubagentTracking(agent: DshAgent, state: SessionState): void {
    if (state.subagentListenersAttached || typeof agent.ctx?.on !== 'function') return
    state.subagentListenersAttached = true
    agent.ctx.on('subagent/start', (info: unknown) => {
      if (!isRecord(info) || typeof info.runId !== 'string' || typeof info.id !== 'string') return
      state.subagents.set(info.runId, { id: info.id, local: info.local === true })
      reportedLocalSubagentEnd.delete(info.id)
    })
    agent.ctx.on('subagent/end', async (info: unknown) => {
      if (!isRecord(info)) return
      const tracked = typeof info.runId === 'string' ? state.subagents.get(info.runId) : undefined
      if (typeof info.runId === 'string') state.subagents.delete(info.runId)
      const childId = nonEmptyString(info.id) ?? tracked?.id
      if (childId === undefined) return
      const isLocal = info.local === true || (info.local === undefined && tracked?.local === true)
      if (isLocal && reportedLocalSubagentEnd.delete(childId)) return
      const { payload, spawnCwd } = buildSubagentEndPayload(ctx, agent, state, stateOf, info, childId)
      await sendHook('turn-end', payload, spawnCwd)
    })
  }

  return {
    ctx,
    sendHook,
    stateOf,
    attachSubagentTracking,
    markLocalSubagentEnded,
    unmarkLocalSubagentEnded,
  }
}

function attachSessionLifecycle(rt: BridgeRuntime): void {
  const { ctx, sendHook, stateOf, attachSubagentTracking, markLocalSubagentEnded, unmarkLocalSubagentEnded } = rt

  ctx.on('agent/created', async (payload: unknown) => {
    if (!isRecord(payload) || !isRecord(payload.agent)) return
    const agent = payload.agent as unknown as DshAgent
    const session = agent.session
    const state = stateOf(session)
    attachSubagentTracking(agent, state)
    const cwd = resolveCwd(ctx, session, state)
    const source = typeof payload.source === 'string' ? payload.source : 'startup'
    const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined
    const { reply } = await sendHook(
      'session-start',
      { ...basePayload('session-start', 'agent/created', session, cwd), source },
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
      if (state.disposed || (isRecord(data) && data.error !== undefined)) return
      const cwd = resolveCwd(ctx, session, state)
      const { reply } = await sendHook(
        'session-start',
        { ...basePayload('session-start', 'compaction/end', session, cwd), source: 'compact' },
        cwd,
      )
      if (reply.action === 'context' && reply.text && typeof session.id === 'string') {
        const agent = ctx.get?.('agents')?.get?.(session.id) as DshAgent | undefined
        agent?.inject?.(createAigitMessage(reply.text))
      }
      return
    }
    if (type === 'turn/end') {
      await enqueueLifecycle(state, async () => {
        if (state.disposed) return
        const turn = isRecord(data) && typeof data.turn === 'number' ? data.turn : undefined
        const reason = isRecord(data) ? data.reason : undefined
        const continued = turn === undefined ? state.continuedFallback : state.continuedTurn === turn
        if (turn === undefined || state.continuedTurn === turn) state.continuedTurn = undefined
        state.continuedFallback = false

        const alreadyReported =
          turn !== undefined &&
          state.lastStoppingTurn === turn &&
          !(state.lastStoppingReason === 'completed' && isAbnormalTurnEndReason(reason))
        state.lastStoppingTurn = undefined
        state.lastStoppingReason = undefined
        if (alreadyReported) return

        const cwd = resolveCwd(ctx, session, state)
        const agent = typeof session.id === 'string'
          ? (ctx.get?.('agents')?.get?.(session.id) as DshAgent | undefined)
          : undefined
        const activeJobs = countActiveJobs(ctx, session.id)
        const activeSubagents = countActiveSubagents(ctx, agent, state)
        const settlingLocal = !(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0)
        const marked = settlingLocal && markLocalSubagentEnded(session)
        const { ok } = await sendHook(
          'turn-end',
          {
            ...basePayload('turn-end', 'turn/end', session, cwd),
            ...(turn !== undefined ? { turn } : {}),
            ...(reason !== undefined ? { stop_reason: reason } : {}),
            active_jobs: activeJobs,
            active_subagents: activeSubagents,
            continued,
          },
          cwd,
        )
        if (marked && !ok) unmarkLocalSubagentEnded(session)
      })
    }
  })

  ctx.on('session/disposed', async (rawSession: unknown) => {
    if (!isRecord(rawSession)) return
    const session = rawSession as unknown as DshSession
    const state = stateOf(session)
    await enqueueLifecycle(state, async () => {
      state.disposed = true
      const cwd = resolveCwd(ctx, session, state)
      await sendHook('session-end', basePayload('session-end', 'session/disposed', session, cwd), cwd)
    })
  })
}

function attachStepHooks(rt: BridgeRuntime): void {
  const { ctx, sendHook, stateOf, attachSubagentTracking } = rt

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
    const { reply } = await sendHook(
      hook,
      { ...basePayload(hook, 'agent/pre-step', session, cwd), ...(turn !== undefined ? { turn } : {}), step },
      cwd,
      signal,
    )
    if (reply.action === 'context' && reply.text) {
      return { ...decision, messages: [...decisionMessages, createAigitMessage(reply.text)] }
    }
    return decision
  })
}

function attachToolHooks(rt: BridgeRuntime): void {
  const { ctx, sendHook, stateOf, attachSubagentTracking } = rt

  ctx.on('tools/pre-execute', async (exec: unknown, next: () => Promise<any>) => {
    if (!isRecord(exec) || typeof exec.name !== 'string') return next()
    const toolInput = isRecord(exec.arguments) ? exec.arguments : {}
    if (!shouldForwardBeforeTool(exec.name, toolInput)) return next()
    const agent = isRecord(exec.agent) ? (exec.agent as unknown as DshAgent) : undefined
    const session = agent?.session
    const state = stateOf(session)
    if (agent) attachSubagentTracking(agent, state)
    const cwd = resolveCwd(ctx, session, state)
    const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined
    const { reply } = await sendHook(
      'before-tool',
      {
        ...basePayload('before-tool', 'tools/pre-execute', session, cwd),
        tool_name: exec.name,
        ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
        tool_input: toolInput,
      },
      cwd,
      signal,
    )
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
    // Do not bind `exec.signal`: aborted tools may have partially edited disk
    // and still need `after-tool` to publish and release foreground holds (S-14).
    const { reply } = await sendHook(
      'after-tool',
      {
        ...basePayload('after-tool', 'tools/post-execute', session, cwd),
        tool_name: exec.name,
        ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
        tool_input: isRecord(exec.arguments) ? exec.arguments : {},
        tool_result: summarizeToolResult(exec.name, result, downstream),
      },
      cwd,
    )
    if (reply.action === 'context' && reply.text && isRecord(downstream)) {
      const existing = Array.isArray(downstream.additionalContexts) ? downstream.additionalContexts : []
      return { ...downstream, additionalContexts: [...existing, createAigitMessage(reply.text)] }
    }
    return downstream
  })
}

function attachTurnStopping(rt: BridgeRuntime): void {
  const { ctx, sendHook, stateOf, attachSubagentTracking, markLocalSubagentEnded, unmarkLocalSubagentEnded } = rt

  ctx.on('agent/turn-stopping', async (payload: unknown) => {
    if (!isRecord(payload) || !isRecord(payload.agent)) return
    const agent = payload.agent as unknown as DshAgent
    const session = agent.session
    const state = stateOf(session)
    attachSubagentTracking(agent, state)

    const turn = typeof payload.turn === 'number' ? payload.turn : undefined
    const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined
    const abortedAtStop = signal?.aborted === true

    await enqueueLifecycle(state, async () => {
      if (state.disposed) return
      const continued = turn !== undefined ? state.continuedTurn === turn : state.continuedFallback
      const stopReason = abortedAtStop || signal?.aborted ? 'aborted' : inferOpenTurnStopReason(session, turn)
      const cwd = resolveCwd(ctx, session, state)
      const activeJobs = countActiveJobs(ctx, session?.id)
      const activeSubagents = countActiveSubagents(ctx, agent, state)
      const settlingLocal = !(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0)
      const marked = settlingLocal && markLocalSubagentEnded(session)

      // Do not pass the turn's `AbortSignal` to `turn-end`: an aborted turn must
      // still reach `aigit-agent` to publish and release holds (S-14).
      const { reply, ok } = await sendHook(
        'turn-end',
        {
          ...basePayload('turn-end', 'agent/turn-stopping', session, cwd),
          ...(turn !== undefined ? { turn } : {}),
          stop_reason: stopReason,
          active_jobs: activeJobs,
          active_subagents: activeSubagents,
          continued,
        },
        cwd,
      )

      if (!ok) {
        if (marked) unmarkLocalSubagentEnded(session)
        return
      }
      if (reply.action === 'continue' && reply.reason) {
        if (marked) unmarkLocalSubagentEnded(session)
        if (turn !== undefined) {
          state.continuedTurn = turn
          state.lastStoppingTurn = undefined
          state.lastStoppingReason = undefined
        } else {
          state.continuedFallback = true
        }
        agent.steer?.(createAigitMessage(reply.reason))
      } else {
        if (turn !== undefined) {
          state.lastStoppingTurn = turn
          state.lastStoppingReason = stopReason
        } else {
          state.continuedFallback = false
        }
      }
    })
  })
}

function wireWithOutcome(ctx: DshContext, callOutcome: OutcomeCaller): void {
  const rt = createRuntime(ctx, callOutcome)
  attachSessionLifecycle(rt)
  attachStepHooks(rt)
  attachToolHooks(rt)
  attachTurnStopping(rt)
}

export function wire(ctx: DshContext, callHook: HookCaller): void {
  wireWithOutcome(ctx, async (hook, payload, cwd, signal) => {
    try {
      const reply = await callHook(hook, payload, cwd, signal)
      return { reply, ok: true }
    } catch {
      return { reply: NOTHING, ok: false }
    }
  })
}

export function apply(ctx: DshContext, config: AigitDshConfig = {}): void {
  wireWithOutcome(ctx, (hook, payload, cwd, signal) => spawnHookDetailed(config, hook, payload, cwd, signal))
}

export default { name, inject, apply }
