import type { AigitDshConfig, HookOutcome, HookReply } from './types.js';
export declare function spawnHookDetailed(config: AigitDshConfig, hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal): Promise<HookOutcome>;
export declare function spawnHook(config: AigitDshConfig, hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal): Promise<HookReply>;
