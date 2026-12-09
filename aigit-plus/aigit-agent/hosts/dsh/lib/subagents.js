import { isRecord, nonEmptyString } from './types.js';
import { buildSubagentEndPayload, resolveCwd, subagentIdOf } from './payload.js';
const MAX_TRACKED_SUBAGENTS = 512;
export function enqueueLifecycle(state, task) {
    const next = state.lifecycleTail.then(task, task);
    state.lifecycleTail = next.catch(() => { });
    return next;
}
function boundedSet(map, key, value, limit) {
    if (!map.has(key) && map.size >= limit) {
        const oldest = map.keys().next().value;
        if (oldest !== undefined)
            map.delete(oldest);
    }
    map.set(key, value);
}
export function createSubagentTracker(ctx, sendHook, stateOf) {
    const maps = {
        reportedLocalSubagentEnd: new Set(),
        subagentCwds: new Map(),
        subagentStates: new Map(),
    };
    function rememberSubagent(session, state, cwd) {
        if (session?.header?.origin !== 'subagent')
            return;
        const id = subagentIdOf(session);
        if (id === undefined)
            return;
        boundedSet(maps.subagentStates, id, state, MAX_TRACKED_SUBAGENTS);
        if (cwd !== undefined)
            boundedSet(maps.subagentCwds, id, cwd, MAX_TRACKED_SUBAGENTS);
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
        if (maps.reportedLocalSubagentEnd.size >= MAX_TRACKED_SUBAGENTS) {
            const oldest = maps.reportedLocalSubagentEnd.values().next().value;
            if (oldest !== undefined)
                maps.reportedLocalSubagentEnd.delete(oldest);
        }
        maps.reportedLocalSubagentEnd.add(id);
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
    if (childCwd !== undefined)
        boundedSet(maps.subagentCwds, info.id, childCwd, MAX_TRACKED_SUBAGENTS);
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
