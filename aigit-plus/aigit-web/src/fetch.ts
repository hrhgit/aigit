// 拿数据：只经 aigit、各插件的命令和 JSON，加上读主干的 git 命令。不整理，整理在 `view`。

import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  type JsonObject,
  type JsonValue,
} from "@aigit/web-kit/kit/error.ts";
import { type Git, MAIN_REF, splitLogRecords } from "@aigit/web-kit/kit/git.ts";
import {
  aigitJsonAsync,
  type Fetched,
  ranIntoJson,
  ranMessage,
  runAigitAsync,
} from "./cmd.ts";
import {
  KNOWN_PLUGINS,
  PluginCache,
  type PluginState,
  refreshPluginsAsync,
} from "./fetch/plugins.ts";
import { WorkCache } from "./work/mod.ts";

export { KNOWN_PLUGINS, type PluginState };

/** 一个改动最多列多少个文件。 */
const MAX_FILES = 200;
/** `Cache.culprits` 上限，超出时按当前在用集裁剪。 */
export const MAX_CULPRITS = 256;
/** 单个合并步展开的侧边提交上限（避免异常巨大的外部合并撑爆总览）。 */
const MAX_SIDE_PER_STEP = 256;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** 一次拿到的全部原始数据。 */
export interface Raw {
  /** 本机中心的机器号（内核提供时直接用，不靠改动反推）。 */
  machine: string | null;
  changes: Fetched | null;
  dirs: Fetched | null;
  queue: Fetched | null;
  /** 版本提交 -> 它改了的文件（最多 MAX_FILES 个）和总数。 */
  files: Map<string, [string[], number]>;
  /** 主干最近的提交：`commit`、`time`、`subject`、`author`、`change`、`version`、`who`、`note`。 */
  landings: Fetched | null;
  /** 超出最近 N 条主干记录、但被 `aigit-test` 指为 `culprit` 的落地提交。 */
  culpritLandings: Map<string, JsonObject>;
  plugins: Map<string, PluginState>;
}

export function emptyRaw(): Raw {
  return {
    machine: null,
    changes: null,
    dirs: null,
    queue: null,
    files: new Map(),
    landings: null,
    culpritLandings: new Map(),
    plugins: new Map(),
  };
}

/** 跨几次拿数据留着的：本机机器号、版本的文件、旧 culprit 提交，没变就不重拿。 */
export class FetchCache {
  machine: string | null = null;
  readonly files: Map<string, [string[], number]> = new Map();
  readonly culprits: Map<string, JsonObject> = new Map();
  readonly plugins: PluginCache = new PluginCache();
  /** 上一次推送给页面的总览（去掉了 `time`），避免每次重解析 JSON。 */
  comparable: string | null = null;
  readonly work: WorkCache = new WorkCache();
  workComparable: string | null = null;
}

const LANDING_FORMAT =
  "--format=%H%x1f%P%x1f%ct%x1f%an%x1f%ae%x1f%s%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Version,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Machine,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Agent,valueonly,separator=%x1d)%x1f%N%x1e";

function lastTrailer(raw: string): string | null {
  const parts = raw.split("\x1d");
  for (let i = parts.length - 1; i >= 0; i--) {
    const trimmed = parts[i]!.trim();
    if (trimmed.length > 0) return trimmed;
  }
  return null;
}

function parseMachineTrailer(raw: string): [string | null, string | null] {
  const val = lastTrailer(raw);
  if (!val) return [null, null];
  const m = /^(\S+)\s+(.+)$/.exec(val);
  if (!m) return [null, null];
  const id = m[1]!;
  const name = m[2]!.trim();
  if (id.length === 0 || name.length === 0) return [null, null];
  return [id, name];
}

export function parseLandingsWithParents(
  text: string,
): Array<[JsonObject, string[]]> {
  const list: Array<[JsonObject, string[]]> = [];
  for (const rec of splitLogRecords(text)) {
    const f = rec.split("\x1f");
    if (f.length < 11) continue;
    const parents = f[1]!.trim().length === 0 ? [] : f[1]!.trim().split(/\s+/);
    const noteText = f[10]!.trim();
    const note = noteText.length === 0 ? null : noteText;
    const [machineId, machine] = parseMachineTrailer(f[8]!);
    const agent = lastTrailer(f[9]!);
    const who: JsonValue = machineId !== null || agent !== null
      ? {
        name: f[3]!,
        email: f[4]!,
        machine,
        machine_id: machineId,
        agent,
      }
      : null;
    const parsedTime = Number(f[2]!);
    const entry: JsonObject = {
      commit: f[0]!,
      time: Number.isSafeInteger(parsedTime) ? parsedTime : 0,
      author: f[3]!,
      subject: f[5]!,
      change: lastTrailer(f[6]!),
      version: lastTrailer(f[7]!),
      who,
      note,
    };
    list.push([entry, parents]);
  }
  return list;
}

export function pruneCulprits(
  cache: Map<string, JsonObject>,
  active: ReadonlyMap<string, JsonObject>,
): void {
  if (cache.size > MAX_CULPRITS) {
    for (const k of [...cache.keys()]) {
      if (!active.has(k)) cache.delete(k);
    }
  }
}

function isHexCommit(commit: string): boolean {
  return commit.length >= 4 && commit.length <= 64 &&
    /^[0-9a-fA-F]+$/.test(commit);
}

/** 在哪里、怎么拿。 */
export class Source {
  readonly cwd: string;
  readonly git: Git;
  /** 一条命令最多等多久（毫秒）。 */
  readonly timeoutMs: number;
  /** 最近的落地列几次。 */
  readonly landingsCount: number;

  constructor(cwd: string, git: Git, timeoutMs: number, landingsCount: number) {
    this.cwd = cwd;
    this.git = git;
    this.timeoutMs = timeoutMs;
    this.landingsCount = landingsCount;
  }

  jsonAsync(args: readonly string[]): Promise<Fetched> {
    return aigitJsonAsync(this.cwd, args, this.timeoutMs);
  }

  async requestAsync(payload: string): Promise<Fetched> {
    const ran = await runAigitAsync(
      this.cwd,
      ["request"],
      encoder.encode(payload),
      this.timeoutMs,
    );
    if (!ran.ok) return { ok: false, error: ran.error };
    return ranIntoJson(ran.ran);
  }

  /** 主干上记着的问题和还没记的候选（`aigit-issue`）。 */
  issuesAsync(): Promise<JsonValue> {
    return this.askAsync(["issue", "list", "--all", "--main"]);
  }

  /** 插件的回答原样给页面；没答成的也说成 `ok: false`。 */
  async askAsync(args: readonly string[]): Promise<JsonValue> {
    const res = await runAigitAsync(this.cwd, args, undefined, this.timeoutMs);
    if (!res.ok) return { ok: false, message: res.error };
    if (isJsonObject(res.ran.value)) return res.ran.value;
    return { ok: false, message: ranMessage(res.ran) };
  }

  /** 拿一遍。各条命令的错误留在各自的位置上，不让一条坏了全都没有。 */
  async fetchAsync(
    cache: FetchCache,
    plugins: Map<string, PluginState> | null,
  ): Promise<Raw> {
    if (cache.machine === null) {
      const main = await this.requestAsync('{"protocol":2,"op":"main"}');
      if (main.ok && isJsonObject(main.value)) {
        const id = main.value["machine"];
        if (typeof id === "string" && id.length > 0) {
          cache.machine = id;
        }
      }
    }
    const raw = emptyRaw();
    raw.machine = cache.machine;

    const pluginsTask = plugins !== null
      ? Promise.resolve(plugins)
      : refreshPluginsAsync(this, cache.plugins, true).then(() =>
        cache.plugins.states()
      );
    const changesTask = this.requestAsync(
      '{"protocol":2,"op":"changes","open":true,"with":["dir","conflicts"]}',
    );
    const dirsTask = this.jsonAsync(["dirs"]);
    const queueTask = this.jsonAsync(["queue", "ls"]);
    const landingsTask = this.landingsAsync();

    const [pluginStates, changes, dirs, queue, landings] = await Promise.all([
      pluginsTask,
      changesTask,
      dirsTask,
      queueTask,
      landingsTask,
    ]);
    raw.plugins = pluginStates;
    raw.changes = changes;
    raw.dirs = dirs;
    raw.queue = queue;
    raw.landings = landings;

    await Promise.all([
      this.fetchFilesAsync(raw, cache),
      this.fetchCulpritsAsync(raw, cache),
    ]);
    return raw;
  }

  /** 补查不在最近 N 条主干记录里的提交：aigit-test culprit 与 aigit-crosscheck other_landing。 */
  private async fetchCulpritsAsync(raw: Raw, cache: FetchCache): Promise<void> {
    const recent = new Set<string>();
    if (raw.landings?.ok && Array.isArray(raw.landings.value)) {
      for (const c of raw.landings.value) {
        if (isJsonObject(c) && typeof c["commit"] === "string") {
          recent.add(c["commit"]);
        }
      }
    }
    const open = new Set<string>();
    if (
      raw.changes?.ok &&
      isJsonObject(raw.changes.value) &&
      Array.isArray(raw.changes.value["changes"])
    ) {
      for (const c of raw.changes.value["changes"]) {
        if (isJsonObject(c) && typeof c["id"] === "string") {
          open.add(c["id"]);
        }
      }
    }

    const needed = new Set<string>();
    const testPlugin = raw.plugins.get("test");
    if (
      testPlugin?.kind === "ok" &&
      isJsonObject(testPlugin.value) &&
      Array.isArray(testPlugin.value["failures"])
    ) {
      for (const f of testPlugin.value["failures"]) {
        if (isJsonObject(f) && isJsonObject(f["culprit"])) {
          const commit = f["culprit"]["commit"];
          if (typeof commit === "string") needed.add(commit);
        }
      }
    }
    const ccPlugin = raw.plugins.get("crosscheck");
    if (
      ccPlugin?.kind === "ok" &&
      isJsonObject(ccPlugin.value) &&
      Array.isArray(ccPlugin.value["hits"])
    ) {
      for (const h of ccPlugin.value["hits"]) {
        if (!isJsonObject(h) || h["active"] !== true) continue;
        const other = h["other"];
        const closed = typeof other === "string" && !open.has(other);
        const landing = h["other_landing"];
        if (closed && typeof landing === "string") {
          needed.add(landing);
        }
      }
    }

    for (const commit of [...needed].sort(cmpStr)) {
      if (recent.has(commit) || !isHexCommit(commit)) continue;
      let entry = cache.culprits.get(commit) ?? null;
      if (entry === null) {
        entry = await this.landingOfAsync(commit);
        if (entry !== null) cache.culprits.set(commit, entry);
      }
      if (entry !== null) raw.culpritLandings.set(commit, entry);
    }
    pruneCulprits(cache.culprits, raw.culpritLandings);
  }

  /** 只为还没见过的版本查文件，所有版本的提交和基线一次交给 Git。 */
  private async fetchFilesAsync(raw: Raw, cache: FetchCache): Promise<void> {
    if (!raw.changes?.ok || !isJsonObject(raw.changes.value)) return;
    const changes = raw.changes.value["changes"];
    if (!Array.isArray(changes)) return;
    const open = new Map<string, string>();
    for (const c of changes) {
      if (!isJsonObject(c) || !isJsonObject(c["latest"])) continue;
      const commit = c["latest"]["commit"];
      const base = c["latest"]["base"];
      if (typeof commit === "string" && typeof base === "string") {
        open.set(commit, base);
      }
    }
    const missing: Array<[string, string]> = [];
    for (
      const [commit, base] of [...open.entries()].sort((a, b) =>
        cmpStr(a[0], b[0])
      )
    ) {
      if (!cache.files.has(commit)) missing.push([commit, base]);
    }
    if (missing.length > 0) {
      try {
        const batches = await this.git.diffNamesBatchAsync(missing, MAX_FILES);
        for (let i = 0; i < missing.length; i++) {
          const batch = batches[i];
          if (batch) cache.files.set(missing[i]![0], batch);
        }
      } catch {
        // 忽略批次失败，保持已有缓存
      }
    }
    for (const commit of open.keys()) {
      const files = cache.files.get(commit);
      if (files) raw.files.set(commit, files);
    }
    if (cache.files.size > 4 * Math.max(open.size, 16)) {
      for (const k of [...cache.files.keys()]) {
        if (!open.has(k)) cache.files.delete(k);
      }
    }
  }

  /** 主干最近几步的提交：第一父线 + 合并步里的侧边提交。 */
  private async landingsAsync(): Promise<Fetched> {
    try {
      const head = await this.git.mainCommitAsync();
      if (head === null) return { ok: true, value: [] };
      const n = `-n${Math.max(this.landingsCount, 1)}`;
      const out = await this.git.checkedAsync([
        "log",
        n,
        "--first-parent",
        "--notes=aigit",
        LANDING_FORMAT,
        MAIN_REF,
      ]);
      const steps = parseLandingsWithParents(decoder.decode(out.stdout));
      const sideN = `-n${Math.max(this.landingsCount, MAX_SIDE_PER_STEP)}`;
      const list: JsonValue[] = [];
      for (const [entry, parents] of steps) {
        list.push(entry);
        if (parents.length > 1) {
          const sideArgs = [
            "log",
            "--topo-order",
            sideN,
            "--notes=aigit",
            LANDING_FORMAT,
            ...parents.slice(1),
            "--not",
            parents[0]!,
          ];
          const sideOut = await this.git.checkedAsync(sideArgs);
          const sideSteps = parseLandingsWithParents(
            decoder.decode(sideOut.stdout),
          );
          for (const [v] of sideSteps) list.push(v);
        }
      }
      return { ok: true, value: list };
    } catch (err) {
      return {
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      };
    }
  }

  /** 单独查某一次落地提交（用于超出最近 N 条的 culprit）。 */
  private async landingOfAsync(commit: string): Promise<JsonObject | null> {
    try {
      const out = await this.git.runAsync([
        "log",
        "-n1",
        "--notes=aigit",
        LANDING_FORMAT,
        commit,
      ]);
      if (out.code !== 0) return null;
      const first = parseLandingsWithParents(decoder.decode(out.stdout))[0];
      return first ? first[0] : null;
    } catch {
      return null;
    }
  }

  /** 检查插件快照。回答有变化时才重新整理总览。 */
  async pollPluginsAsync(
    cache: FetchCache,
  ): Promise<Map<string, PluginState> | null> {
    const changed = await refreshPluginsAsync(this, cache.plugins, false);
    return changed ? cache.plugins.states() : null;
  }
}
