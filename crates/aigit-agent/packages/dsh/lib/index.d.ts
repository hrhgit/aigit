export declare const name = "aigit-agent";
export declare const inject: string[];
export interface AigitDshConfig {
    /** Path or name of the aigit-agent executable; defaults to `aigit-agent` on PATH. */
    executable?: string;
    /** Timeout in milliseconds for ordinary hooks; defaults to 10000. */
    timeoutMs?: number;
    /** Timeout in milliseconds for `turn-end` (which may wait for landing); defaults to 30000. */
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
    action: 'deny';
    reason: string;
} | {
    action: 'context';
    text: string;
} | {
    action: 'continue';
    reason: string;
};
export type HookCaller = (hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal) => HookReply | Promise<HookReply>;
export interface DshSession {
    id?: string;
    header?: {
        cwd?: string;
        origin?: string;
        agentPreset?: string;
    };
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
}
export interface DshContext {
    on: (event: string, listener: (...args: any[]) => unknown) => unknown;
    get?: (key: string) => any;
}
export declare function createAigitMessage(text: string): DshUserMessage;
export declare function summarizeToolResult(toolName: string, result: unknown, downstream?: unknown): Record<string, unknown>;
export declare function wire(ctx: DshContext, callHook: HookCaller): void;
export declare function spawnHook(config: AigitDshConfig, hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal): Promise<HookReply>;
export declare function apply(ctx: DshContext, config?: AigitDshConfig): void;
declare const _default: {
    name: string;
    inject: string[];
    apply: typeof apply;
};
export default _default;
