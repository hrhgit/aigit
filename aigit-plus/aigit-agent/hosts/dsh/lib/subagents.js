import { isRecord, nonEmptyString } from './types.js';
import { buildSubagentEndPayload, resolveCwd, subagentIdOf } from './payload.js';
const MAX_TRACKED_SUBAGENTS = 512;
export function enqueueLifecycle(state, task) {
    const next = state.lifecycleTail.then(task, task);
    state.lifecycleTail = next.catch(() => { });
    return next;
}
function lruSet(map, key, value, limit, canEvict) {
    if (map.has(key)) {
        map.delete(key);
        map.set(key, value);
        return;
    }
    while (map.size >= limit) {
        let victim;
        for (const candidate of map.keys()) {
            if (canEvict(candidate)) {
                victim = candidate;
                break;
            }
        }
        if (victim === undefined)
            break;
        map.delete(victim);
    }
    map.set(key, value);
}
function lruAdd(set, key, limit, canEvict) {
    if (set.has(key)) {
        set.delete(key);
        set.add(key);
        return;
    }
    while (set.size >= limit) {
        let victim;
        for (const candidate of set.values()) {
            if (canEvict(candidate)) {
                victim = candidate;
                break;
            }
        }
        if (victim === undefined)
            break;
        set.delete(victim);
    }
    set.add(key);
}
function isEndedSubagent(ctx, maps, id) {
    if ((maps.activeRuns.get(id) ?? 0) > 0)
        return false;
    const agent = ctx.get?.('agents')?.get?.(id);
    if (agent?.status === 'running')
        return false;
    if (maps.reportedLocalSubagentEnd.has(id))
        return true;
    const st = maps.subagentStates.get(id);
    if (st)
        return st.disposed || (agent?.status !== undefined && agent.status !== 'running');
    return true;
}
export function createSubagentTracker(ctx, sendHook, stateOf) {
    const maps = {
        reportedLocalSubagentEnd: new Set(),
        subagentCwds: new Map(),
        subagentStates: new Map(),
        activeRuns: new Map(),
    };
    const canEvict = (id) => isEndedSubagent(ctx, maps, id);
    function rememberSubagent(session, state, cwd) {
        if (session?.header?.origin !== 'subagent')
            return;
        const id = subagentIdOf(session);
        if (id === undefined)
            return;
        lruSet(maps.subagentStates, id, state, MAX_TRACKED_SUBAGENTS, canEvict);
        if (cwd !== undefined)
            lruSet(maps.subagentCwds, id, cwd, MAX_TRACKED_SUBAGENTS, canEvict);
    }
    function forgetSubagentState(session) {
        if (session?.header?.origin !== 'subagent')
            return;
        const id = subagentIdOf(session);
        if (id !== undefined)
            maps.subagentStates.delete(id);
    }
    function markLocalSubagentEnded(session) {
        if (session?.header?.origin !== 'subagent')
            return false;
        const id = subagentIdOf(session);
        if (id === undefined)
            return false;
        lruAdd(maps.reportedLocalSubagentEnd, id, MAX_TRACKED_SUBAGENTS, canEvict);
        return true;
    }
    function unmarkLocalSubagentEnded(session) {
        if (session?.header?.origin !== 'subagent')
            return;
        const id = subagentIdOf(session);
        if (id !== undefined)
            maps.reportedLocalSubagentEnd.delete(id);
    }
    function attachSubagentTracking(agent, state) {
        if (state.subagentListenersAttached || typeof agent.ctx?.on !== 'function')
            return;
        state.subagentListenersAttached = true;
        agent.ctx.on('subagent/start', (info) => {
            handleSubagentStart(ctx, stateOf, maps, rememberSubagent, state, info);
        });
        agent.ctx.on('subagent/end', async (info) => {
            await handleSubagentEnd(ctx, sendHook, stateOf, maps, agent, state, info);
        });
    }
    return {
        attachSubagentTracking,
        rememberSubagent,
        forgetSubagentState,
        markLocalSubagentEnded,
        unmarkLocalSubagentEnded,
    };
}
function handleSubagentStart(ctx, stateOf, maps, rememberSubagent, state, info) {
    if (!isRecord(info) || typeof info.runId !== 'string' || typeof info.id !== 'string')
        return;
    const childAgent = ctx.get?.('agents')?.get?.(info.id);
    const childState = childAgent ? stateOf(childAgent.session) : undefined;
    const childCwd = nonEmptyString(info.cwd) ??
        (childAgent && childState ? resolveCwd(ctx, childAgent.session, childState) : undefined) ??
        maps.subagentCwds.get(info.id);
    state.subagents.set(info.runId, {
        id: info.id,
        local: info.local === true,
        ...(childCwd !== undefined ? { cwd: childCwd } : {}),
    });
    maps.activeRuns.set(info.id, (maps.activeRuns.get(info.id) ?? 0) + 1);
    if (childCwd !== undefined) {
        lruSet(maps.subagentCwds, info.id, childCwd, MAX_TRACKED_SUBAGENTS, id => isEndedSubagent(ctx, maps, id));
    }
    if (childAgent && childState)
        rememberSubagent(childAgent.session, childState, childCwd);
    maps.reportedLocalSubagentEnd.delete(info.id);
}
async function handleSubagentEnd(ctx, sendHook, stateOf, maps, agent, state, info) {
    if (!isRecord(info))
        return;
    const tracked = typeof info.runId === 'string' ? state.subagents.get(info.runId) : undefined;
    if (typeof info.runId === 'string')
        state.subagents.delete(info.runId);
    const childId = nonEmptyString(info.id) ?? tracked?.id;
    if (childId === undefined)
        return;
    if (tracked !== undefined) {
        const nextRuns = (maps.activeRuns.get(childId) ?? 1) - 1;
        if (nextRuns <= 0) {
            maps.activeRuns.delete(childId);
        }
        else {
            maps.activeRuns.set(childId, nextRuns);
        }
    }
    const isLocal = info.local === true || (info.local === undefined && tracked?.local === true);
    const cachedCwd = tracked?.cwd ?? maps.subagentCwds.get(childId);
    const childAgent = ctx.get?.('agents')?.get?.(childId);
    const childState = childAgent ? stateOf(childAgent.session) : maps.subagentStates.get(childId);
    const run = async () => {
        try {
            if (isLocal && maps.reportedLocalSubagentEnd.delete(childId))
                return;
            const latestCwd = maps.subagentCwds.get(childId) ?? cachedCwd;
            const { payload, spawnCwd } = buildSubagentEndPayload(ctx, agent, state, stateOf, info, childId, latestCwd);
            await sendHook('turn-end', payload, spawnCwd);
        }
        finally {
            maps.subagentStates.delete(childId);
            maps.subagentCwds.delete(childId);
        }
    };
    if (childState) {
        await enqueueLifecycle(childState, run);
    }
    else {
        await run();
    }
}
