import type { DshContext, WakeServer } from './types.js';
type WakeResponse = {
    ok: true;
} | {
    ok: false;
    why: string;
};
export declare function handleWakeRequest(ctx: DshContext, expectedToken: string, rawLine: string): WakeResponse;
export declare function startWakeServer(ctx: DshContext): WakeServer;
export {};
