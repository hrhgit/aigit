import { randomUUID } from 'node:crypto'
import type { DshAgent, DshContext, DshSession, DshUserMessage, SessionState } from './types.js'
import { isRecord, nonEmptyString } from './types.js'

const PERSISTENT_STATUS_TAIL_CHARS = 256

export function createAigitMessage(text: string): DshUserMessage {
  return {
    id: randomUUID(),
    role: 'user',
    content: [{ type: 'text', text }],
    source: { kind: 'aigit' },
  }
}

export function subagentIdOf(session: DshSession | undefined): string | undefined {
  return nonEmptyString(session?.id) ?? nonEmptyString(session?.header?.id)
}

function parentIdOf(value: unknown, child: DshSession | undefined): string | undefined {
  const id = nonEmptyString(value)
  if (!id || id.trim() !== id || /[\r\n\0]/.test(id)) return undefined
  if (id === nonEmptyString(child?.id)?.trim() || id === nonEmptyString(child?.header?.id)?.trim()) return undefined
  return id
}

export function resolveSubagentParent(
  session: DshSession | undefined,
  parentSession?: DshSession,
): { parent_is_root?: true; parent?: string; root_session?: string } {
  const header = session?.header
  const depth = header?.delegationDepth
  if (depth !== undefined && (!Number.isSafeInteger(depth) || depth < 1)) return {}
  const declared = parentIdOf(header?.parentSession, session)
  if (header?.parentSession !== undefined && !declared) return {}
  const observed = parentIdOf(subagentIdOf(parentSession), session)
  if (parentSession && (!observed || (declared && declared !== observed))) return {}

  // A depth by itself identifies a role. It never gives us a root session ID.
  const parent = declared ?? observed
  const isRoot = parentSession ? parentSession.header?.origin !== 'subagent' : undefined
  if (depth !== undefined && isRoot !== undefined && (depth === 1) !== isRoot) return {}
  if (depth === 1 || isRoot) {
    return parent ? { parent_is_root: true, root_session: parent } : { parent_is_root: true }
  }
  if (parent && (depth !== undefined || isRoot === false)) return { parent }
  return {}
}

export function buildSubagent(
  session: DshSession | undefined,
  parentSession?: DshSession,
): Record<string, unknown> | undefined {
  const header = session?.header
  if (header?.origin !== 'subagent') return undefined
  const id = subagentIdOf(session)
  const kind = nonEmptyString(header.agentPreset)
  return {
    ...(id !== undefined ? { id } : {}),
    ...(kind !== undefined ? { kind } : {}),
    ...resolveSubagentParent(session, parentSession),
  }
}

export function resolveCwd(
  ctx: DshContext,
  session: DshSession | undefined,
  state: SessionState,
): string | undefined {
  const wd = ctx.get?.('workingDirectory')
  if (session !== undefined && wd && typeof wd.get === 'function') {
    try {
      const current = wd.get(session)
      if (typeof current === 'string' && current.length > 0) return current
    } catch {
      // Fall back to tracked session directory when projection is not ready.
    }
  }
  return state.cwd ?? nonEmptyString(session?.header?.cwd)
}

export function countActiveJobs(ctx: DshContext, sessionId: string | undefined): number | null {
  if (!sessionId) return null
  try {
    const jobs = ctx.get?.('jobs')
    if (jobs == null) return 0
    const list = jobs.list?.(sessionId)
    if (!Array.isArray(list)) return null
    return list.filter(
      (job: unknown) =>
        isRecord(job) && job.owner === sessionId && (job.status === 'running' || job.status === 'stopping'),
    ).length
  } catch {
    return null
  }
}

export function countActiveSubagents(
  ctx: DshContext,
  agent: DshAgent | undefined,
  state: SessionState,
): number | null {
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

export function inferOpenTurnStopReason(
  session: DshSession | undefined,
  turn: number | undefined,
): string {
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
      'timedOut',
      'aborted',
      'stopped',
      'sandbox',
      'waitReason',
      'sessionStatus',
      'phase',
      'cancelled',
    ]) {
      if (val[key] !== undefined) picked[key] = val[key]
    }
    if (Array.isArray(val.operations)) {
      picked.operations = val.operations.filter(isRecord).map(op => ({
        ...(op.status !== undefined ? { status: op.status } : {}),
      }))
    }
    summary.value = picked
  } else if (typeof val === 'string' && (toolName === 'bash' || toolName === 'pwsh')) {
    summary.status_tail = val.slice(-PERSISTENT_STATUS_TAIL_CHARS)
  }

  if (isRecord(result.meta)) {
    const metaPicked: Record<string, unknown> = {}
    for (const key of ['kind', 'exitCode', 'timedOut', 'aborted', 'stopped']) {
      if (result.meta[key] !== undefined) metaPicked[key] = result.meta[key]
    }
    if (Object.keys(metaPicked).length > 0) summary.meta = metaPicked
  }

  return summary
}

export function basePayload(
  hook: string,
  dshEvent: string,
  session: DshSession | undefined,
  cwd: string | undefined,
  ctx?: DshContext,
): Record<string, unknown> {
  const parentId =
    session?.header?.origin === 'subagent' && session.header.delegationDepth === undefined
      ? parentIdOf(session.header.parentSession, session)
      : undefined
  const parentSession =
    parentId !== undefined
      ? (ctx?.get?.('agents')?.get?.(parentId) as DshAgent | undefined)?.session
      : undefined
  const subagent = buildSubagent(session, parentSession)
  return {
    hook,
    dsh_event: dshEvent,
    ...(typeof session?.id === 'string' && session.id.length > 0 ? { session_id: session.id } : {}),
    ...(typeof cwd === 'string' && cwd.length > 0 ? { cwd } : {}),
    ...(typeof session?.header?.origin === 'string' ? { origin: session.header.origin } : {}),
    ...(subagent !== undefined ? { subagent } : {}),
  }
}

export function buildSubagentEndPayload(
  ctx: DshContext,
  parentAgent: DshAgent,
  parentState: SessionState,
  stateOf: (session: DshSession | undefined) => SessionState,
  info: Record<string, unknown>,
  childId: string,
  cachedChildCwd?: string,
): { payload: Record<string, unknown>; spawnCwd: string | undefined } {
  const childAgent = ctx.get?.('agents')?.get?.(childId) as DshAgent | undefined
  const childSession = childAgent?.session
  const childState = childSession ? stateOf(childSession) : undefined
  const liveChildCwd = childSession && childState ? resolveCwd(ctx, childSession, childState) : undefined
  const childCwd = liveChildCwd ?? nonEmptyString(info.cwd) ?? cachedChildCwd
  const spawnCwd = childCwd ?? resolveCwd(ctx, parentAgent.session, parentState)

  // Even when the child has already gone away, reject a self-parent.
  const child = { ...childSession, id: childId }
  const fromChild = buildSubagent(child, parentAgent.session)
  const subagent: Record<string, unknown> = {
    ...(fromChild ?? resolveSubagentParent(child, parentAgent.session)),
    id: childId,
  }
  if (subagent.kind === undefined) {
    const infoKind = nonEmptyString(info.agentType)
    if (infoKind !== undefined) subagent.kind = infoKind
  }

  const stopReason = nonEmptyString(info.stopReason)
  const payload: Record<string, unknown> = {
    hook: 'turn-end',
    dsh_event: 'subagent/end',
    session_id: childId,
    ...(childCwd !== undefined ? { cwd: childCwd } : {}),
    origin: 'subagent',
    subagent,
    ...(stopReason !== undefined ? { stop_reason: stopReason } : {}),
    active_jobs: childSession ? countActiveJobs(ctx, childId) : null,
    active_subagents: childAgent && childState ? countActiveSubagents(ctx, childAgent, childState) : null,
    continued: false,
  }
  return { payload, spawnCwd }
}
