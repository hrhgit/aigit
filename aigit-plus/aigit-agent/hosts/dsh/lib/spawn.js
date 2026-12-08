import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { NOTHING, isRecord } from './types.js';
const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_TURN_END_TIMEOUT_MS = 60_000;
const MAX_STDERR_BYTES = 4096;
function parseReply(raw) {
    const trimmed = raw.trim();
    if (!trimmed)
        return NOTHING;
    try {
        const parsed = JSON.parse(trimmed);
        if (!isRecord(parsed) || typeof parsed.action !== 'string')
            return NOTHING;
        switch (parsed.action) {
            case 'nothing':
                return NOTHING;
            case 'context':
                return typeof parsed.text === 'string' ? { action: 'context', text: parsed.text } : NOTHING;
            case 'continue':
                return typeof parsed.reason === 'string' ? { action: 'continue', reason: parsed.reason } : NOTHING;
            default:
                return NOTHING;
        }
    }
    catch {
        return NOTHING;
    }
}
export function spawnHook(config, hook, payload, cwd, signal) {
    if (signal?.aborted)
        return Promise.resolve(NOTHING);
    const executable = config.executable ?? 'aigit-agent';
    const limitMs = hook === 'turn-end'
        ? (config.turnEndTimeoutMs ?? DEFAULT_TURN_END_TIMEOUT_MS)
        : (config.timeoutMs ?? DEFAULT_TIMEOUT_MS);
    const spawnCwd = typeof cwd === 'string' && cwd.length > 0 && existsSync(cwd) ? cwd : undefined;
    const detached = process.platform !== 'win32';
    return new Promise(done => {
        let child;
        try {
            child = spawn(executable, ['hook', 'dsh', hook], {
                ...(spawnCwd ? { cwd: spawnCwd } : {}),
                detached,
                stdio: ['pipe', 'pipe', 'pipe'],
            });
        }
        catch {
            done(NOTHING);
            return;
        }
        let settled = false;
        const killChild = () => {
            if (detached && child.pid) {
                try {
                    process.kill(-child.pid, 'SIGKILL');
                    return;
                }
                catch {
                    // Fall back to direct child kill.
                }
            }
            try {
                child.kill('SIGKILL');
            }
            catch {
                // Process already exited.
            }
        };
        const onAbort = () => {
            killChild();
            finish(NOTHING);
        };
        const finish = (reply) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            signal?.removeEventListener('abort', onAbort);
            done(reply);
        };
        const timer = setTimeout(() => {
            killChild();
            finish(NOTHING);
        }, limitMs);
        signal?.addEventListener('abort', onAbort, { once: true });
        let stdout = '';
        let stderr = '';
        child.stdout.setEncoding('utf8');
        child.stdout.on('data', (chunk) => {
            stdout += chunk;
        });
        child.stderr.setEncoding('utf8');
        child.stderr.on('data', (chunk) => {
            if (stderr.length < MAX_STDERR_BYTES) {
                stderr += chunk.slice(0, MAX_STDERR_BYTES - stderr.length);
            }
        });
        child.on('error', (err) => {
            console.error(`[aigit-dsh] ${hook}: spawn failed: ${err.message}`);
            finish(NOTHING);
        });
        child.stdin.on('error', () => {
            // Broken pipe settles via close or timeout.
        });
        child.on('close', code => {
            const diag = stderr.trim();
            if (diag) {
                console.error(`[aigit-dsh] ${hook}: ${diag}`);
            }
            if (code !== 0) {
                finish(NOTHING);
                return;
            }
            finish(parseReply(stdout));
        });
        child.stdin.end(JSON.stringify(payload));
    });
}
