import type { DshAgent, DshContext, DshSession, HookOutcome, SessionState } from './types.js';
export type OutcomeCaller = (hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal) => Promise<HookOutcome>;
export declare function enqueueLifecycle(state: SessionState, task: () => Promise<void>): Promise<void>;
export interface SubagentTracker {
    attachSubagentTracking: (agent: DshAgent, state: SessionState) => void;
    rememberSubagent: (session: DshSession | undefined, state: SessionState, cwd: string | undefined) => void;
    forgetSubagentState: (session: DshSession | undefined) => void;
    markLocalSubagentEnded: (session: DshSession | undefined) => boolean;
    unmarkLocalSubagentEnded: (session: DshSession | undefined) => void;
}
export declare function createSubagentTracker(ctx: DshContext, sendHook: OutcomeCaller, stateOf: (session: DshSession | undefined) => SessionState): SubagentTracker;
