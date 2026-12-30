// 当前可执行文件路径（保留软链/稳定入口）、文件变更探测（ExeWatch）、脱离终端起进程与进程存活/终止。

import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { Fnv1a64, type JsonObject, type JsonValue } from "./error.ts";
import { isJsonObject } from "./decode.ts";

const HASH_BUF_SIZE = 64 * 1024;
const DEFAULT_LOG_MAX = 5 * 1024 * 1024;
const DEFAULT_LOG_KEEP = 1024 * 1024;

export const LOCATION_VARS: readonly string[] = [
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_INDEX_FILE",
  "GIT_COMMON_DIR",
  "GIT_OBJECT_DIRECTORY",
  "GIT_ALTERNATE_OBJECT_DIRECTORIES",
  "GIT_PREFIX",
];

export const HOOK_ENV_VARS: readonly string[] = [
  "AIGIT_DIR",
  "AIGIT_HOOK",
  "AIGIT_NESTED",
  "AIGIT_IN_PLUGIN_STATUS",
  "AIGIT_LOCKS",
];

export interface FileStamp {
  dev: string;
  ino: string;
  len: number;
  modifiedMs: number;
}

export interface ExeFingerprint {
  stamp: FileStamp;
  digest: string;
}

export type ExeStatus = "same" | "changed" | "unreadable";

export function fileStamp(filePath: string): FileStamp | null {
  try {
    const st = fs.statSync(filePath, { bigint: true });
    if (!st.isFile()) return null;
    return {
      dev: st.dev.toString(),
      ino: st.ino.toString(),
      len: Number(st.size),
      modifiedMs: Number(st.mtimeNs / 1_000_000n),
    };
  } catch {
    return null;
  }
}

export function fileFnv1a64(filePath: string): string {
  const file = Deno.openSync(filePath, { read: true });
  try {
    const hasher = new Fnv1a64();
    const buf = new Uint8Array(HASH_BUF_SIZE);
    while (true) {
      const n = file.readSync(buf);
      if (n === null || n === 0) break;
      hasher.update(buf.subarray(0, n));
    }
    return hasher.finish().toString(16).padStart(16, "0");
  } finally {
    file.close();
  }
}

function sameFileIdentity(a: string, b: string): boolean {
  try {
    const sa = fs.statSync(a, { bigint: true });
    const sb = fs.statSync(b, { bigint: true });
    if (Deno.build.os === "windows") {
      return path.resolve(a).toLowerCase() === path.resolve(b).toLowerCase();
    }
    return sa.dev === sb.dev && sa.ino === sb.ino;
  } catch {
    return false;
  }
}

export function canExecute(filePath: string): boolean {
  try {
    const st = fs.statSync(filePath);
    if (!st.isFile()) return false;
    if (Deno.build.os === "windows") return true;
    return (st.mode & 0o111) !== 0;
  } catch {
    return false;
  }
}

export function findInDir(dir: string, name: string): string | null {
  if (!name || !path.isAbsolute(dir)) return null;
  if (Deno.build.os === "windows") {
    const raw = Deno.env.get("PATHEXT") ?? ".COM;.EXE;.BAT;.CMD";
    const exts = raw.split(";").map((s) => s.trim()).filter((s) =>
      s.startsWith(".") && s.length > 1
    );
    const hasExt = path.extname(name) !== "";
    if (hasExt) {
      const exact = path.join(dir, name);
      if (canExecute(exact)) return exact;
    }
    for (const ext of exts) {
      const cand = path.join(dir, `${name}${ext}`);
      if (canExecute(cand)) return cand;
    }
    if (!hasExt) {
      const plain = path.join(dir, name);
      if (canExecute(plain)) return plain;
    }
    return null;
  }
  const cand = path.join(dir, name);
  return canExecute(cand) ? cand : null;
}

export function onPath(name: string, pathVar?: string): string | null {
  if (!name) return null;
  const raw = pathVar ?? Deno.env.get("PATH");
  if (!raw) return null;
  const sep = Deno.build.os === "windows" ? ";" : ":";
  for (const dir of raw.split(sep)) {
    if (!dir || !path.isAbsolute(dir)) continue;
    const hit = findInDir(dir, name);
    if (hit) return hit;
  }
  return null;
}

function resolveArg0(arg0: string): string | null {
  if (!arg0) return null;
  const hasSep = arg0.includes("/") ||
    (Deno.build.os === "windows" && arg0.includes("\\"));
  if (hasSep) {
    const abs = path.isAbsolute(arg0) ? arg0 : path.resolve(Deno.cwd(), arg0);
    if (canExecute(abs)) return abs;
    return findInDir(path.dirname(abs), path.basename(abs));
  }
  return onPath(arg0);
}

/** 进程启动时通过的路径（保留稳定入口软链，如 `~/.local/aigit/bin/aigit-web`）。 */
export function invokedExe(): string {
  const real = Deno.execPath();
  const arg0 = process.argv0;
  if (arg0) {
    const cand = resolveArg0(arg0);
    if (cand && sameFileIdentity(cand, real)) {
      return cand;
    }
  }
  return real;
}

function stampsEqual(a: FileStamp, b: FileStamp): boolean {
  return a.dev === b.dev && a.ino === b.ino && a.len === b.len &&
    a.modifiedMs === b.modifiedMs;
}

/** 解析 `server.json` 里的 `daemon_exe`（兼容旧 Rust 格式以便换版时准确识别 outdated）。 */
export function checkFingerprintValue(
  raw: JsonValue | undefined,
  exePath: string = invokedExe(),
): { verified: boolean; outdated: boolean } {
  if (!isJsonObject(raw)) {
    return { verified: false, outdated: false };
  }
  const curStamp = fileStamp(exePath);
  if (!curStamp) {
    return { verified: false, outdated: false };
  }
  const stampObj = raw["stamp"];
  if (!isJsonObject(stampObj)) {
    return { verified: false, outdated: false };
  }
  const savedLen = stampObj["len"];
  if (typeof savedLen !== "number") {
    return { verified: false, outdated: false };
  }
  if (savedLen !== curStamp.len) {
    return { verified: true, outdated: true };
  }
  // TS 格式：stamp.dev / stamp.ino / stamp.modifiedMs + hex digest
  const dev = stampObj["dev"];
  const ino = stampObj["ino"];
  const modifiedMs = stampObj["modifiedMs"];
  const digest = raw["digest"];
  if (
    typeof dev === "string" && typeof ino === "string" &&
    typeof modifiedMs === "number" && typeof digest === "string"
  ) {
    const saved: FileStamp = { dev, ino, len: savedLen, modifiedMs };
    if (stampsEqual(curStamp, saved)) {
      return { verified: true, outdated: false };
    }
    try {
      const curDigest = fileFnv1a64(exePath);
      return { verified: true, outdated: curDigest !== digest };
    } catch {
      return { verified: false, outdated: false };
    }
  }
  // 旧 Rust 格式（digest 为数字、id 为 {a, b}）：长度恰巧相同时按 FNV-1a 内容比较。
  if (typeof digest === "number") {
    try {
      const curHex = fileFnv1a64(exePath);
      const curNum = Number(BigInt(`0x${curHex}`));
      return { verified: true, outdated: curNum !== digest };
    } catch {
      return { verified: false, outdated: false };
    }
  }
  return { verified: false, outdated: false };
}

export class ExeWatch {
  readonly exePath: string;
  readonly fingerprint: ExeFingerprint;

  private constructor(exePath: string, fingerprint: ExeFingerprint) {
    this.exePath = exePath;
    this.fingerprint = fingerprint;
  }

  static forCurrentExe(): ExeWatch | null {
    try {
      const exePath = invokedExe();
      const stamp = fileStamp(exePath);
      if (!stamp) return null;
      const digest = fileFnv1a64(exePath);
      return new ExeWatch(exePath, { stamp, digest });
    } catch {
      return null;
    }
  }

  check(): ExeStatus {
    const cur = fileStamp(this.exePath);
    if (!cur) return "unreadable";
    if (stampsEqual(cur, this.fingerprint.stamp)) return "same";
    if (cur.len !== this.fingerprint.stamp.len) return "changed";
    try {
      return fileFnv1a64(this.exePath) !== this.fingerprint.digest
        ? "changed"
        : "same";
    } catch {
      return "unreadable";
    }
  }

  hasChanged(): boolean {
    return this.check() === "changed";
  }

  toJson(): JsonObject {
    return {
      stamp: {
        dev: this.fingerprint.stamp.dev,
        ino: this.fingerprint.stamp.ino,
        len: this.fingerprint.stamp.len,
        modifiedMs: this.fingerprint.stamp.modifiedMs,
      },
      digest: this.fingerprint.digest,
    };
  }
}

export function cleanDetachedEnv(
  extra?: Record<string, string>,
): Record<string, string> {
  const env: Record<string, string> = { ...Deno.env.toObject() };
  for (const key of LOCATION_VARS) delete env[key];
  for (const key of HOOK_ENV_VARS) delete env[key];
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      env[k] = v;
    }
  }
  return env;
}

function trimLogIfLarge(logPath: string): void {
  try {
    const st = Deno.statSync(logPath);
    if (st.size <= DEFAULT_LOG_MAX) return;
    const data = Deno.readFileSync(logPath);
    const keep = data.subarray(Math.max(0, data.length - DEFAULT_LOG_KEEP));
    Deno.writeFileSync(logPath, keep);
  } catch {
    // 日志裁剪失败不影响启动
  }
}

/** 在后台独立进程组启动 `exe args`，输出追加到 `logPath`，不占调用者管道。 */
export function spawnDetached(
  exe: string,
  args: readonly string[],
  cwd: string,
  logPath: string,
  extraEnv?: Record<string, string>,
): number {
  const parent = path.dirname(logPath);
  if (parent) Deno.mkdirSync(parent, { recursive: true });
  trimLogIfLarge(logPath);
  const logFd = fs.openSync(logPath, "a");
  try {
    const child = spawn(exe, [...args], {
      cwd,
      env: cleanDetachedEnv(extraEnv),
      detached: true,
      windowsHide: true,
      stdio: ["ignore", logFd, logFd],
    });
    child.unref();
    if (typeof child.pid !== "number" || child.pid <= 0) {
      throw new Error(`启动后台进程 ${exe} 失败`);
    }
    return child.pid;
  } finally {
    fs.closeSync(logFd);
  }
}

/** 换版交接：释放锁和端口后，沿原入口路径拉起新程序。 */
export function handoff(
  watch: ExeWatch,
  args: readonly string[],
  cwd: string,
  logPath: string,
): void {
  spawnDetached(watch.exePath, args, cwd, logPath);
}

export function isProcessAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  if (Deno.build.os === "linux") {
    try {
      const stat = Deno.readTextFileSync(`/proc/${pid}/stat`);
      const idx = stat.lastIndexOf(")");
      if (idx >= 0) {
        const state = stat.slice(idx + 1).trim().split(/\s+/)[0];
        if (state === "Z" || state === "X") return false;
      }
    } catch {
      // 回退到信号探测
    }
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    const code = (err as { code?: string })?.code;
    return code === "EPERM";
  }
}

export function killPid(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    if (Deno.build.os === "windows") {
      Deno.kill(pid, "SIGKILL");
    } else {
      process.kill(pid, "SIGKILL");
    }
    return true;
  } catch {
    return false;
  }
}

export function homeDir(): string | null {
  const home = Deno.env.get("HOME");
  if (home) return home;
  if (Deno.build.os === "windows") {
    const drive = Deno.env.get("HOMEDRIVE");
    const hpath = Deno.env.get("HOMEPATH");
    if (drive && hpath) return `${drive}${hpath}`;
    return Deno.env.get("USERPROFILE") ?? null;
  }
  return null;
}
