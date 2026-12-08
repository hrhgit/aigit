import type { AigitDshConfig, HookReply } from './types.js';
export declare function spawnHook(config: AigitDshConfig, hook: string, payload: Record<string, unknown>, cwd: string | undefined, signal?: AbortSignal): Promise<HookReply>;
