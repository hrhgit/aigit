import { NOTHING, isRecord } from './types.js';
import { basePayload, countActiveJobs, countActiveSubagents, createAigitMessage, inferOpenTurnStopReason, resolveCwd, summarizeToolResult, } from './payload.js';
import { spawnHook, spawnHookDetailed } from './spawn.js';
import { createSubagentTracker, enqueueLifecycle } from './subagents.js';
import { handleWakeRequest, startWakeServer } from './wake.js';
export { createAigitMessage, handleWakeRequest, spawnHook, spawnHookDetailed, startWakeServer, summarizeToolResult, };
export const name = 'aigit-agent';
export const inject = ['tools', 'sessions', 'agents'];
/** Foreground/background tools matching `aigit-agent hosts --emit-matchers` (`src/hosts/dsh/tools.rs`). */
const FOREGROUND_HOLD_TOOLS = new Set(['bash', 'pwsh', 'terminal_send', 'run_code', 'apply_patch']);
const BACKGROUND_HOLD_TOOLS = new Set([]);
const BACKGROUND_BOOL_KEYS = ['run_in_background'];
function shouldForwardBeforeTool(toolName, toolInput) {
    if (process.env.AIGIT_AGENT_LOG || process.env.AIGIT_AGENT_REPLY)
        return true;
    if (BACKGROUND_BOOL_KEYS.some(key => toolInput[key] === true))
        return true;
    return FOREGROUND_HOLD_TOOLS.has(toolName) || BACKGROUND_HOLD_TOOLS.has(toolName);
}
function isAbnormalTurnEndReason(reason) {
    if (reason === undefined || reason === null)
        return false;
    if (typeof reason === 'string')
        return reason !== 'completed';
    if (isRecord(reason) && typeof reason.kind === 'string')
        return reason.kind !== 'completed';
    return false;
}
function createRuntime(ctx, callOutcome) {
    const wake = startWakeServer(ctx);
    const states = new WeakMap();
    async function sendHook(hook, payload, cwd, signal) {
        const addr = await wake.getAddress();
        const enriched = addr ? { ...payload, aigit_wake: addr } : payload;
        return callOutcome(hook, enriched, cwd, signal);
    }
    function newState() {
        return {
            continuedFallback: false,
            disposed: false,
            lifecycleTail: Promise.resolve(),
            subagents: new Map(),
            subagentListenersAttached: false,
        };
    }
    function stateOf(session) {
        if (!session)
            return newState();
        let state = states.get(session);
        if (!state) {
            state = newState();
            states.set(session, state);
        }
        return state;
    }
    return {
        ctx,
        sendHook,
        stateOf,
        ...createSubagentTracker(ctx, sendHook, stateOf),
    };
}
async function handleTurnEnd(rt, session, state, data) {
    const { ctx, sendHook, rememberSubagent, markLocalSubagentEnded, unmarkLocalSubagentEnded } = rt;
    await enqueueLifecycle(state, async () => {
        if (state.disposed)
            return;
        const turn = isRecord(data) && typeof data.turn === 'number' ? data.turn : undefined;
        const reason = isRecord(data) ? data.reason : undefined;
        const continued = turn === undefined ? state.continuedFallback : state.continuedTurn === turn;
        if (turn === undefined || state.continuedTurn === turn)
            state.continuedTurn = undefined;
        state.continuedFallback = false;
        const alreadyReported = turn !== undefined &&
            state.lastStoppingTurn === turn &&
            !(state.lastStoppingReason === 'completed' && isAbnormalTurnEndReason(reason));
        state.lastStoppingTurn = undefined;
        state.lastStoppingReason = undefined;
        if (alreadyReported)
            return;
        const cwd = resolveCwd(ctx, session, state);
        rememberSubagent(session, state, cwd);
        const agent = typeof session.id === 'string'
            ? ctx.get?.('agents')?.get?.(session.id)
            : undefined;
        const activeJobs = countActiveJobs(ctx, session.id);
        const activeSubagents = countActiveSubagents(ctx, agent, state);
        const settlingLocal = !(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0);
        const marked = settlingLocal && markLocalSubagentEnded(session);
        const { ok } = await sendHook('turn-end', {
            ...basePayload('turn-end', 'turn/end', session, cwd),
            ...(turn !== undefined ? { turn } : {}),
            ...(reason !== undefined ? { stop_reason: reason } : {}),
            active_jobs: activeJobs,
            active_subagents: activeSubagents,
            continued,
        }, cwd);
        if (marked && !ok)
            unmarkLocalSubagentEnded(session);
    });
}
function attachSessionLifecycle(rt) {
    const { ctx, sendHook, stateOf, attachSubagentTracking, rememberSubagent, forgetSubagentState } = rt;
    ctx.on('agent/created', async (payload) => {
        if (!isRecord(payload) || !isRecord(payload.agent))
            return;
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        if (state.disposed)
            return;
        attachSubagentTracking(agent, state);
        const source = typeof payload.source === 'string' ? payload.source : 'startup';
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        await enqueueLifecycle(state, async () => {
            if (state.disposed)
                return;
            const cwd = resolveCwd(ctx, session, state);
            rememberSubagent(session, state, cwd);
            const { reply } = await sendHook('session-start', { ...basePayload('session-start', 'agent/created', session, cwd), source }, cwd, signal);
            if (reply.action === 'context' && reply.text) {
                agent.inject?.(createAigitMessage(reply.text));
            }
        });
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
            rememberSubagent(session, state, data.cwd);
            return;
        }
        if (type === 'compaction/end') {
            if (state.disposed || (isRecord(data) && data.error !== undefined))
                return;
            await enqueueLifecycle(state, async () => {
                if (state.disposed)
                    return;
                const cwd = resolveCwd(ctx, session, state);
                rememberSubagent(session, state, cwd);
                const { reply } = await sendHook('session-start', { ...basePayload('session-start', 'compaction/end', session, cwd), source: 'compact' }, cwd);
                if (reply.action === 'context' && reply.text && typeof session.id === 'string') {
                    const agent = ctx.get?.('agents')?.get?.(session.id);
                    agent?.inject?.(createAigitMessage(reply.text));
                }
            });
            return;
        }
        if (type === 'turn/end') {
            await handleTurnEnd(rt, session, state, data);
        }
    });
    ctx.on('session/disposed', async (rawSession) => {
        if (!isRecord(rawSession))
            return;
        const session = rawSession;
        const state = stateOf(session);
        await enqueueLifecycle(state, async () => {
            state.disposed = true;
            forgetSubagentState(session);
            const cwd = resolveCwd(ctx, session, state);
            await sendHook('session-end', basePayload('session-end', 'session/disposed', session, cwd), cwd);
        });
    });
}
function attachStepHooks(rt) {
    const { ctx, sendHook, stateOf, attachSubagentTracking, rememberSubagent } = rt;
    ctx.on('agent/pre-step', async (payload, next) => {
        const decision = await next();
        if (!isRecord(payload) || !isRecord(payload.agent) || !isRecord(decision) || decision.kind !== 'enter') {
            return decision;
        }
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        if (state.disposed)
            return decision;
        attachSubagentTracking(agent, state);
        const step = typeof payload.step === 'number' && payload.step >= 1 ? payload.step : 1;
        const turn = typeof payload.turn === 'number' ? payload.turn : undefined;
        const decisionMessages = Array.isArray(decision.messages) ? decision.messages : [];
        const claimedMessages = Array.isArray(payload.messages) ? payload.messages : [];
        if (step === 1 && decisionMessages.length === 0 && claimedMessages.length === 0) {
            return decision;
        }
        const hook = step === 1 ? 'turn-start' : 'before-model';
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        let out = decision;
        await enqueueLifecycle(state, async () => {
            if (state.disposed)
                return;
            const cwd = resolveCwd(ctx, session, state);
            rememberSubagent(session, state, cwd);
            const { reply } = await sendHook(hook, { ...basePayload(hook, 'agent/pre-step', session, cwd), ...(turn !== undefined ? { turn } : {}), step }, cwd, signal);
            if (reply.action === 'context' && reply.text) {
                out = { ...decision, messages: [...decisionMessages, createAigitMessage(reply.text)] };
            }
        });
        return out;
    });
}
function attachToolHooks(rt) {
    const { ctx, sendHook, stateOf, attachSubagentTracking, rememberSubagent } = rt;
    ctx.on('tools/pre-execute', async (exec, next) => {
        const decision = await next();
        if (!isRecord(exec) || typeof exec.name !== 'string')
            return decision;
        if (isRecord(decision) && (decision.kind === 'deny' || decision.kind === 'block'))
            return decision;
        const toolInput = isRecord(exec.arguments) ? exec.arguments : {};
        if (!shouldForwardBeforeTool(exec.name, toolInput))
            return decision;
        const agent = isRecord(exec.agent) ? exec.agent : undefined;
        const session = agent?.session;
        const state = stateOf(session);
        if (state.disposed)
            return decision;
        if (agent)
            attachSubagentTracking(agent, state);
        const signal = exec.signal instanceof AbortSignal ? exec.signal : undefined;
        await enqueueLifecycle(state, async () => {
            if (state.disposed)
                return;
            const cwd = resolveCwd(ctx, session, state);
            rememberSubagent(session, state, cwd);
            const { reply } = await sendHook('before-tool', {
                ...basePayload('before-tool', 'tools/pre-execute', session, cwd),
                tool_name: exec.name,
                ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
                tool_input: toolInput,
            }, cwd, signal);
            if (reply.action === 'context' && reply.text) {
                agent?.inject?.(createAigitMessage(reply.text));
            }
        });
        return decision;
    });
    ctx.on('tools/post-execute', async (exec, result, next) => {
        const downstream = await next();
        if (!isRecord(exec) || typeof exec.name !== 'string')
            return downstream;
        const toolName = exec.name;
        const agent = isRecord(exec.agent) ? exec.agent : undefined;
        const session = agent?.session;
        const state = stateOf(session);
        if (state.disposed)
            return downstream;
        if (agent)
            attachSubagentTracking(agent, state);
        let out = downstream;
        await enqueueLifecycle(state, async () => {
            if (state.disposed)
                return;
            const cwd = resolveCwd(ctx, session, state);
            rememberSubagent(session, state, cwd);
            // Do not bind `exec.signal`: aborted tools may have partially edited disk
            // and still need `after-tool` to publish and release foreground holds (S-14).
            const { reply } = await sendHook('after-tool', {
                ...basePayload('after-tool', 'tools/post-execute', session, cwd),
                tool_name: toolName,
                ...(typeof exec.callId === 'string' && exec.callId.length > 0 ? { call_id: exec.callId } : {}),
                tool_input: isRecord(exec.arguments) ? exec.arguments : {},
                tool_result: summarizeToolResult(toolName, result, downstream),
            }, cwd);
            if (reply.action === 'context' && reply.text) {
                const msg = createAigitMessage(reply.text);
                if (downstream === undefined) {
                    out = { kind: 'accept', additionalContexts: [msg] };
                }
                else if (isRecord(downstream)) {
                    const existing = Array.isArray(downstream.additionalContexts) ? downstream.additionalContexts : [];
                    out = { ...downstream, additionalContexts: [...existing, msg] };
                }
                else {
                    console.error(`[aigit-dsh] tools/post-execute: cannot attach context to non-object downstream (${typeof downstream})`);
                }
            }
        });
        return out;
    });
}
function attachTurnStopping(rt) {
    const { ctx, sendHook, stateOf, attachSubagentTracking, rememberSubagent, markLocalSubagentEnded, unmarkLocalSubagentEnded, } = rt;
    ctx.on('agent/turn-stopping', async (payload) => {
        if (!isRecord(payload) || !isRecord(payload.agent))
            return;
        const agent = payload.agent;
        const session = agent.session;
        const state = stateOf(session);
        if (state.disposed)
            return;
        attachSubagentTracking(agent, state);
        rememberSubagent(session, state, resolveCwd(ctx, session, state));
        const turn = typeof payload.turn === 'number' ? payload.turn : undefined;
        const signal = payload.signal instanceof AbortSignal ? payload.signal : undefined;
        const abortedAtStop = signal?.aborted === true;
        // Mark synchronously BEFORE queueing onto `lifecycleTail` so a same-tick
        // parent `subagent/end` sees the in-flight local turn-end (M-04).
        const preJobs = countActiveJobs(ctx, session?.id);
        const preSubagents = countActiveSubagents(ctx, agent, state);
        const preSettling = !(preJobs && preJobs > 0) && !(preSubagents && preSubagents > 0);
        let marked = preSettling && markLocalSubagentEnded(session);
        await enqueueLifecycle(state, async () => {
            if (state.disposed) {
                if (marked)
                    unmarkLocalSubagentEnded(session);
                return;
            }
            const continued = turn !== undefined ? state.continuedTurn === turn : state.continuedFallback;
            const stopReason = abortedAtStop || signal?.aborted ? 'aborted' : inferOpenTurnStopReason(session, turn);
            const cwd = resolveCwd(ctx, session, state);
            rememberSubagent(session, state, cwd);
            const activeJobs = countActiveJobs(ctx, session?.id);
            const activeSubagents = countActiveSubagents(ctx, agent, state);
            const settlingLocal = !(activeJobs && activeJobs > 0) && !(activeSubagents && activeSubagents > 0);
            if (settlingLocal && !marked) {
                marked = markLocalSubagentEnded(session);
            }
            else if (!settlingLocal && marked) {
                unmarkLocalSubagentEnded(session);
                marked = false;
            }
            // Do not pass the turn's `AbortSignal` to `turn-end`: an aborted turn must
            // still reach `aigit-agent` to publish and release holds (S-14).
            const { reply, ok } = await sendHook('turn-end', {
                ...basePayload('turn-end', 'agent/turn-stopping', session, cwd),
                ...(turn !== undefined ? { turn } : {}),
                stop_reason: stopReason,
                active_jobs: activeJobs,
                active_subagents: activeSubagents,
                continued,
            }, cwd);
            if (!ok) {
                if (marked)
                    unmarkLocalSubagentEnded(session);
                return;
            }
            if (reply.action === 'continue' && reply.reason) {
                if (marked)
                    unmarkLocalSubagentEnded(session);
                if (turn !== undefined) {
                    state.continuedTurn = turn;
                    state.lastStoppingTurn = undefined;
                    state.lastStoppingReason = undefined;
                }
                else {
                    state.continuedFallback = true;
                }
                agent.steer?.(createAigitMessage(reply.reason));
            }
            else {
                if (turn !== undefined) {
                    state.lastStoppingTurn = turn;
                    state.lastStoppingReason = stopReason;
                }
                else {
                    state.continuedFallback = false;
                }
            }
        });
    });
}
function wireWithOutcome(ctx, callOutcome) {
    const rt = createRuntime(ctx, callOutcome);
    attachSessionLifecycle(rt);
    attachStepHooks(rt);
    attachToolHooks(rt);
    attachTurnStopping(rt);
}
export function wire(ctx, callHook) {
    wireWithOutcome(ctx, async (hook, payload, cwd, signal) => {
        try {
            const reply = await callHook(hook, payload, cwd, signal);
            return { reply, ok: true };
        }
        catch {
            return { reply: NOTHING, ok: false };
        }
    });
}
export function apply(ctx, config = {}) {
    wireWithOutcome(ctx, (hook, payload, cwd, signal) => spawnHookDetailed(config, hook, payload, cwd, signal));
}
export default { name, inject, apply };
