// 跨平台 OS 文件锁（Unix flock + FD_CLOEXEC，Windows LockFileEx，与 Rust File::try_lock 互斥）
// 以及原子写文件与 AIGIT_RUN_LOCK 监听。

import path from "node:path";
import { KitError } from "./error.ts";

let nextTmpSeq = 0;

/** 拒绝符号链接，按需建父目录并打开或创建锁文件。 */
function openLockFileNoFollow(lockPath: string, create: boolean): Deno.FsFile {
  if (create) {
    const parent = path.dirname(lockPath);
    if (parent) {
      Deno.mkdirSync(parent, { recursive: true });
    }
  }
  try {
    const info = Deno.lstatSync(lockPath);
    if (info.isSymlink) {
      throw new KitError("io", `锁路径不能是符号链接：${lockPath}`);
    }
  } catch (err) {
    if (err instanceof KitError) throw err;
    if (!(err instanceof Deno.errors.NotFound)) throw err;
    if (!create) throw err;
  }
  const file = Deno.openSync(lockPath, {
    read: true,
    write: true,
    create,
  });
  try {
    const after = Deno.lstatSync(lockPath);
    if (after.isSymlink) {
      file.close();
      throw new KitError("io", `锁路径不能是符号链接：${lockPath}`);
    }
  } catch (err) {
    file.close();
    throw err;
  }
  return file;
}

/** 持有的排他文件锁；释放时先显式 unlockSync() 再 close()。 */
export class FileLock {
  private file: Deno.FsFile | null;

  constructor(file: Deno.FsFile) {
    this.file = file;
  }

  release(): void {
    const f = this.file;
    if (!f) return;
    this.file = null;
    try {
      f.unlockSync();
    } catch {
      // 关闭前尽力解锁
    }
    try {
      f.close();
    } catch {
      // ignore
    }
  }
}

/** 非阻塞拿排他锁；已被别人拿着返回 null。 */
export function tryLockExclusive(lockPath: string): FileLock | null {
  const file = openLockFileNoFollow(lockPath, true);
  try {
    if (file.tryLockSync(true)) {
      return new FileLock(file);
    }
    file.close();
    return null;
  } catch (err) {
    file.close();
    throw err;
  }
}

/** 在 timeoutMs 内反复尝试拿排他锁（仅用于短持锁如写日志）。 */
export function tryLockExclusiveWithinSync(
  lockPath: string,
  timeoutMs: number,
): FileLock | null {
  const deadline = Date.now() + timeoutMs;
  while (true) {
    const lock = tryLockExclusive(lockPath);
    if (lock) return lock;
    if (Date.now() >= deadline) return null;
    sleepSync(10);
  }
}

/** 同步短睡，使用 Atomics.wait 避免忙等。 */
export function sleepSync(ms: number): void {
  if (ms <= 0) return;
  const buf = new SharedArrayBuffer(4);
  const view = new Int32Array(buf);
  Atomics.wait(view, 0, 0, ms);
}

/** 不建文件地探测锁文件是否正被别人锁着。文件不存在返回 false。 */
export function probeLockBusy(lockPath: string): boolean {
  let stat: Deno.FileInfo;
  try {
    stat = Deno.lstatSync(lockPath);
  } catch (err) {
    if (err instanceof Deno.errors.NotFound) return false;
    throw err;
  }
  if (stat.isSymlink) {
    throw new KitError("io", `锁路径不能是符号链接：${lockPath}`);
  }
  let file: Deno.FsFile;
  try {
    file = Deno.openSync(lockPath, {
      read: true,
      write: true,
    });
  } catch (err) {
    if (err instanceof Deno.errors.NotFound) return false;
    throw err;
  }
  try {
    if (file.tryLockSync(true)) {
      try {
        file.unlockSync();
      } catch {
        // ignore
      }
      return false;
    }
    return true;
  } finally {
    file.close();
  }
}

/** 监听 AIGIT_RUN_LOCK：启动者退出或被杀后，共享锁探通即判定运行结束。 */
export class RunLockWatch {
  private readonly lockPath: string;
  private nextCheckMs = 0;

  private constructor(lockPath: string) {
    this.lockPath = lockPath;
  }

  static fromEnv(): RunLockWatch | null {
    const value = Deno.env.get("AIGIT_RUN_LOCK");
    if (!value) return null;
    return new RunLockWatch(value);
  }

  /** 每秒最多探测一次。能拿到共享锁就立即释放，返回 true 表示启动者已结束。 */
  ended(): boolean {
    const now = Date.now();
    if (now < this.nextCheckMs) return false;
    this.nextCheckMs = now + 1000;
    let file: Deno.FsFile;
    try {
      file = Deno.openSync(this.lockPath, {
        read: true,
        write: Deno.build.os === "windows",
      });
    } catch (err) {
      if (err instanceof Deno.errors.NotFound) return true;
      if (
        Deno.build.os === "windows" &&
        err instanceof Deno.errors.PermissionDenied
      ) {
        return true;
      }
      return false;
    }
    try {
      if (!file.tryLockSync(false)) {
        return false;
      }
      try {
        file.unlockSync();
      } catch {
        // ignore
      }
      return true;
    } catch {
      return false;
    } finally {
      file.close();
    }
  }
}

/** 原子写文件：独立临时文件 + syncSync + renameSync，避免并发覆写半截文件。 */
export function writeAtomic(
  filePath: string,
  content: string | Uint8Array,
): void {
  const parent = path.dirname(filePath);
  if (parent) {
    Deno.mkdirSync(parent, { recursive: true });
  }
  const base = path.basename(filePath) || "state";
  const seq = nextTmpSeq++;
  const tmp = path.join(parent, `${base}.${Deno.pid}.${seq}.tmp`);
  const bytes = typeof content === "string"
    ? new TextEncoder().encode(content)
    : content;
  let f: Deno.FsFile | null = null;
  try {
    f = Deno.openSync(tmp, { write: true, create: true, truncate: true });
    let off = 0;
    while (off < bytes.length) {
      const n = f.writeSync(bytes.subarray(off));
      if (n <= 0) break;
      off += n;
    }
    f.syncSync();
    f.close();
    f = null;
    Deno.renameSync(tmp, filePath);
  } catch (err) {
    if (f) {
      try {
        f.close();
      } catch {
        // ignore
      }
    }
    try {
      Deno.removeSync(tmp);
    } catch {
      // ignore
    }
    throw err;
  }
}
