export interface AigitDshConfig {
    /** Use the configured DSH adapter path verbatim. Defaults to `aigit-agent-dsh` on PATH. */
    executable?: string;
    /** Timeout in milliseconds for ordinary hooks; defaults to 10000. */
    timeoutMs?: number;
    /** Timeout in milliseconds for `turn-end` (which may wait for landing); defaults to 630000. */
    turnEndTimeoutMs?: number;
}
export interface DshUserMessage {
    id: string;
    role: 'user';
    content: {
        type: 'text';
        text: string;
    }[];
    source: {
        kind: string;
    };
}
export type HookReply = {
    action: 'nothing';
} | {
    action: 'context';
    text: string;
} | {
    action: 'deny';
    reason: string;
} | {
    action: 'continue';
    reason: string;
};
export interface HookOutcome {
    reply: HookReply;
    ok: boolean;
}
export type HookCaller = (hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal) => HookReply | Promise<HookReply>;
export interface DshSessionHeader {
    id?: string;
    cwd?: string;
    origin?: string;
    agentPreset?: string;
    parentSession?: string;
    delegationDepth?: number;
}
export interface DshSession {
    id?: string;
    header?: DshSessionHeader;
    seq?: number;
    eventAt?: (seq: number) => {
        type?: string;
        data?: unknown;
    } | undefined;
}
export interface DshAgent {
    id?: string;
    status?: string;
    session: DshSession;
    ctx?: {
        on?: (event: string, listener: (...args: any[]) => unknown) => () => void;
    };
    inject?: (message: DshUserMessage) => void;
    steer?: (message: DshUserMessage) => void;
    followup?: (message: DshUserMessage) => void;
}
export interface DshContext {
    on: (event: string, listener: (...args: any[]) => unknown) => unknown;
    get?: (key: string) => any;
    effect?: (execute: () => (() => void) | void) => unknown;
    logger?: {
        warn?: (format: unknown, ...params: unknown[]) => void;
    };
}
export interface WakeAddress {
    port: number;
    token: string;
}
export interface WakeServer {
    getAddress: () => Promise<WakeAddress | undefined>;
    close: () => void;
}
export interface TrackedSubagent {
    id: string;
    local: boolean;
    cwd?: string;
}
export interface SessionState {
    cwd?: string;
    continuedTurn?: number;
    continuedFallback: boolean;
    lastStoppingTurn?: number;
    disposed: boolean;
    lifecycleTail: Promise<void>;
    subagents: Map<string, TrackedSubagent>;
    subagentListenersAttached: boolean;
}
export declare const NOTHING: HookReply;
export declare function isRecord(value: unknown): value is Record<string, unknown>;
export declare function nonEmptyString(value: unknown): string | undefined;
