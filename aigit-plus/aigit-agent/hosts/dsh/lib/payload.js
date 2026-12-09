import { randomUUID } from 'node:crypto';
import { isRecord, nonEmptyString } from './types.js';
const PERSISTENT_STATUS_TAIL_CHARS = 256;
export function createAigitMessage(text) {
    return {
        id: randomUUID(),
        role: 'user',
        content: [{ type: 'text', text }],
        source: { kind: 'aigit' },
    };
}
export function subagentIdOf(session) {
    return nonEmptyString(session?.id) ?? nonEmptyString(session?.header?.id);
}
export function buildSubagent(session) {
    const header = session?.header;
    if (header?.origin !== 'subagent')
        return undefined;
    const id = subagentIdOf(session);
    const kind = nonEmptyString(header.agentPreset);
    const depth = typeof header.delegationDepth === 'number' ? header.delegationDepth : undefined;
    const parentIsRoot = depth === 1;
    const parent = depth !== undefined && depth > 1 ? nonEmptyString(header.parentSession) : undefined;
    return {
        ...(id !== undefined ? { id } : {}),
        ...(kind !== undefined ? { kind } : {}),
        ...(parentIsRoot ? { parent_is_root: true } : parent !== undefined ? { parent } : {}),
    };
}
export function resolveCwd(ctx, session, state) {
    const headerCwd = nonEmptyString(session?.header?.cwd);
    const known = state.cwd ?? headerCwd;
    if (known === undefined)
        return undefined;
    const wd = ctx.get?.('workingDirectory');
    if (wd && typeof wd.get === 'function') {
        try {
            const current = wd.get(session);
            if (typeof current === 'string' && current.length > 0)
                return current;
        }
        catch {
            // Fall back to tracked session directory when projection is not ready.
        }
    }
    return known;
}
export function countActiveJobs(ctx, sessionId) {
    if (!sessionId)
        return null;
    try {
        const jobs = ctx.get?.('jobs');
        if (jobs == null)
            return 0;
        const list = jobs.list?.(sessionId);
        if (!Array.isArray(list))
            return null;
        return list.filter((job) => isRecord(job) && job.owner === sessionId && (job.status === 'running' || job.status === 'stopping')).length;
    }
    catch {
        return null;
    }
}
export function countActiveSubagents(ctx, agent, state) {
    if (!agent || !state.subagentListenersAttached)
        return null;
    try {
        const agents = ctx.get?.('agents');
        if (!agents)
            return null;
        const active = new Set();
        for (const entry of state.subagents.values()) {
            if (!entry.local || agents.get(entry.id)?.status === 'running')
                active.add(entry.id);
        }
        for (const child of agents.list()) {
            if (child.status === 'running' && agents.isOwnedBy(child.id, agent))
                active.add(child.id);
        }
        return active.size;
    }
    catch {
        return null;
    }
}
export function inferOpenTurnStopReason(session, turn) {
    if (!session || typeof session.seq !== 'number' || typeof session.eventAt !== 'function') {
        return 'unknown';
    }
    for (let seq = session.seq - 1; seq >= 0; seq -= 1) {
        const event = session.eventAt(seq);
        if (!event)
            continue;
        if (event.type === 'turn/start') {
            if (turn === undefined || (isRecord(event.data) && event.data.turn === turn))
                break;
        }
        if (event.type === 'assistant/message' && isRecord(event.data)) {
            if (turn !== undefined && event.data.turn !== turn)
                continue;
            const stream = event.data.stream;
            if (Array.isArray(stream)) {
                for (let i = stream.length - 1; i >= 0; i -= 1) {
                    const item = stream[i];
                    const chunk = isRecord(item) && isRecord(item.chunk) ? item.chunk : item;
                    if (isRecord(chunk) &&
                        chunk.type === 'finish' &&
                        isRecord(chunk.reason) &&
                        chunk.reason.kind === 'max-tokens') {
                        return 'max-tokens';
                    }
                }
            }
        }
    }
    return 'completed';
}
export function summarizeToolResult(toolName, result, downstream) {
    const blocked = isRecord(downstream) && downstream.kind === 'block';
    const isError = blocked || (isRecord(result) && result.isError === true);
    const summary = { is_error: isError };
    if (!isRecord(result))
        return summary;
    const val = result.value;
    if (isRecord(val)) {
        const picked = {};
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
            if (val[key] !== undefined)
                picked[key] = val[key];
        }
        if (Array.isArray(val.operations)) {
            picked.operations = val.operations.filter(isRecord).map(op => ({
                ...(op.index !== undefined ? { index: op.index } : {}),
                ...(op.kind !== undefined ? { kind: op.kind } : {}),
                ...(op.path !== undefined ? { path: op.path } : {}),
                ...(op.destination !== undefined ? { destination: op.destination } : {}),
                ...(op.status !== undefined ? { status: op.status } : {}),
                ...(op.code !== undefined ? { code: op.code } : {}),
            }));
        }
        summary.value = picked;
    }
    else if (typeof val === 'string' && (toolName === 'bash' || toolName === 'pwsh')) {
        summary.status_tail = val.slice(-PERSISTENT_STATUS_TAIL_CHARS);
    }
    if (isRecord(result.meta)) {
        const metaPicked = {};
        for (const key of ['kind', 'exitCode', 'signal', 'timedOut', 'aborted', 'stopped', 'cwd']) {
            if (result.meta[key] !== undefined)
                metaPicked[key] = result.meta[key];
        }
        if (Object.keys(metaPicked).length > 0)
            summary.meta = metaPicked;
    }
    return summary;
}
export function basePayload(hook, dshEvent, session, cwd) {
    const subagent = buildSubagent(session);
    return {
        hook,
        dsh_event: dshEvent,
        ...(typeof session?.id === 'string' && session.id.length > 0 ? { session_id: session.id } : {}),
        ...(typeof cwd === 'string' && cwd.length > 0 ? { cwd } : {}),
        ...(typeof session?.header?.origin === 'string' ? { origin: session.header.origin } : {}),
        ...(subagent !== undefined ? { subagent } : {}),
    };
}
export function buildSubagentEndPayload(ctx, parentAgent, parentState, stateOf, info, childId, cachedChildCwd) {
    const childAgent = ctx.get?.('agents')?.get?.(childId);
    const childSession = childAgent?.session;
    const childState = childSession ? stateOf(childSession) : undefined;
    const liveChildCwd = childSession && childState ? resolveCwd(ctx, childSession, childState) : undefined;
    const childCwd = liveChildCwd ?? nonEmptyString(info.cwd) ?? cachedChildCwd;
    const spawnCwd = childCwd ?? resolveCwd(ctx, parentAgent.session, parentState);
    const fromChild = buildSubagent(childSession);
    const subagent = { ...(fromChild ?? {}), id: childId };
    if (subagent.kind === undefined) {
        const infoKind = nonEmptyString(info.agentType);
        if (infoKind !== undefined)
            subagent.kind = infoKind;
    }
    if (subagent.parent === undefined && subagent.parent_is_root !== true) {
        const parentSession = parentAgent.session;
        if (parentSession?.header?.origin === 'subagent') {
            const parentId = subagentIdOf(parentSession);
            if (parentId !== undefined)
                subagent.parent = parentId;
        }
        else if (parentSession !== undefined) {
            subagent.parent_is_root = true;
        }
    }
    const stopReason = nonEmptyString(info.stopReason);
    const payload = {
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
    };
    return { payload, spawnCwd };
}
