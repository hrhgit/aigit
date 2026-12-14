import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { NOTHING, isRecord } from './types.js';
const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_TURN_END_TIMEOUT_MS = 630_000;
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
            case 'deny':
                return typeof parsed.reason === 'string' ? { action: 'deny', reason: parsed.reason } : NOTHING;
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
function killProcessTree(pid, detached, fallbackKill) {
    if (detached && pid) {
        try {
            process.kill(-pid, 'SIGKILL');
            return;
        }
        catch {
            // Fall back to direct child kill.
        }
    }
    else if (process.platform === 'win32' && pid) {
        try {
            // Kill the entire child tree on Windows so timed-out hooks do not leave
            // orphan `aigit`/`git` subprocesses holding repository locks (M-15).
            const killer = spawn('taskkill', ['/T', '/F', '/PID', String(pid)], {
                windowsHide: true,
                stdio: 'ignore',
            });
            killer.on('error', () => {
                try {
                    fallbackKill();
                }
                catch {
                    // Process already exited.
                }
            });
            killer.unref();
            return;
        }
        catch {
            // Fall back to direct child kill.
        }
    }
    try {
        fallbackKill();
    }
    catch {
        // Process already exited.
    }
}
export function spawnHookDetailed(config, hook, payload, cwd, signal) {
    if (signal?.aborted)
        return Promise.resolve({ reply: NOTHING, ok: false });
    const executable = config.executable ?? 'aigit-agent-dsh';
    const limitMs = hook === 'turn-end'
        ? (config.turnEndTimeoutMs ?? DEFAULT_TURN_END_TIMEOUT_MS)
        : (config.timeoutMs ?? DEFAULT_TIMEOUT_MS);
    const nativeEvent = payload.dsh_event;
    if (typeof nativeEvent !== 'string' || nativeEvent.length === 0) {
        console.error(`[aigit-agent] ${hook}: missing native dsh_event`);
        return Promise.resolve({ reply: NOTHING, ok: false });
    }
    const spawnCwd = typeof cwd === 'string' && cwd.length > 0 && existsSync(cwd) ? cwd : undefined;
    const detached = process.platform !== 'win32';
    return new Promise(done => {
        let child;
        try {
            child = spawn(executable, ['hook', nativeEvent], {
                ...(spawnCwd ? { cwd: spawnCwd } : {}),
                detached,
                windowsHide: true,
                stdio: ['pipe', 'pipe', 'pipe'],
            });
        }
        catch {
            done({ reply: NOTHING, ok: false });
            return;
        }
        let settled = false;
        const killChild = () => killProcessTree(child.pid, detached, () => child.kill('SIGKILL'));
        const finish = (outcome) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            signal?.removeEventListener('abort', onAbort);
            done(outcome);
        };
        const onAbort = () => {
            killChild();
            finish({ reply: NOTHING, ok: false });
        };
        const timer = setTimeout(() => {
            killChild();
            finish({ reply: NOTHING, ok: false });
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
        child.on('error', err => {
            console.error(`[aigit-agent] ${hook}: spawn failed: ${err.message}`);
            finish({ reply: NOTHING, ok: false });
        });
        child.stdin.on('error', () => {
            // Broken pipe settles via close or timeout.
        });
        child.on('close', code => {
            const diag = stderr.trim();
            if (diag) {
                console.error(`[aigit-agent] ${hook}: ${diag}`);
            }
            if (code !== 0) {
                finish({ reply: NOTHING, ok: false });
                return;
            }
            finish({ reply: parseReply(stdout), ok: true });
        });
        child.stdin.end(JSON.stringify(payload));
    });
}
export function spawnHook(config, hook, payload, cwd, signal) {
    return spawnHookDetailed(config, hook, payload, cwd, signal).then(outcome => outcome.reply);
}
