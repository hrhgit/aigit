import type { DshAgent, DshContext, DshSession, DshUserMessage, SessionState } from './types.js';
export declare function createAigitMessage(text: string): DshUserMessage;
export declare function subagentIdOf(session: DshSession | undefined): string | undefined;
export declare function resolveSubagentParent(session: DshSession | undefined, parentSession?: DshSession): {
    parent_is_root?: true;
    parent?: string;
    root_session?: string;
};
export declare function buildSubagent(session: DshSession | undefined, parentSession?: DshSession): Record<string, unknown> | undefined;
export declare function resolveCwd(ctx: DshContext, session: DshSession | undefined, state: SessionState): string | undefined;
export declare function countActiveJobs(ctx: DshContext, sessionId: string | undefined): number | null;
export declare function countActiveSubagents(ctx: DshContext, agent: DshAgent | undefined, state: SessionState): number | null;
export declare function inferOpenTurnStopReason(session: DshSession | undefined, turn: number | undefined): string;
export declare function summarizeToolResult(toolName: string, result: unknown, downstream?: unknown): Record<string, unknown>;
export declare function basePayload(hook: string, dshEvent: string, session: DshSession | undefined, cwd: string | undefined, ctx?: DshContext): Record<string, unknown>;
export declare function buildSubagentEndPayload(ctx: DshContext, parentAgent: DshAgent, parentState: SessionState, stateOf: (session: DshSession | undefined) => SessionState, info: Record<string, unknown>, childId: string, cachedChildCwd?: string): {
    payload: Record<string, unknown>;
    spawnCwd: string | undefined;
};
