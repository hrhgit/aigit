import { isRecord, nonEmptyString } from './types.js';
import { basePayload, buildSubagentEndPayload, countActiveJobs, countActiveSubagents, createAigitMessage, inferOpenTurnStopReason, resolveCwd, subagentIdOf, summarizeToolResult, } from './payload.js';
import { spawnHook } from './spawn.js';
import { handleWakeRequest, startWakeServer } from './wake.js';
export { createAigitMessage, handleWakeRequest, spawnHook, startWakeServer, summarizeToolResult };
export const name = 'aigit-agent';
export const inject = ['tools', 'sessions', 'agents'];
export function wire(ctx, callHook) {
    const wake = startWakeServer(ctx);
    const states = new WeakMap();
    const reportedLocalSubagentEnd = new Set();
    async function sendHook(hook, payload, cwd, signal) {
        const addr = await wake.getAddress();
        const enriched = addr ? { ...payload, aigit_wake: addr } : payload;
        return callHook(hook, enriched, cwd, signal);
    }
    function stateOf(session) {
        if (!session) {
            return {
                continuedFallback: false,
                subagents: new Map(),
                subagentListenersAttached: false,
            };
        }
        let state = states.get(session);
        if (!state) {
            state = {
                continuedFallback: false,
                subagents: new Map(),
                subagentListenersAttached: false,
            };
            states.set(session, state);
        }
        return state;
    }
    function markLocalSubagentEnded(session) {
        if (session?.header?.origin !== 'subagent')
            return;
        const id = subagentIdOf(session);
        if (id !== undefined)
            reportedLocalSubagentEnd.add(id);
    }
    function attachSubagentTracking(agent, state) {
        if (state.subagentListenersAttached || typeof agent.ctx?.on !== 'function')
            return;
        state.subagentListenersAttached = true;
        agent.ctx.on('subagent/start', (info) => {
            if (!isRecord(info) || typeof info.runId !== 'string' || typeof info.id !== 'string')
                return;
            state.subagents.set(info.runId, { id: info.id, local: info.local === true });
            reportedLocalSubagentEnd.delete(info.id);
        });
        agent.ctx.on('subagent/end', async (info) => {
            if (!isRecord(info))
                return;
            const tracked = typeof info.runId === 'string' ? state.subagents.get(info.runId) : undefined;
            if (typeof info.runId === 'string') {
                state.subagents.delete(info.runId);
            }
            const childId = nonEmptyString(info.id) ?? tracked?.id;
            if (childId === undefined)
                return;
            const isLocal = info.local === true || (info.local === undefined && tracked?.local === true);
            if (isLocal && reportedLocalSubagentEnd.delete(childId))
                return;
            const { payload, spawnCwd } = buildSubagentEndPayload(ctx, agent, state, stateOf, info, childId);
            await sendHook('turn-end', payload, spawnCwd);
        });
    }
    ctx.on('agent/created', async (payload) => {
        if (!isRecord(payload) || !isRecord(payload.agent))
            return;
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        attachSubagentTracking(agent, state);
        const cwd = resolveCwd(ctx, session, state);
        const source = typeof payload.source === 'string' ? payload.source : 'startup';
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        const reply = await sendHook('session-start', {
            ...basePayload('session-start', 'agent/created', session, cwd),
            source,
        }, cwd, signal);
        if (reply.action === 'context' && reply.text) {
            agent.inject?.(createAigitMessage(reply.text));
        }
    });
    ctx.on('session/event', async (rawSession, rawEvent) => {
        if (!isRecord(rawSession) || !isRecord(rawEvent))
            return;
        const session = rawSession;
        const state = stateOf(session);
        const type = rawEvent.type;
        const data = rawEvent.data;
        if (type === 'working-directory/change' && isRecord(data) && typeof data.cwd === 'string') {
            state.cwd = data.cwd;
            return;
        }
        if (type === 'compaction/end') {
            if (isRecord(data) && data.error !== undefined)
                return;
            const cwd = resolveCwd(ctx, session, state);
            const reply = await sendHook('session-start', {
                ...basePayload('session-start', 'compaction/end', session, cwd),
                source: 'compact',
            }, cwd);
            if (reply.action === 'context' && reply.text && typeof session.id === 'string') {
                const agent = ctx.get?.('agents')?.get?.(session.id);
                agent?.inject?.(createAigitMessage(reply.text));
            }
            return;
        }
        if (type === 'turn/end') {
            const turn = isRecord(data) && typeof data.turn === 'number' ? data.turn : undefined;
            const reason = isRecord(data) ? data.reason : undefined;
            const continued = turn === undefined ? state.continuedFallback : state.continuedTurn === turn;
            if (turn === undefined || state.continuedTurn === turn) {
                state.continuedTurn = undefined;
            }
            state.continuedFallback = false;
            if (turn !== undefined && state.lastStoppingTurn === turn) {
                state.lastStoppingTurn = undefined;
                return;
            }
            state.lastStoppingTurn = undefined;
            const cwd = resolveCwd(ctx, session, state);
            const agent = typeof session.id === 'string'
                ? ctx.get?.('agents')?.get?.(session.id)
                : undefined;
            const activeJobs = countActiveJobs(ctx, session.id);
            const activeSubagents = countActiveSubagents(ctx, agent, state);
            await sendHook('turn-end', {
                ...basePayload('turn-end', 'turn/end', session, cwd),
                ...(turn !== undefined ? { turn } : {}),
                ...(reason !== undefined ? { stop_reason: reason } : {}),
                active_jobs: activeJobs,
                active_subagents: activeSubagents,
                continued,
            }, cwd);
            if (!(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0)) {
                markLocalSubagentEnded(session);
            }
        }
    });
    ctx.on('session/disposed', async (rawSession) => {
        if (!isRecord(rawSession))
            return;
        const session = rawSession;
        const id = subagentIdOf(session);
        if (id !== undefined)
            reportedLocalSubagentEnd.delete(id);
        const state = stateOf(session);
        const cwd = resolveCwd(ctx, session, state);
        await sendHook('session-end', basePayload('session-end', 'session/disposed', session, cwd), cwd);
    });
    ctx.on('agent/pre-step', async (payload, next) => {
        const decision = await next();
        if (!isRecord(payload) || !isRecord(payload.agent) || !isRecord(decision) || decision.kind !== 'enter') {
            return decision;
        }
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        attachSubagentTracking(agent, state);
        const step = typeof payload.step === 'number' && payload.step >= 1 ? payload.step : 1;
        const turn = typeof payload.turn === 'number' ? payload.turn : undefined;
        const decisionMessages = Array.isArray(decision.messages) ? decision.messages : [];
        const claimedMessages = Array.isArray(payload.messages) ? payload.messages : [];
        if (step === 1 && decisionMessages.length === 0 && claimedMessages.length === 0) {
            return decision;
        }
        const hook = step === 1 ? 'turn-start' : 'before-model';
        const cwd = resolveCwd(ctx, session, state);
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        const reply = await sendHook(hook, {
            ...basePayload(hook, 'agent/pre-step', session, cwd),
            ...(turn !== undefined ? { turn } : {}),
            step,
        }, cwd, signal);
        if (reply.action === 'context' && reply.text) {
            return {
                ...decision,
                messages: [...decisionMessages, createAigitMessage(reply.text)],
            };
        }
        return decision;
    });
    ctx.on('tools/pre-execute', async (exec, next) => {
        if (!isRecord(exec) || typeof exec.name !== 'string')
            return next();
        const toolInput = isRecord(exec.arguments) ? exec.arguments : {};
        const testOverride = Boolean(process.env.AIGIT_AGENT_LOG || process.env.AIGIT_AGENT_REPLY);
        const startsBackground = toolInput.run_in_background === true ||
            exec.name === 'subagent' ||
            exec.name === 'subagent_fork' ||
            exec.name === 'subagent_claude_code' ||
            exec.name === 'subagent_codex';
        if (!testOverride && !startsBackground)
            return next();
        const agent = isRecord(exec.agent) ? exec.agent : undefined;
        const session = agent?.session;
        const state = stateOf(session);
        if (agent)
            attachSubagentTracking(agent, state);
        const cwd = resolveCwd(ctx, session, state);
        const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined;
        const reply = await sendHook('before-tool', {
            ...basePayload('before-tool', 'tools/pre-execute', session, cwd),
            tool_name: exec.name,
            ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
            tool_input: toolInput,
        }, cwd, signal);
        if (reply.action === 'context' && reply.text) {
            agent?.inject?.(createAigitMessage(reply.text));
        }
        return next();
    });
    ctx.on('tools/post-execute', async (exec, result, next) => {
        const downstream = await next();
        if (!isRecord(exec) || typeof exec.name !== 'string')
            return downstream;
        const agent = isRecord(exec.agent) ? exec.agent : undefined;
        const session = agent?.session;
        const state = stateOf(session);
        if (agent)
            attachSubagentTracking(agent, state);
        const cwd = resolveCwd(ctx, session, state);
        const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined;
        const reply = await sendHook('after-tool', {
            ...basePayload('after-tool', 'tools/post-execute', session, cwd),
            tool_name: exec.name,
            ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
            tool_input: isRecord(exec.arguments) ? exec.arguments : {},
            tool_result: summarizeToolResult(exec.name, result, downstream),
        }, cwd, signal);
        if (reply.action === 'context' && reply.text && isRecord(downstream)) {
            const existing = Array.isArray(downstream.additionalContexts) ? downstream.additionalContexts : [];
            return {
                ...downstream,
                additionalContexts: [...existing, createAigitMessage(reply.text)],
            };
        }
        return downstream;
    });
    ctx.on('agent/turn-stopping', async (payload) => {
        if (!isRecord(payload) || !isRecord(payload.agent))
            return;
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        attachSubagentTracking(agent, state);
        const turn = typeof payload.turn === 'number' ? payload.turn : undefined;
        if (turn !== undefined)
            state.lastStoppingTurn = turn;
        const continued = turn !== undefined ? state.continuedTurn === turn : state.continuedFallback;
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        const stopReason = signal?.aborted ? 'aborted' : inferOpenTurnStopReason(session, turn);
        const cwd = resolveCwd(ctx, session, state);
        const activeJobs = countActiveJobs(ctx, session?.id);
        const activeSubagents = countActiveSubagents(ctx, agent, state);
        const reply = await sendHook('turn-end', {
            ...basePayload('turn-end', 'agent/turn-stopping', session, cwd),
            ...(turn !== undefined ? { turn } : {}),
            stop_reason: stopReason,
            active_jobs: activeJobs,
            active_subagents: activeSubagents,
            continued,
        }, cwd, signal);
        if (reply.action === 'continue' && reply.reason) {
            if (turn !== undefined) {
                state.continuedTurn = turn;
                state.lastStoppingTurn = undefined;
            }
            else {
                state.continuedFallback = true;
            }
            agent.steer?.(createAigitMessage(reply.reason));
        }
        else {
            if (turn === undefined) {
                state.continuedFallback = false;
            }
            if (!(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0)) {
                markLocalSubagentEnded(session);
            }
        }
    });
}
export function apply(ctx, config = {}) {
    wire(ctx, (hook, payload, cwd, signal) => spawnHook(config, hook, payload, cwd, signal));
}
export default { name, inject, apply };
