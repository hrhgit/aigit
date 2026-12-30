// 服务的起停：`start`、`stop`、`status`、`tick`，和服务本身（`_serve`）。

import fs from "node:fs";
import path from "node:path";
import {
  formatSocketAddr,
  httpCall,
  parseHostPort,
} from "@aigit/web-kit/http.ts";
import {
  aigitExe,
  checkPoints,
  daemonRegister,
  requirePlugins,
  setRegisteredPoints,
} from "@aigit/web-kit/kit/aigit.ts";
import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  type JsonObject,
  type JsonValue,
  KitError,
  nowSecs,
} from "@aigit/web-kit/kit/error.ts";
import {
  checkFingerprintValue,
  ExeWatch,
  handoff,
  invokedExe,
  isProcessAlive,
  killPid,
  spawnDetached,
} from "@aigit/web-kit/kit/exe.ts";
import type { Git } from "@aigit/web-kit/kit/git.ts";
import {
  probeLockBusy,
  RunLockWatch,
  tryLockExclusive,
  writeAtomic,
} from "@aigit/web-kit/kit/lock.ts";
import { logNote, logWarn } from "@aigit/web-kit/kit/log.ts";
import { writeStderr } from "@aigit/web-kit/kit/out.ts";
import { loadConfig } from "./config.ts";
import { NAME, REGISTER_POINTS, REQUIRED_PLUGINS } from "./constants.ts";
import { type FetchCache, Source } from "./fetch.ts";
import { newToken } from "./guard.ts";
import { Hub } from "./hub.ts";
import { handleConnection, respondBusy } from "./routes.ts";
import { Watcher } from "./watch.ts";

/** 等服务起来、停下最多等多久（毫秒）。 */
const WAIT_MS = 15_000;
/** 同时最多开着多少个连接。 */
const MAX_CONNECTIONS = 128;
/** 一条 aigit 命令最多等多久（毫秒）。 */
const COMMAND_TIMEOUT_MS = 10_000;

function sleepAsync(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function readJsonFile(filePath: string): JsonObject | null {
  try {
    const parsed = JSON.parse(Deno.readTextFileSync(filePath)) as JsonValue;
    return isJsonObject(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function removeFileQuiet(filePath: string): void {
  try {
    Deno.removeSync(filePath);
  } catch {
    // ignore
  }
}

function isDir(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

/** 服务在数据目录下的几个文件。 */
export class Paths {
  readonly dir: string;
  readonly lock: string;
  readonly infoPath: string;
  readonly failed: string;
  readonly log: string;

  constructor(git: Git) {
    this.dir = path.join(git.dataDir, "web");
    this.lock = path.join(this.dir, "server.lock");
    this.infoPath = path.join(this.dir, "server.json");
    this.failed = path.join(this.dir, "start-failed.json");
    this.log = path.join(this.dir, "server.log");
  }

  /** 有服务在跑没有：锁被别人拿着就是有。不建任何目录。 */
  running(): boolean {
    return probeLockBusy(this.lock);
  }

  /** 服务写下的 `server.json`。 */
  info(): JsonObject | null {
    return readJsonFile(this.infoPath);
  }

  /** 尝试拿锁并清掉上次崩溃残留的 `server.json`；若锁已被在跑的服务拿着，不动它并返回 false。 */
  cleanStaleInfo(): boolean {
    const lock = tryLockExclusive(this.lock);
    if (!lock) return false;
    try {
      removeFileQuiet(this.infoPath);
      return true;
    } finally {
      lock.release();
    }
  }

  static writeJson(filePath: string, value: JsonValue): void {
    writeAtomic(filePath, JSON.stringify(value));
  }
}

function addrOf(info: JsonObject | null): string | null {
  if (!info) return null;
  const addr = info["addr"];
  if (typeof addr !== "string") return null;
  return parseHostPort(addr) !== null ? addr : null;
}

function infoPid(info: JsonObject | null): number | null {
  if (!info) return null;
  const pid = info["pid"];
  return typeof pid === "number" && Number.isInteger(pid) && pid > 0
    ? pid
    : null;
}

/** `server.json` 里的 PID 是否还活着；崩溃遗留的旧文件里是死 PID，不能当成当前持锁服务。 */
function isLiveInfo(info: JsonObject | null): info is JsonObject {
  const pid = infoPid(info);
  return pid !== null && isProcessAlive(pid);
}

/** `server.json` 是否已经就绪（而非启动窗口期写下的 `"starting"` 占位）。 */
function isReady(info: JsonObject | null): info is JsonObject {
  return info !== null &&
    info["state"] !== "starting" &&
    typeof info["url"] === "string" &&
    addrOf(info) !== null;
}

/** `server.json` 所指的服务是否真在 `/api/health` 上以同一 PID 应答（防旧 PID 被复用）。 */
async function healthMatchesAsync(info: JsonObject): Promise<boolean> {
  const addr = addrOf(info);
  const pid = infoPid(info);
  if (!addr || pid === null) return false;
  try {
    const res = await httpCall(addr, "GET", "/api/health", [], 2000);
    if (res.status !== 200) return false;
    const body = JSON.parse(res.body) as JsonValue;
    return isJsonObject(body) && body["pid"] === pid;
  } catch {
    return false;
  }
}

/** 等正在启动中的服务就绪；若期间它退出了返回 null，超时抛错。 */
async function waitReadyAsync(
  paths: Paths,
  withinMs: number,
): Promise<JsonObject | null> {
  const deadline = Date.now() + withinMs;
  while (true) {
    if (!paths.running()) return null;
    const info = paths.info();
    if (
      info !== null &&
      isReady(info) &&
      isLiveInfo(info) &&
      await healthMatchesAsync(info)
    ) {
      return info;
    }
    if (Date.now() >= deadline) {
      throw new KitError(
        "timeout",
        `已在启动的服务 ${
          Math.floor(withinMs / 1000)
        } 秒内没就绪，看 ${paths.log}`,
      );
    }
    await sleepAsync(50);
  }
}

/** 锚定到稳定的主仓库顶层（普通仓库）或 git 公共目录（裸仓库），不绑在可删除的附属 worktree 上。 */
export function workdir(git: Git, _start: string): string {
  if (path.basename(git.commonDir) === ".git") {
    const parent = path.dirname(git.commonDir);
    if (parent && parent !== git.commonDir && isDir(parent)) {
      return parent;
    }
  }
  return git.commonDir;
}

/** `aigit web install`：先核对依赖插件，再按 `REGISTER_POINTS` 登记（不自动起服务）。 */
export function install(git: Git, cwd: string): JsonObject {
  requirePlugins(git, cwd, NAME, REQUIRED_PLUGINS);
  return setRegisteredPoints(git, NAME, REGISTER_POINTS, true);
}

/** `aigit web uninstall`：在跑就先停，再按 `REGISTER_POINTS` 撤掉登记。 */
export async function uninstallAsync(git: Git): Promise<JsonObject> {
  let stopped = false;
  if (
    new Paths(git).running() || git.configLocal("aigit.daemon.web") !== null
  ) {
    const s = await stopAsync(git);
    stopped = s["stopped"] === true;
  }
  const out = setRegisteredPoints(git, NAME, REGISTER_POINTS, false);
  const changed = stopped || out["changed"] === true;
  out["changed"] = changed;
  out["stopped"] = stopped;
  return out;
}

/** `aigit web start`：没在跑就在后台起一个，等它能回答了再返回。 */
export async function startAsync(
  git: Git,
  startDir: string,
): Promise<JsonObject> {
  const paths = new Paths(git);
  requirePlugins(git, startDir, NAME, REQUIRED_PLUGINS);
  loadConfig(git);
  const added = daemonRegister(git, NAME, true);
  try {
    return await startServiceAsync(git, startDir, paths);
  } catch (err) {
    if (added) {
      try {
        daemonRegister(git, NAME, false);
      } catch {
        // ignore
      }
    }
    throw err;
  }
}

export async function tickAsync(git: Git, startDir: string): Promise<void> {
  const paths = new Paths(git);
  if (
    !paths.running() && git.configLocal("aigit.daemon.web") === "v1"
  ) {
    await startServiceAsync(git, startDir, paths);
  }
}

function normalizeFailedCode(v: JsonValue | undefined): string {
  switch (v) {
    case "listen":
    case "not_local":
    case "config":
    case "aigit":
    case "missing_dependency":
      return v;
    default:
      return "serve";
  }
}

async function startServiceAsync(
  git: Git,
  startDir: string,
  paths: Paths,
): Promise<JsonObject> {
  requirePlugins(git, startDir, NAME, REQUIRED_PLUGINS);
  if (paths.running()) {
    const info = await waitReadyAsync(paths, WAIT_MS);
    if (info) {
      return {
        ok: true,
        running: true,
        started: false,
        url: fieldOrNull(info, "url"),
        pid: fieldOrNull(info, "pid"),
      };
    }
  }
  loadConfig(git);
  Deno.mkdirSync(paths.dir, { recursive: true });
  if (!paths.cleanStaleInfo()) {
    const info = await waitReadyAsync(paths, WAIT_MS);
    if (info) {
      return {
        ok: true,
        running: true,
        started: false,
        url: fieldOrNull(info, "url"),
        pid: fieldOrNull(info, "pid"),
      };
    }
  }
  removeFileQuiet(paths.failed);
  const nonce = newToken();
  const cwd = workdir(git, startDir);
  const exe = invokedExe();
  const pid = spawnDetached(
    exe,
    ["-C", cwd, "_serve", "--nonce", nonce],
    cwd,
    paths.log,
    { AIGIT_EXE: aigitExe() },
  );

  const deadline = Date.now() + WAIT_MS;
  while (Date.now() < deadline) {
    const info = paths.info();
    if (info && info["nonce"] === nonce && isReady(info)) {
      return {
        ok: true,
        running: true,
        started: true,
        url: fieldOrNull(info, "url"),
        pid: fieldOrNull(info, "pid"),
      };
    }
    const failed = readJsonFile(paths.failed);
    if (failed && failed["nonce"] === nonce) {
      if (failed["error"] === "already_running") {
        const ready = await waitReadyAsync(paths, WAIT_MS);
        if (ready) {
          return {
            ok: true,
            running: true,
            started: false,
            url: fieldOrNull(ready, "url"),
            pid: fieldOrNull(ready, "pid"),
          };
        }
      }
      const msg = typeof failed["message"] === "string"
        ? failed["message"]
        : "服务没能起来";
      throw new KitError(normalizeFailedCode(failed["error"]), msg);
    }
    await sleepAsync(50);
  }
  throw new KitError(
    "timeout",
    `服务（进程 ${pid}）${
      Math.floor(WAIT_MS / 1000)
    } 秒内没起来，看 ${paths.log}`,
  );
}

/** `aigit web stop`：请服务自己退出，不理（或仍在启动窗口）就杀掉。 */
export async function stopAsync(git: Git): Promise<JsonObject> {
  daemonRegister(git, NAME, false);
  const paths = new Paths(git);
  if (!paths.running()) {
    try {
      paths.cleanStaleInfo();
    } catch {
      // ignore
    }
    return { ok: true, running: false, stopped: false };
  }

  const waitGone = async (withinMs: number): Promise<boolean> => {
    const deadline = Date.now() + withinMs;
    while (Date.now() < deadline) {
      if (!paths.running()) return true;
      await sleepAsync(50);
    }
    return false;
  };

  const waitInfo = Date.now() + 500;
  while (paths.running() && Date.now() < waitInfo) {
    const cur = paths.info();
    if (isLiveInfo(cur) && isReady(cur)) break;
    await sleepAsync(25);
  }

  const rawInfo = paths.info();
  const info = isLiveInfo(rawInfo) ? rawInfo : null;
  let graceful = false;
  const addr = info && isReady(info) ? addrOf(info) : null;
  if (addr !== null && info !== null) {
    const token = typeof info["token"] === "string" ? info["token"] : "";
    try {
      await httpCall(
        addr,
        "POST",
        "/api/stop",
        [["X-Aigit-Web-Token", token]],
        3000,
      );
    } catch {
      // ignore
    }
    graceful = await waitGone(5000);
  } else if (!paths.running()) {
    graceful = true;
  }

  let killed = false;
  if (!graceful) {
    const waitPid = Date.now() + 3000;
    while (paths.running() && Date.now() < waitPid) {
      if (isLiveInfo(paths.info())) break;
      await sleepAsync(25);
    }
    if (paths.running()) {
      const latestRaw = paths.info();
      const latest = isLiveInfo(latestRaw) ? latestRaw : info;
      const pid = infoPid(latest);
      if (pid !== null) {
        killed = killPid(pid);
      }
      if (!await waitGone(3000)) {
        throw new KitError(
          "stuck",
          `服务（进程 ${String(latest?.["pid"] ?? "null")}）停不下来`,
        );
      }
    }
  }
  try {
    paths.cleanStaleInfo();
  } catch {
    // ignore
  }
  return { ok: true, running: false, stopped: true, killed };
}

/** `aigit web status`：是否已登记、在不在跑、地址、推到第几个事件、几个页面连着。 */
export async function statusAsync(git: Git): Promise<JsonObject> {
  const reg = checkPoints(git, NAME, REGISTER_POINTS, "aigit web install");
  const paths = new Paths(git);
  const out: JsonObject = {
    ok: true,
    installed: reg.complete,
    registration: {
      complete: reg.complete,
      any: reg.any,
      present: reg.present,
      missing: reg.missing,
      fix: reg.fix,
    },
    running: false,
    starting: false,
    daemon_outdated: false,
    daemon_verified: false,
    url: null,
    pid: null,
    started: null,
    seq: null,
    clients: null,
    alarms: [],
    held: [],
  };
  if (!paths.running()) return out;

  const waitLive = Date.now() + 500;
  while (paths.running() && Date.now() < waitLive) {
    if (isLiveInfo(paths.info())) break;
    await sleepAsync(25);
  }
  if (!paths.running()) return out;

  out["running"] = true;
  const rawInfo = paths.info();
  const info = isLiveInfo(rawInfo) ? rawInfo : null;
  if (!info || !isReady(info)) {
    out["starting"] = true;
    if (info) {
      out["pid"] = fieldOrNull(info, "pid");
      out["started"] = fieldOrNull(info, "started");
    }
    return out;
  }

  const fp = checkFingerprintValue(info["daemon_exe"]);
  out["daemon_verified"] = fp.verified;
  out["daemon_outdated"] = fp.outdated;
  out["url"] = fieldOrNull(info, "url");
  out["pid"] = fieldOrNull(info, "pid");
  out["started"] = fieldOrNull(info, "started");

  const addr = addrOf(info);
  if (addr === null) {
    out["alarms"] = [{
      kind: "unreachable",
      text: `服务在跑（进程 ${
        String(info["pid"])
      }），但问不通：server.json 里没有地址`,
      since: nowSecs(),
    }];
    return out;
  }

  try {
    const res = await httpCall(addr, "GET", "/api/health", [], 2000);
    if (res.status === 200) {
      let h: JsonValue = null;
      try {
        h = JSON.parse(res.body) as JsonValue;
      } catch {
        h = null;
      }
      if (isJsonObject(h)) {
        out["seq"] = fieldOrNull(h, "seq");
        out["clients"] = fieldOrNull(h, "clients");
      }
    } else {
      out["alarms"] = [{
        kind: "unreachable",
        text: `服务在跑（进程 ${
          String(info["pid"])
        }），但问不通：回答 ${res.status}`,
        since: nowSecs(),
      }];
    }
  } catch (err) {
    const why = err instanceof Error ? err.message : String(err);
    out["alarms"] = [{
      kind: "unreachable",
      text: `服务在跑（进程 ${String(info["pid"])}），但问不通：${why}`,
      since: nowSecs(),
    }];
  }
  return out;
}

interface Booted {
  listener: Deno.TcpListener;
  addrText: string;
  stableCwd: string;
  hub: Hub;
  cache: FetchCache;
  token: string;
}

async function bootServerAsync(
  git: Git,
  cwd: string,
  nonce: string,
  started: number,
  paths: Paths,
  watch: ExeWatch | null,
): Promise<Booted> {
  const stableCwd = workdir(git, cwd);
  requirePlugins(git, stableCwd, NAME, REQUIRED_PLUGINS);
  const config = loadConfig(git);

  let listener: Deno.TcpListener;
  try {
    listener = Deno.listen({
      hostname: config.listen.hostname,
      port: config.listen.port,
    });
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    throw new KitError(
      "listen",
      `没能听 ${config.listen.text}：${msg}（换个端口：git config aigit-web.listen 127.0.0.1:<端口>）`,
    );
  }

  try {
    const bound = listener.addr;
    const addrText = formatSocketAddr(bound.hostname, bound.port);
    const source = new Source(
      stableCwd,
      git,
      COMMAND_TIMEOUT_MS,
      config.landings,
    );
    const [hub, cache] = await Hub.createAsync(source, config.refresh);
    const token = newToken();
    const info: JsonObject = {
      state: "ready",
      nonce,
      pid: Deno.pid,
      addr: addrText,
      url: `http://${addrText}/`,
      token,
      started,
      cwd: stableCwd,
      daemon_exe: watch ? watch.toJson() : null,
    };
    Paths.writeJson(paths.infoPath, info);
    return { listener, addrText, stableCwd, hub, cache, token };
  } catch (err) {
    try {
      listener.close();
    } catch {
      // ignore
    }
    throw err;
  }
}

/** 服务本身。拿到锁、听好端口、整理出第一份总览之后才写 `server.json`。 */
export async function serveAsync(
  git: Git,
  cwd: string,
  nonce: string,
): Promise<void> {
  const paths = new Paths(git);
  try {
    await serveInnerAsync(git, cwd, nonce, paths);
  } catch (err) {
    const kitErr = err instanceof KitError
      ? err
      : new KitError("serve", err instanceof Error ? err.message : String(err));
    try {
      Paths.writeJson(paths.failed, {
        nonce,
        error: kitErr.code,
        message: kitErr.message,
      });
    } catch {
      // ignore
    }
    throw kitErr;
  }
}

async function serveInnerAsync(
  git: Git,
  cwd: string,
  nonce: string,
  paths: Paths,
): Promise<void> {
  const lock = tryLockExclusive(paths.lock);
  if (!lock) {
    throw new KitError("already_running", "已经有一个服务在跑");
  }

  let listener: Deno.TcpListener | null = null;
  let stopReason: "shutdown" | "run_lock" | "upgrade" | null = null;
  let watch: ExeWatch | null = null;
  let stableCwd = workdir(git, cwd);

  try {
    // 占锁后立刻覆写旧 `server.json`，避免崩溃后重启窗口期被 `stop`/`status`/`start` 读到旧 PID。
    const started = nowSecs();
    Paths.writeJson(paths.infoPath, {
      state: "starting",
      nonce,
      pid: Deno.pid,
      started,
    });
    const runLock = RunLockWatch.fromEnv();
    watch = ExeWatch.forCurrentExe();

    let booted: Booted;
    try {
      booted = await bootServerAsync(git, cwd, nonce, started, paths, watch);
    } catch (err) {
      removeFileQuiet(paths.infoPath);
      throw err;
    }

    listener = booted.listener;
    stableCwd = booted.stableCwd;
    const { addrText, hub, cache, token } = booted;
    writeStderr(`aigit-web：在 http://${addrText}/ 上，进程 ${Deno.pid}`);
    logNote("started", `在 http://${addrText}/ 上`);

    const hubTask = hub.runAsync(cache);
    const watcher = new Watcher();
    const watchTask = watcher.runAsync(hub);

    let openConns = 0;
    const inFlight = new Set<Promise<void>>();

    const triggerStop = (reason: "shutdown" | "run_lock" | "upgrade") => {
      if (stopReason !== null) return;
      stopReason = reason;
      try {
        listener?.close();
      } catch {
        // ignore
      }
    };

    const monitor = setInterval(() => {
      if (runLock?.ended()) {
        triggerStop("run_lock");
      } else if (watch?.hasChanged()) {
        triggerStop("upgrade");
      }
    }, 1000);

    try {
      for await (const conn of listener) {
        if (stopReason !== null) {
          try {
            conn.close();
          } catch {
            // ignore
          }
          break;
        }
        if (openConns >= MAX_CONNECTIONS) {
          const busyTask = respondBusy(conn);
          inFlight.add(busyTask);
          busyTask.finally(() => inFlight.delete(busyTask));
          continue;
        }
        openConns++;
        const task = (async () => {
          try {
            await handleConnection(hub, conn, token, () => {
              triggerStop("shutdown");
            });
          } catch (err) {
            if (!isQuietNetError(err)) {
              const msg = err instanceof Error ? err.message : String(err);
              logWarn(`aigit-web：${msg}`);
            }
          } finally {
            openConns--;
          }
        })();
        inFlight.add(task);
        task.finally(() => inFlight.delete(task));
      }
    } catch {
      // listener.close() 结束 accept 循环
    } finally {
      clearInterval(monitor);
    }

    watcher.stop();
    hub.stop();
    await Promise.allSettled([watchTask, hubTask, ...inFlight]);
    removeFileQuiet(paths.infoPath);
    try {
      listener.close();
    } catch {
      // ignore
    }
    listener = null;
  } finally {
    if (listener) {
      try {
        listener.close();
      } catch {
        // ignore
      }
    }
    lock.release();
  }

  if (stopReason === "upgrade" && watch && watch.hasChanged()) {
    try {
      handoff(watch, Deno.args, stableCwd, paths.log);
    } catch (err) {
      throw new KitError(
        "handoff",
        `交接给 ${watch.exePath} 失败：${
          err instanceof Error ? err.message : String(err)
        }`,
      );
    }
  }
}

function isQuietNetError(err: unknown): boolean {
  if (
    err instanceof Deno.errors.BrokenPipe ||
    err instanceof Deno.errors.ConnectionReset ||
    err instanceof Deno.errors.ConnectionAborted ||
    err instanceof Deno.errors.Interrupted
  ) {
    return true;
  }
  if (err && typeof err === "object") {
    const code = (err as { code?: unknown }).code;
    if (code === "EPIPE" || code === "ECONNRESET" || code === "ECONNABORTED") {
      return true;
    }
  }
  return false;
}
