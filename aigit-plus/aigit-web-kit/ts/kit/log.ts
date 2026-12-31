// 插件统一日志：`<数据目录>/log/<程序名>.jsonl`（格式与 docs/plugins/logs.md 及 samples/ 对齐）。

import path from "node:path";
import type { KitError } from "./error.ts";
import { discoverDirs } from "./git.ts";
import { tryLockExclusiveWithinSync, writeAtomic } from "./lock.ts";
import { writeStderr } from "./out.ts";

export const LOG_DIR = "log";
export const BARE_LOG_DIR = "aigit-log";
const MAX_BYTES = 1 << 20; // 1 MiB
const QUIET_MS = 10 * 60 * 1000;
const MAX_REPEATS = 64;
const MAX_TEXT_BYTES = 4000;
const LOCK_WAIT_MS = 50;

export type LogLevel = "info" | "warn" | "error";

export interface LogRow {
  time_ms: number;
  level: LogLevel;
  program: string;
  code?: string;
  text: string;
  at?: string;
  cmd?: string;
  dir?: string;
  agent?: string;
  pid: number;
  ran_ms: number;
  count?: number;
  last_ms?: number;
}

interface RunState {
  settingsProbe: boolean;
  program: string;
  startedMs: number;
  cmd: string | null;
  startDir: string | null;
}

let runState: RunState | null = null;
let sceneDir: string | null = null;
let sceneAgent: string | null = null;
let sceneFallback: string | null = null;

/** 子命令（最多两个词）和 `-C` 的目录；与 Rust `log::parse` 及 `samples/cases.json` 完全一致。 */
export function parseLoggedArgs(
  args: readonly string[],
): { cmd: string | null; dir: string | null } {
  const words: string[] = [];
  let start: string | null = null;
  const isPlain = (s: string) => /^[A-Za-z0-9_-]+$/.test(s);
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "-C") {
      if (i + 1 < args.length) {
        start = args[++i]!;
      }
      continue;
    }
    if (words.length === 0 && arg.startsWith("-")) {
      continue;
    }
    if (arg.startsWith("-") || arg.length > 40 || !isPlain(arg)) {
      break;
    }
    words.push(arg);
    if (words.length === 2) break;
  }
  return { cmd: words.length > 0 ? words.join(" ") : null, dir: start };
}

/** 去掉开头的 `aigit-<名字>:` / `aigit-<名字>：` 前缀，过长的按 UTF-8 字节截断。 */
export function tidyLogText(text: string): string {
  let s = text.trim();
  const sepIdx = s.search(/[:：]/);
  if (sepIdx >= 0) {
    const head = s.slice(0, sepIdx);
    if (head.startsWith("aigit-") && !head.includes(" ")) {
      s = s.slice(sepIdx + 1).trim();
    }
  }
  const enc = new TextEncoder();
  if (enc.encode(s).length <= MAX_TEXT_BYTES) return s;
  let bytes = 0;
  let i = 0;
  while (i < s.length) {
    const cp = s.codePointAt(i);
    if (cp === undefined) break;
    const step = cp > 0xffff ? 2 : 1;
    const chBytes = enc.encode(s.slice(i, i + step)).length;
    if (bytes + chBytes > MAX_TEXT_BYTES) break;
    bytes += chBytes;
    i += step;
  }
  return `${s.slice(0, i)}…`;
}

function rowLast(row: LogRow): number {
  return row.last_ms ?? row.time_ms;
}

function sameRow(a: LogRow, b: LogRow): boolean {
  return a.level === b.level &&
    (a.code ?? null) === (b.code ?? null) &&
    a.text === b.text &&
    (a.at ?? null) === (b.at ?? null) &&
    (a.dir ?? null) === (b.dir ?? null);
}

/** 合并重复日志行（与 Rust `log::fold` 及 `samples/cases.json` 完全一致）。 */
export function foldLogRows(repeats: LogRow[], row: LogRow): LogRow[] {
  const now = row.time_ms;
  const out: LogRow[] = [];
  const live: LogRow[] = [];
  for (const old of repeats) {
    if (now - rowLast(old) < QUIET_MS) {
      live.push(old);
    } else if (old.count !== undefined) {
      out.push(old);
    }
  }
  repeats.length = 0;
  repeats.push(...live);

  const hit = repeats.find((old) => sameRow(old, row));
  if (hit) {
    hit.count = (hit.count ?? 1) + 1;
    hit.last_ms = now;
    return out;
  }
  if (repeats.length >= MAX_REPEATS) {
    let minIdx = 0;
    for (let i = 1; i < repeats.length; i++) {
      if (rowLast(repeats[i]!) < rowLast(repeats[minIdx]!)) minIdx = i;
    }
    const evicted = repeats[minIdx]!;
    repeats[minIdx] = repeats[repeats.length - 1]!;
    repeats.pop();
    if (evicted.count !== undefined) out.push(evicted);
  }
  repeats.push({ ...row });
  out.push(row);
  return out;
}

export function logBegin(program: string, args: readonly string[]): void {
  if (runState !== null) return;
  const { cmd, dir } = parseLoggedArgs(args);
  runState = {
    settingsProbe: Deno.env.get("AIGIT_SETTINGS_PROBE") !== undefined &&
      args.length === 2 && args[0] === "settings" && args[1] === "--json",
    program,
    startedMs: Date.now(),
    cmd,
    startDir: dir,
  };
}

export function logAbout(dir?: string | null, agent?: string | null): void {
  if (dir) sceneDir = dir;
  if (agent) sceneAgent = agent;
}

/** 所在仓库没有中心时，日志写进这个目录（没有就建）。 */
export function logFallback(dir: string): void {
  sceneFallback = dir;
}

export function logFailed(err: KitError): void {
  if (runState?.settingsProbe) return;
  logWrite("error", err.code, err.message);
}

export function logWarn(text: string, code?: string, at?: string): void {
  writeStderr(text);
  logWrite("warn", code ?? null, text, at);
}

export function logNote(code: string, text: string, at?: string): void {
  logWrite("info", code, text, at);
}

export function logWrite(
  level: LogLevel,
  code: string | null,
  text: string,
  at?: string,
): void {
  if (!runState) return;
  const start = sceneDir ?? runState.startDir ?? safeCwd();
  if (!start) return;
  logWriteIn(start, level, code, text, at);
}

function safeCwd(): string | null {
  try {
    return Deno.cwd();
  } catch {
    return null;
  }
}

export function logWriteIn(
  dir: string,
  level: LogLevel,
  code: string | null,
  text: string,
  at?: string,
): void {
  if (!runState) return;
  let dirs: ReturnType<typeof discoverDirs> | null = null;
  try {
    dirs = discoverDirs(dir, false);
  } catch {
    dirs = null;
  }
  let logDir: string | null = null;
  if (dirs) {
    const dataDir = path.join(dirs.commonDir, "aigit");
    try {
      if (Deno.statSync(dataDir).isDirectory) {
        logDir = path.join(dataDir, LOG_DIR);
      }
    } catch {
      // ignore
    }
  }
  if (logDir === null) {
    logDir = sceneFallback;
  }
  if (logDir === null) return;
  const shownDir = dirs ? (dirs.worktree ?? dirs.commonDir) : dir;
  const agent = sceneAgent ?? Deno.env.get("AIGIT_AGENT") ?? undefined;
  const row: LogRow = {
    time_ms: Date.now(),
    level,
    program: runState.program,
    ...(code ? { code } : {}),
    text: tidyLogText(text),
    ...(at ? { at } : {}),
    ...(runState.cmd ? { cmd: runState.cmd } : {}),
    dir: shownDir,
    ...(agent ? { agent } : {}),
    pid: Deno.pid,
    ran_ms: Math.max(0, Date.now() - runState.startedMs),
  };
  try {
    appendRow(logDir, row);
  } catch {
    // 写日志失败不影响正事
  }
}

function appendRow(logDir: string, row: LogRow): void {
  Deno.mkdirSync(logDir, { recursive: true });
  const jsonlPath = path.join(logDir, `${row.program}.jsonl`);
  const repeatsPath = path.join(logDir, `${row.program}.repeats.json`);
  const lockPath = path.join(logDir, `${row.program}.lock`);
  const lock = tryLockExclusiveWithinSync(lockPath, LOCK_WAIT_MS);
  if (!lock) {
    writeRows(jsonlPath, [row]);
    return;
  }
  try {
    const repeats = readRepeats(repeatsPath);
    const rows = foldLogRows(repeats, row);
    if (rows.length > 0) {
      try {
        if (Deno.statSync(jsonlPath).size >= MAX_BYTES) {
          Deno.renameSync(jsonlPath, `${jsonlPath}.1`);
        }
      } catch {
        // 文件尚不存在
      }
      writeRows(jsonlPath, rows);
    }
    writeAtomic(repeatsPath, JSON.stringify(repeats));
  } finally {
    lock.release();
  }
}

function readRepeats(repeatsPath: string): LogRow[] {
  try {
    const parsed = JSON.parse(Deno.readTextFileSync(repeatsPath));
    return Array.isArray(parsed) ? (parsed as LogRow[]) : [];
  } catch {
    return [];
  }
}

function writeRows(jsonlPath: string, rows: readonly LogRow[]): void {
  const payload = rows.map((r) => `${JSON.stringify(r)}\n`).join("");
  Deno.writeTextFileSync(jsonlPath, payload, { append: true, create: true });
}
