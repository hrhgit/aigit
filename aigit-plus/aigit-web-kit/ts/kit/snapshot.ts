// 插件状态快照读取与核对（格式 v2，与 `aigit-plugin-kit/src/snapshot.rs` 一致）。

import fs from "node:fs";
import path from "node:path";
import { cmpStr, type JsonObject, nowSecs } from "./error.ts";
import { canExecute } from "./exe.ts";
import type { Git } from "./git.ts";

export const SNAPSHOT_FILE = "status-snapshot.json";
export const SNAPSHOT_DISABLE_ENV = "AIGIT_NO_SNAPSHOT";
export const SNAPSHOT_MAX_AGE = 60;
const FORMAT = 2;

/** 修改时间（毫秒精度，与 Deno stat 匹配）与字节长度；文件不在为 null。 */
type StampMs = [bigint, bigint] | null;

interface IdleLock {
  path: string;
  probe_guard: string | null;
}

interface SnapshotBasis {
  program: [string, [bigint, bigint]];
  env: Record<string, string>;
  refs: Record<string, string | null>;
  files: Record<string, StampMs>;
  locks: IdleLock[];
}

interface ParsedSnapshot {
  format: number;
  read_at: number;
  basis: SnapshotBasis;
  answer: JsonObject;
}

export interface SnapshotInspection {
  /** 用于两轮快照失效后的依据比对（含锁空闲状态）。 */
  signature: string | null;
  answer: JsonObject | null;
}

function disabled(): boolean {
  const v = Deno.env.get(SNAPSHOT_DISABLE_ENV);
  return v !== undefined && v !== "";
}

/** 用 ES2025 JSON.parse reviver 的 context.source 精确保留 64 位纳秒时间戳为 BigInt。 */
function parseJsonPreservingBigInts(text: string): unknown {
  return JSON.parse(text, (_key, value, context?: { source?: string }) => {
    if (
      typeof value === "number" &&
      context?.source &&
      /^\d+$/.test(context.source) &&
      context.source.length >= 16
    ) {
      return BigInt(context.source);
    }
    return value;
  });
}

function toBigInt(v: unknown): bigint | null {
  if (typeof v === "bigint") return v;
  if (typeof v === "number" && Number.isInteger(v) && v >= 0) return BigInt(v);
  return null;
}

function parseStamp(v: unknown): StampMs | undefined {
  if (v === null) return null;
  if (!Array.isArray(v) || v.length !== 2) return undefined;
  const ns = toBigInt(v[0]);
  const size = toBigInt(v[1]);
  if (ns === null || size === null) return undefined;
  // Rust 写纳秒，Deno stat 精度到毫秒：统一按毫秒比对（Rust 快照要求文件至少 1 秒未改动）。
  return [ns / 1_000_000n, size];
}

function parseSnapshot(filePath: string): ParsedSnapshot | null {
  if (disabled()) return null;
  let raw: unknown;
  try {
    raw = parseJsonPreservingBigInts(Deno.readTextFileSync(filePath));
  } catch {
    return null;
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  if (obj["format"] !== FORMAT) return null;
  const readAt = obj["read_at"];
  if (typeof readAt !== "number" || !Number.isInteger(readAt)) return null;
  const answer = obj["answer"];
  if (!answer || typeof answer !== "object" || Array.isArray(answer)) {
    return null;
  }
  const basisRaw = obj["basis"];
  if (!basisRaw || typeof basisRaw !== "object" || Array.isArray(basisRaw)) {
    return null;
  }
  const b = basisRaw as Record<string, unknown>;
  if (!Array.isArray(b["program"]) || b["program"].length !== 2) return null;
  const progPath = b["program"][0];
  const progStamp = parseStamp(b["program"][1]);
  if (typeof progPath !== "string" || !progStamp) return null;

  const envObj = b["env"];
  if (!envObj || typeof envObj !== "object" || Array.isArray(envObj)) {
    return null;
  }
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(envObj as Record<string, unknown>)) {
    if (typeof v !== "string") return null;
    env[k] = v;
  }

  const refsObj = b["refs"];
  if (!refsObj || typeof refsObj !== "object" || Array.isArray(refsObj)) {
    return null;
  }
  const refs: Record<string, string | null> = {};
  for (const [k, v] of Object.entries(refsObj as Record<string, unknown>)) {
    if (v !== null && typeof v !== "string") return null;
    refs[k] = v;
  }

  const filesObj = b["files"];
  if (!filesObj || typeof filesObj !== "object" || Array.isArray(filesObj)) {
    return null;
  }
  const files: Record<string, StampMs> = {};
  for (const [k, v] of Object.entries(filesObj as Record<string, unknown>)) {
    const st = parseStamp(v);
    if (st === undefined) return null;
    files[k] = st;
  }

  const locksArr = b["locks"];
  if (!Array.isArray(locksArr)) return null;
  const locks: IdleLock[] = [];
  for (const item of locksArr) {
    if (!item || typeof item !== "object" || Array.isArray(item)) return null;
    const lo = item as Record<string, unknown>;
    if (typeof lo["path"] !== "string") return null;
    const pg = lo["probe_guard"];
    if (pg !== undefined && pg !== null && typeof pg !== "string") return null;
    locks.push({ path: lo["path"], probe_guard: pg ?? null });
  }

  return {
    format: FORMAT,
    read_at: readAt,
    basis: {
      program: [progPath, progStamp],
      env,
      refs,
      files,
      locks,
    },
    answer: answer as JsonObject,
  };
}

function statMs(filePath: string): StampMs | undefined {
  try {
    const st = fs.statSync(filePath, { bigint: true });
    return [st.mtimeNs / 1_000_000n, st.size];
  } catch (err) {
    if (
      err && typeof err === "object" &&
      (err as { code?: string }).code === "ENOENT"
    ) {
      return null;
    }
    return undefined;
  }
}

function programStamp(exe: string): [string, [bigint, bigint]] | null {
  try {
    const real = Deno.realPathSync(exe);
    if (!canExecute(real)) return null;
    const st = fs.statSync(real, { bigint: true });
    if (!st.isFile()) return null;
    return [real, [st.mtimeNs / 1_000_000n, st.size]];
  } catch {
    return null;
  }
}

function configEnv(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(Deno.env.toObject())) {
    if (
      k.startsWith("GIT_CONFIG") || k === "HOME" || k === "XDG_CONFIG_HOME"
    ) {
      out[k] = v;
    }
  }
  return out;
}

function isSafeRefName(name: string): boolean {
  if (!name.startsWith("refs/")) return false;
  const parts = name.split("/");
  return parts.every((seg) => seg.length > 0 && seg !== "." && seg !== "..");
}

function openExistingLock(lockPath: string): Deno.FsFile | null | "error" {
  if (!path.isAbsolute(lockPath)) return "error";
  try {
    const st = Deno.lstatSync(lockPath);
    if (!st.isFile) return "error";
    return Deno.openSync(lockPath, { read: true, write: true });
  } catch (err) {
    if (err instanceof Deno.errors.NotFound) return null;
    return "error";
  }
}

function isLockFree(lock: IdleLock): boolean {
  let guard: Deno.FsFile | null = null;
  try {
    if (lock.probe_guard !== null) {
      const g = openExistingLock(lock.probe_guard);
      if (g === "error") return false;
      if (g === null) {
        const main = openExistingLock(lock.path);
        if (main === "error") return false;
        if (main !== null) main.close();
        return main === null;
      }
      if (!g.tryLockSync(true)) {
        g.close();
        return false;
      }
      guard = g;
    }
    const f = openExistingLock(lock.path);
    if (f === "error") return false;
    if (f === null) return true;
    try {
      if (f.tryLockSync(true)) {
        try {
          f.unlockSync();
        } catch {
          // ignore
        }
        return true;
      }
      return false;
    } finally {
      f.close();
    }
  } finally {
    if (guard) {
      try {
        guard.unlockSync();
      } catch {
        // ignore
      }
      guard.close();
    }
  }
}

function serializeBasis(basis: SnapshotBasis, idle: boolean[]): string {
  const sortObj = <T>(rec: Record<string, T>) =>
    Object.keys(rec).sort(cmpStr).map((k) => [k, rec[k]]);
  return JSON.stringify(
    {
      program: [basis.program[0], basis.program[1].map(String)],
      env: sortObj(basis.env),
      refs: sortObj(basis.refs),
      files: Object.keys(basis.files).sort(cmpStr).map((k) => [
        k,
        basis.files[k]?.map(String) ?? null,
      ]),
      locks: basis.locks,
      idle,
    },
  );
}

function stampsMatch(a: StampMs, b: StampMs): boolean {
  if (a === null || b === null) return a === b;
  return a[0] === b[0] && a[1] === b[1];
}

function basisMatches(
  observed: SnapshotBasis,
  saved: SnapshotBasis,
  idle: boolean[],
): boolean {
  if (!idle.every(Boolean)) return false;
  if (
    observed.program[0] !== saved.program[0] ||
    !stampsMatch(observed.program[1], saved.program[1])
  ) {
    return false;
  }
  const envKeys = Object.keys(observed.env);
  if (envKeys.length !== Object.keys(saved.env).length) return false;
  for (const k of envKeys) {
    if (observed.env[k] !== saved.env[k]) return false;
  }
  for (const k of Object.keys(saved.refs)) {
    if (observed.refs[k] !== saved.refs[k]) return false;
  }
  for (const k of Object.keys(saved.files)) {
    if (!stampsMatch(observed.files[k] ?? null, saved.files[k] ?? null)) {
      return false;
    }
  }
  return true;
}

/** 核对快照并保留这次观察。无快照、格式不支持或关闭快照时返回 null。 */
export function inspectSnapshot(
  git: Git,
  pluginDataDir: string,
  executable: string,
): SnapshotInspection | null {
  const snap = parseSnapshot(path.join(pluginDataDir, SNAPSHOT_FILE));
  if (!snap) return null;

  const prog = programStamp(executable);
  if (!prog) return { signature: null, answer: null };

  const files: Record<string, StampMs> = {};
  for (const filePath of Object.keys(snap.basis.files)) {
    if (!path.isAbsolute(filePath)) return { signature: null, answer: null };
    const st = statMs(filePath);
    if (st === undefined) return { signature: null, answer: null };
    files[filePath] = st;
  }

  const refs: Record<string, string | null> = {};
  for (const name of Object.keys(snap.basis.refs)) {
    if (!isSafeRefName(name)) return { signature: null, answer: null };
    refs[name] = git.resolveRefFast(name);
  }

  const observed: SnapshotBasis = {
    program: prog,
    env: configEnv(),
    refs,
    files,
    locks: snap.basis.locks,
  };
  const idle = snap.basis.locks.map(isLockFree);
  const signature = serializeBasis(observed, idle);
  const now = nowSecs();
  const fresh = snap.read_at >= now - SNAPSHOT_MAX_AGE && snap.read_at <= now;
  const answer = fresh && basisMatches(observed, snap.basis, idle)
    ? snap.answer
    : null;
  return { signature, answer };
}
