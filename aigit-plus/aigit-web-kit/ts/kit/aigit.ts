// 与 aigit 命令行和插件生态的统一约定：找 aigit、找插件（PluginLocator）、
// 登记点核对（registration）、依赖核对、后台底座登记、settings、send_tell、queue_wait 与 last_event。

import { spawnSync } from "node:child_process";
import path from "node:path";
import { type JsonObject, type JsonValue, KitError } from "./error.ts";
import {
  asObject,
  isJsonObject,
  optArray,
  optBool,
  optInt,
  optString,
  reqInt,
} from "./decode.ts";
import {
  canExecute,
  cleanDetachedEnv,
  findInDir,
  homeDir,
  invokedExe,
  LOCATION_VARS,
  onPath,
} from "./exe.ts";
import type { Git } from "./git.ts";

const decoder = new TextDecoder();
const encoder = new TextEncoder();

export const PLUGIN_PATH_KEY = "aigit.pluginPath";
export const DAEMON_PREFIX = "aigit.daemon.";
export const SETTINGS_PROTOCOL = 1;

export type Point = "pre-land" | "on-event" | "status";

export function pointFlag(p: Point): string {
  return `--${p}`;
}

export function pointConfigKey(p: Point): string {
  switch (p) {
    case "pre-land":
      return "aigit.preLand";
    case "on-event":
      return "aigit.onEvent";
    case "status":
      return "aigit.status";
  }
}

export function formatPointKeys(points: readonly Point[]): string {
  const keys = points.map(pointConfigKey);
  if (keys.length === 0) return "";
  if (keys.length === 1) return keys[0]!;
  if (keys.length === 2) return `${keys[0]} 和 ${keys[1]}`;
  return keys.join("、");
}

function siblingAigit(): string | null {
  for (const selfExe of [invokedExe(), Deno.execPath()]) {
    const dir = path.dirname(selfExe);
    const hit = findInDir(dir, "aigit");
    if (hit) return hit;
  }
  return null;
}

/** 叫起我们的那个 aigit：优先读 AIGIT_EXE，再看同目录的 aigit，最后查 PATH。 */
export function aigitExe(): string {
  const fromEnv = Deno.env.get("AIGIT_EXE");
  if (fromEnv) return fromEnv;
  return siblingAigit() ?? "aigit";
}

export function cleanAigitEnv(
  extra?: Record<string, string | undefined>,
): Record<string, string> {
  const env: Record<string, string> = { ...Deno.env.toObject() };
  for (const v of LOCATION_VARS) delete env[v];
  delete env["AIGIT_DIR"];
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      if (v === undefined) delete env[k];
      else env[k] = v;
    }
  }
  return env;
}

export interface AigitRunResult {
  code: number;
  ok: boolean;
  stdout: Uint8Array;
  stderr: string;
}

export function runAigitSync(
  cwd: string,
  args: readonly string[],
  input?: Uint8Array,
  extraEnv?: Record<string, string | undefined>,
): AigitRunResult {
  const prog = aigitExe();
  const cmd = new Deno.Command(prog, {
    args: [...args],
    cwd,
    env: cleanAigitEnv(extraEnv),
    stdin: input ? "piped" : "null",
    stdout: "piped",
    stderr: "piped",
  });
  try {
    if (!input) {
      const out = cmd.outputSync();
      return {
        code: out.code,
        ok: out.success,
        stdout: out.stdout,
        stderr: decoder.decode(out.stderr),
      };
    }
    const res = spawnSync(prog, [...args], {
      cwd,
      env: cleanAigitEnv(extraEnv),
      input,
      windowsHide: true,
    });
    if (res.error) throw res.error;
    const code = res.status ?? -1;
    const stdout = res.stdout instanceof Uint8Array
      ? res.stdout
      : new Uint8Array(0);
    const stderr = res.stderr instanceof Uint8Array
      ? decoder.decode(res.stderr)
      : String(res.stderr ?? "");
    return {
      code,
      ok: code === 0,
      stdout,
      stderr,
    };
  } catch (err) {
    throw new KitError(
      "aigit",
      `没能运行 ${prog}：${err instanceof Error ? err.message : String(err)}`,
    );
  }
}

export async function runAigitAsync(
  cwd: string,
  args: readonly string[],
  input?: Uint8Array,
  timeoutMs?: number,
  extraEnv?: Record<string, string | undefined>,
): Promise<AigitRunResult> {
  const prog = aigitExe();
  const cmd = new Deno.Command(prog, {
    args: [...args],
    cwd,
    env: cleanAigitEnv(extraEnv),
    stdin: input ? "piped" : "null",
    stdout: "piped",
    stderr: "piped",
  });
  let child: Deno.ChildProcess;
  try {
    child = cmd.spawn();
  } catch (err) {
    throw new KitError(
      "aigit",
      `没能运行：${err instanceof Error ? err.message : String(err)}`,
    );
  }

  let timedOut = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  if (timeoutMs !== undefined && timeoutMs > 0) {
    timer = setTimeout(() => {
      timedOut = true;
      try {
        child.kill("SIGKILL");
      } catch {
        // ignore
      }
    }, timeoutMs);
  }

  const writePromise = input
    ? (async () => {
      const writer = child.stdin.getWriter();
      try {
        await writer.write(input);
      } catch {
        // ignore
      } finally {
        try {
          await writer.close();
        } catch {
          // ignore
        }
      }
    })()
    : Promise.resolve();

  try {
    const [out] = await Promise.all([child.output(), writePromise]);
    if (timedOut) {
      throw new KitError(
        "timeout",
        `超过 ${Math.floor((timeoutMs ?? 0) / 1000)} 秒没结束，停掉了`,
      );
    }
    return {
      code: out.code,
      ok: out.success,
      stdout: out.stdout,
      stderr: decoder.decode(out.stderr),
    };
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

export function parsePluginPaths(raw: readonly string[]): string[] {
  const dirs: string[] = [];
  for (const item of raw) {
    const trimmed = item.trim();
    if (!trimmed || !path.isAbsolute(trimmed)) continue;
    try {
      if (Deno.statSync(trimmed).isDirectory && !dirs.includes(trimmed)) {
        dirs.push(trimmed);
      }
    } catch {
      // 忽略不存在目录
    }
  }
  return dirs;
}

/** 按内核同一套规则查找插件程序：program -> registered -> bin/ -> aigit.pluginPath -> PATH。 */
export class PluginLocator {
  private readonly dirs: string[];
  private readonly programs: Map<string, string>;

  constructor(dirs: string[], programs: Map<string, string>) {
    this.dirs = dirs;
    this.programs = programs;
  }

  static load(git: Git): PluginLocator {
    if (!git.commonDir) return new PluginLocator([], new Map());
    let entries: Array<[string, string]>;
    try {
      entries = git.configRegexp(
        "^aigit\\.(pluginpath|.+\\.(program|registered))$",
      );
    } catch {
      return new PluginLocator([], new Map());
    }
    const rawDirs: string[] = [];
    const programs = new Map<string, string>();
    const registered = new Map<string, string>();
    for (const [key, value] of entries) {
      if (key === "aigit.pluginpath") {
        rawDirs.push(value);
      } else if (key.startsWith("aigit.")) {
        const rest = key.slice("aigit.".length);
        const dot = rest.lastIndexOf(".");
        if (dot > 0) {
          const name = rest.slice(0, dot);
          const kind = rest.slice(dot + 1);
          const map = kind === "program" ? programs : registered;
          const trimmed = value.trim();
          if (!trimmed) map.delete(name);
          else map.set(name, trimmed);
        }
      }
    }
    for (const [k, v] of programs) registered.set(k, v);
    return new PluginLocator(parsePluginPaths(rawDirs), registered);
  }

  find(name: string, pathVar?: string): string | null {
    if (!name) return null;
    const recorded = this.programs.get(name);
    if (recorded !== undefined) {
      try {
        return Deno.statSync(recorded).isFile ? recorded : null;
      } catch {
        return null;
      }
    }
    const program = `aigit-${name}`;
    const installRoot = Deno.env.get("AIGIT_INSTALL_ROOT") ||
      (homeDir() ? path.join(homeDir()!, ".local", "aigit") : null);
    if (installRoot) {
      const hit = findInDir(path.resolve(installRoot, "bin"), program);
      if (hit) return hit;
    }
    for (const dir of this.dirs) {
      const hit = findInDir(dir, program);
      if (hit) return hit;
    }
    return onPath(program, pathVar);
  }
}

export function requirePlugins(
  git: Git,
  cwd: string,
  consumer: string,
  required: readonly string[],
): void {
  if (required.length === 0) return;
  const locator = PluginLocator.load(git);
  for (const dep of required) {
    const prog = locator.find(dep);
    if (!prog || !canExecute(prog)) {
      throw new KitError(
        "missing_dependency",
        `aigit-${consumer} 依赖插件 ${dep}，未找到 aigit-${dep}；请先运行 aigit plugins install ${dep} 并运行 aigit ${dep} install`,
      );
    }
    let installed = false;
    try {
      const out = new Deno.Command(prog, {
        args: ["status", "--json"],
        cwd,
        env: cleanDetachedEnv(),
        stdin: "null",
        stdout: "piped",
        stderr: "piped",
      }).outputSync();
      if (out.success) {
        const parsed = JSON.parse(decoder.decode(out.stdout));
        installed = isJsonObject(parsed) && parsed["installed"] === true;
      }
    } catch {
      installed = false;
    }
    if (!installed) {
      throw new KitError(
        "missing_dependency",
        `aigit-${consumer} 依赖插件 ${dep}，但 ${dep} 尚未在当前仓库启用；请先运行 aigit ${dep} install`,
      );
    }
  }
}

export function setRegisteredPoints(
  git: Git,
  name: string,
  points: readonly Point[],
  on: boolean,
): JsonObject {
  const args = [
    "plugin",
    on ? "add" : "remove",
    name,
    ...points.map(pointFlag),
    "--json",
  ];
  const out = runAigitSync(git.commonDir, args);
  let value: JsonValue = null;
  try {
    value = JSON.parse(decoder.decode(out.stdout)) as JsonValue;
  } catch {
    value = null;
  }
  if (out.ok && isJsonObject(value) && value["ok"] === true) {
    const res: JsonObject = {
      ok: true,
      installed: optBool(value, "installed", "plugin") ?? on,
      changed: optBool(value, "changed", "plugin") ?? false,
    };
    const still = optArray(value, "still", "plugin");
    if (still !== null) res["still"] = still;
    return res;
  }
  const obj = isJsonObject(value) ? value : null;
  const code = (obj ? optString(obj, "error", "plugin") : null) || "aigit";
  const msg = (obj ? optString(obj, "message", "plugin") : null) ||
    out.stderr.trim() ||
    `aigit ${args.join(" ")} 失败`;
  throw new KitError(code, msg);
}

export interface RegistrationReport {
  complete: boolean;
  any: boolean;
  present: string[];
  missing: string[];
  fix: string;
}

export function checkPoints(
  git: Git,
  plugin: string,
  points: readonly Point[],
  fix: string,
): RegistrationReport {
  const keys = points.map((p) => pointConfigKey(p).toLowerCase());
  const escapeEre = (s: string) =>
    s.replace(/[.^$*+?()[\]{}|\\]/g, (c) => `\\${c}`);
  const pairs = keys.length === 0
    ? []
    : git.configRegexpOpt(`^(${keys.map(escapeEre).join("|")})$`);
  const present: string[] = [];
  const missing: string[] = [];
  for (const p of points) {
    const key = pointConfigKey(p);
    const hit = pairs.some(([k, v]) =>
      k.toLowerCase() === key.toLowerCase() && v !== null &&
      v.trim() === plugin
    );
    if (hit) present.push(key);
    else missing.push(key);
  }
  return {
    complete: missing.length === 0,
    any: present.length > 0,
    present,
    missing,
    fix,
  };
}

export function formatRegistrationFromJson(reg: JsonValue): string | null {
  if (!isJsonObject(reg)) return null;
  if (typeof reg["complete"] !== "boolean") return null;
  if (reg["complete"]) return "已登记";
  const any = reg["any"] === true;
  const missing = Array.isArray(reg["missing"])
    ? reg["missing"].filter((x): x is string => typeof x === "string")
    : [];
  const fix = typeof reg["fix"] === "string" ? reg["fix"] : "";
  const missingPart = missing.length > 0 ? `缺少 ${missing.join("、")}` : "";
  if (any) {
    if (missingPart && fix) {
      return `登记不全（${missingPart}；运行 ${fix} 补齐）`;
    }
    if (missingPart) return `登记不全（${missingPart}）`;
    if (fix) return `登记不全（运行 ${fix} 补齐）`;
    return "登记不全";
  }
  if (missingPart && fix) return `没登记（${missingPart}；运行 ${fix}）`;
  if (missingPart) return `没登记（${missingPart}）`;
  if (fix) return `没登记（运行 ${fix}）`;
  return "没登记";
}

export function daemonRegister(
  git: Git,
  name: string,
  enabled: boolean,
): boolean {
  const key = `${DAEMON_PREFIX}${name}`;
  if (!enabled) return git.unsetLocalConfig(key);
  if (git.configLocal(key) === "v1") return false;
  git.setLocalConfig(key, "v1");
  return true;
}

export async function lastEventAsync(cwd: string): Promise<number> {
  const input = encoder.encode(JSON.stringify({ protocol: 2, op: "main" }));
  const out = await runAigitAsync(cwd, ["request"], input);
  let parsed: JsonValue = null;
  try {
    parsed = JSON.parse(decoder.decode(out.stdout)) as JsonValue;
  } catch {
    parsed = null;
  }
  if (!isJsonObject(parsed) || parsed["ok"] !== true) {
    const obj = isJsonObject(parsed) ? parsed : null;
    const code = (obj ? optString(obj, "error", "main") : null) || "aigit";
    const msg = (obj ? optString(obj, "message", "main") : null) ||
      out.stderr.trim() ||
      "aigit request 没有给出回答";
    throw new KitError(code, msg);
  }
  const le = optInt(parsed, "last_event", "main");
  if (le === null) {
    throw new KitError(
      "aigit",
      "aigit 的回答里没有 last_event：它太旧了，升级 aigit",
    );
  }
  return le;
}

export async function queueWaitAsync(
  cwd: string,
  entry: number,
  timeoutSecs: number,
  settled: boolean,
): Promise<{ code: number; said: JsonObject }> {
  const args = [
    "queue",
    "wait",
    String(entry),
    "--timeout",
    String(timeoutSecs),
    "--json",
  ];
  if (settled) args.push("--settled");
  const out = await runAigitAsync(cwd, args);
  let parsed: JsonValue = null;
  try {
    parsed = JSON.parse(decoder.decode(out.stdout)) as JsonValue;
  } catch {
    parsed = null;
  }
  if (!isJsonObject(parsed)) {
    const msg = out.stderr.trim() || "aigit queue wait 没有给出回答";
    throw new KitError("aigit", msg);
  }
  return { code: out.code, said: parsed };
}

export interface SettingSpec {
  key: string;
  scope: "repo" | "machine";
  type: "switch" | "number" | "choice" | "text" | "list" | "machine";
  default: string | null;
  choices?: string[];
  min: number;
  on?: string;
  off?: string;
  group: string;
  title: string;
  plugin?: string;
}

export function enabledSetting(
  plugin: string,
  defaultOn: boolean,
  title: string,
): SettingSpec {
  return {
    key: `aigit-setup.${plugin}.enabled`,
    scope: "repo",
    type: "switch",
    default: defaultOn ? "true" : "false",
    min: 0,
    group: "插件",
    title,
  };
}

export function settingsAnswer(settings: readonly SettingSpec[]): JsonObject {
  const rows = settings.map((s) => {
    const obj: JsonObject = {
      key: s.key,
      scope: s.scope,
      type: s.type,
      default: s.default,
      min: s.min,
      group: s.group,
      title: s.title,
    };
    if (s.choices && s.choices.length > 0) obj["choices"] = s.choices;
    if (s.on !== undefined) obj["on"] = s.on;
    if (s.off !== undefined) obj["off"] = s.off;
    if (s.plugin) obj["plugin"] = s.plugin;
    return obj;
  });
  return { ok: true, protocol: SETTINGS_PROTOCOL, settings: rows };
}

export function settingsText(settings: readonly SettingSpec[]): string {
  return settings.map((s) => `${s.key}  ${s.title}`).join("\n");
}

// --- sendTell（对应 aigit_plugin_kit::tell::send_tell_with）---

export type TellTarget =
  | { kind: "change"; change: string }
  | { kind: "local_dir"; dir: string };

export type TellRecipient =
  | { kind: "id"; id: string }
  | { kind: "writers" };

export interface TellSayReq {
  target: TellTarget;
  key: string;
  to: TellRecipient;
  text: string;
  todo: boolean;
  paths: readonly string[];
}

export type TellOutcome =
  | { kind: "delivered"; confirmed: boolean }
  | { kind: "no_agent" }
  | { kind: "no_paths" }
  | { kind: "dir_gone" }
  | { kind: "dir_remote" }
  | { kind: "dir_unknown" }
  | { kind: "failed"; code: string; message: string };

export interface TellReport {
  outcome: TellOutcome;
  answer: JsonValue;
  command: string | null;
}

export interface TellExec {
  ok: boolean;
  stdout: Uint8Array;
  stderr: string;
}

export async function sendTellAsync(
  cwd: string,
  req: TellSayReq,
  runRaw: (
    cwd: string,
    args: readonly string[],
    input?: Uint8Array,
  ) => Promise<TellExec>,
): Promise<TellReport> {
  if (!req.todo && req.paths.length === 0) {
    return {
      outcome: { kind: "no_paths" },
      answer: {
        ok: false,
        error: "no_paths",
        message: "知道就行的附注必须挂在文件上（paths）",
      },
      command: null,
    };
  }

  let dir: string;
  if (req.target.kind === "local_dir") {
    dir = req.target.dir;
  } else {
    let exec: TellExec;
    try {
      exec = await runRaw(cwd, ["show", req.target.change, "--json"]);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      return {
        outcome: { kind: "dir_unknown" },
        answer: { ok: false, error: "aigit", message: msg },
        command: null,
      };
    }
    let shown: JsonValue = null;
    try {
      shown = JSON.parse(decoder.decode(exec.stdout)) as JsonValue;
    } catch {
      shown = null;
    }
    if (!exec.ok || !isJsonObject(shown) || shown["ok"] !== true) {
      return { outcome: { kind: "dir_unknown" }, answer: shown, command: null };
    }
    const dirObj = isJsonObject(shown["dir"]) ? shown["dir"] : null;
    const p = dirObj && typeof dirObj["path"] === "string"
      ? dirObj["path"]
      : null;
    const gone = dirObj && typeof dirObj["gone"] === "boolean"
      ? dirObj["gone"]
      : null;
    if (p !== null && gone === false) {
      dir = p;
    } else if (gone === true) {
      return { outcome: { kind: "dir_gone" }, answer: shown, command: null };
    } else if (p !== null) {
      return { outcome: { kind: "dir_remote" }, answer: shown, command: null };
    } else {
      return { outcome: { kind: "dir_unknown" }, answer: shown, command: null };
    }
  }

  const tellArgs = ["--key", req.key];
  if (req.to.kind === "id") {
    tellArgs.push("--to", req.to.id);
  } else {
    tellArgs.push("--to-writers");
  }
  if (req.todo) tellArgs.push("--todo");
  let stdinBytes: Uint8Array | undefined;
  if (req.paths.length > 0) {
    tellArgs.push("--paths-from", "-");
    stdinBytes = encoder.encode(req.paths.map((p) => `${p}\n`).join(""));
  }
  tellArgs.push("--text", req.text);

  const full = ["-C", dir, "agent", "tell", ...tellArgs, "--json"];
  const command = `aigit ${full.join(" ")}`;
  let exec: TellExec;
  try {
    exec = await runRaw(cwd, full, stdinBytes);
  } catch (err) {
    return {
      outcome: {
        kind: "failed",
        code: "aigit",
        message: err instanceof Error ? err.message : String(err),
      },
      answer: null,
      command,
    };
  }
  let answer: JsonValue = null;
  try {
    answer = JSON.parse(decoder.decode(exec.stdout)) as JsonValue;
  } catch {
    answer = null;
  }
  if (exec.ok && isJsonObject(answer) && answer["ok"] === true) {
    return {
      outcome: { kind: "delivered", confirmed: answer["confirmed"] === true },
      answer,
      command,
    };
  }
  if (isJsonObject(answer) && answer["error"] === "plugin_not_found") {
    const data = isJsonObject(answer["data"]) ? answer["data"] : null;
    const missingName = data && typeof data["name"] === "string"
      ? data["name"]
      : null;
    if (missingName === null || missingName === "agent") {
      return { outcome: { kind: "no_agent" }, answer, command };
    }
  }
  if (isJsonObject(answer) && answer["error"] === "no_paths") {
    return { outcome: { kind: "no_paths" }, answer, command };
  }
  const code = isJsonObject(answer) && typeof answer["error"] === "string" &&
      answer["error"].length > 0
    ? answer["error"]
    : "tell_failed";
  const ansMsg = isJsonObject(answer) && typeof answer["message"] === "string"
    ? answer["message"].trim()
    : "";
  const message = ansMsg || exec.stderr.trim() || "aigit agent tell 没有成功";
  return { outcome: { kind: "failed", code, message }, answer, command };
}

/** 校验 `aigit request` 等命令返回的对象。 */
export function expectOkObject(v: JsonValue, ctx: string): JsonObject {
  const obj = asObject(v, ctx);
  if (obj["ok"] !== true) {
    const code = optString(obj, "error", ctx) || "aigit";
    const msg = optString(obj, "message", ctx) || `${ctx} 返回 ok: false`;
    throw new KitError(code, msg);
  }
  return obj;
}

export { reqInt };
