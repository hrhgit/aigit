import type { AigitDshConfig, DshAgent, DshContext, DshSession, DshSessionHeader, DshUserMessage, HookCaller, HookOutcome, HookReply, WakeAddress, WakeServer } from './types.js';
import { createAigitMessage, summarizeToolResult } from './payload.js';
import { spawnHook, spawnHookDetailed } from './spawn.js';
import { handleWakeRequest, startWakeServer } from './wake.js';
export type { AigitDshConfig, DshAgent, DshContext, DshSession, DshSessionHeader, DshUserMessage, HookCaller, HookOutcome, HookReply, WakeAddress, WakeServer, };
export { createAigitMessage, handleWakeRequest, spawnHook, spawnHookDetailed, startWakeServer, summarizeToolResult, };
export declare const name = "aigit-agent";
export declare const inject: string[];
export declare function wire(ctx: DshContext, callHook: HookCaller): void;
export declare function apply(ctx: DshContext, config?: AigitDshConfig): void;
declare const _default: {
    name: string;
    inject: string[];
    apply: typeof apply;
};
export default _default;
