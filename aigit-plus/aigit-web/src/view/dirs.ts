// 谁在改什么（按机器、目录）和会撞的地方。

import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  type JsonObject,
  type JsonValue,
} from "@aigit/web-kit/kit/error.ts";
import type { Ctx } from "./mod.ts";

/** 按机器分好的目录，和去了重的冲突。 */
export function buildDirs(
  ctx: Ctx,
  dirs: JsonValue | null,
): [JsonValue[], JsonValue[]] {
  const agent = ctx.plugin("agent");
  const localMachine = ctx.raw.machine;

  let localBucket: JsonObject[] | null = null;
  const remoteBuckets = new Map<string, JsonObject[]>();
  let unknownBucket: JsonObject[] | null = null;

  const ensureLocal = (): JsonObject[] => {
    if (localBucket === null) localBucket = [];
    return localBucket;
  };
  const ensureRemote = (id: string): JsonObject[] => {
    let list = remoteBuckets.get(id);
    if (!list) {
      list = [];
      remoteBuckets.set(id, list);
    }
    return list;
  };
  const ensureUnknown = (): JsonObject[] => {
    if (unknownBucket === null) unknownBucket = [];
    return unknownBucket;
  };

  const seen = new Set<string>();
  const localDirs = isJsonObject(dirs) && Array.isArray(dirs["dirs"])
    ? dirs["dirs"]
    : [];
  for (const d of localDirs) {
    if (!isJsonObject(d)) continue;
    const change = typeof d["change"] === "string" ? d["change"] : null;
    const dirVal = fieldOrNull(d, "dir");
    const row = dirRow(ctx, change, dirVal);
    row["branch"] = fieldOrNull(d, "branch");
    row["agent"] = agentOf(agent, typeof dirVal === "string" ? dirVal : null);
    row["state"] = stateOf(agent, row["agent"]!);
    if (change !== null) seen.add(change);
    ensureLocal().push(row);
  }

  // 别的进行中的改动：别的机器上的，或者目录已经不在了的。
  for (const c of ctx.open) {
    if (!isJsonObject(c)) continue;
    const id = c["id"];
    if (typeof id !== "string" || seen.has(id) || c["state"] !== "open") {
      continue;
    }
    const dir = isJsonObject(c["dir"]) ? c["dir"] : null;
    const machine = dir && typeof dir["machine"] === "string"
      ? dir["machine"]
      : null;
    const dirPath = dir ? fieldOrNull(dir, "path") : null;
    const row = dirRow(ctx, id, dirPath);
    row["gone"] = dir ? fieldOrNull(dir, "gone") : null;
    const here = machine !== null && machine === localMachine;
    if (here) {
      row["agent"] = agentOf(
        agent,
        typeof dirPath === "string" ? dirPath : null,
      );
      row["state"] = stateOf(agent, row["agent"]!);
      ensureLocal().push(row);
    } else if (machine !== null) {
      ensureRemote(machine).push(row);
    } else {
      ensureUnknown().push(row);
    }
  }

  const reports = new Map<string, JsonObject>();
  const multi = ctx.plugin("multi");
  if (multi && Array.isArray(multi["machines"])) {
    for (const m of multi["machines"]) {
      if (!isJsonObject(m)) continue;
      const id = m["machine"];
      if (typeof id !== "string") continue;
      if (m["forgotten"] !== true) {
        if (id === localMachine) {
          ensureLocal();
        } else {
          ensureRemote(id);
        }
      }
      reports.set(id, m);
    }
  }

  const buildMachineRow = (
    id: string | null,
    local: boolean,
    machineDirs: JsonObject[],
  ): JsonObject => {
    const row: JsonObject = {
      machine: id,
      name: machineName(machineDirs),
      local,
      dirs: machineDirs,
    };
    const report = id !== null ? reports.get(id) : undefined;
    if (report) {
      if (typeof report["name"] === "string" && report["name"].length > 0) {
        row["name"] = report["name"];
      }
      row["sync"] = {
        written: fieldOrNull(report, "written"),
        main: fieldOrNull(report, "main"),
        synced_shared: fieldOrNull(report, "synced_shared"),
        stale: fieldOrNull(report, "stale"),
        missing: fieldOrNull(report, "missing_on_remote"),
        forgotten: fieldOrNull(report, "forgotten"),
        facts: fieldOrNull(report, "facts"),
      };
    }
    return row;
  };

  // 顺序：Local -> Remote(按 machine id 字典序) -> Unknown
  const list: JsonValue[] = [];
  if (localBucket !== null) {
    list.push(buildMachineRow(localMachine, true, localBucket));
  }
  for (const id of [...remoteBuckets.keys()].sort(cmpStr)) {
    list.push(buildMachineRow(id, false, remoteBuckets.get(id)!));
  }
  if (unknownBucket !== null) {
    list.push(buildMachineRow(null, false, unknownBucket));
  }
  return [list, buildConflicts(ctx)];
}

function dirRow(ctx: Ctx, change: string | null, dir: JsonValue): JsonObject {
  const row: JsonObject = {
    dir,
    branch: null,
    change,
    title: null,
    who: null,
    who_text: null,
    version: null,
    version_seq: null,
    files: [],
    files_total: 0,
    conflicts: 0,
    versions: 0,
    landed: 0,
    updated: null,
    gone: false,
    agent: null,
    state: null,
  };
  if (change === null) return row;
  const [who, text] = ctx.who(change);
  row["who"] = who;
  row["who_text"] = text;
  row["title"] = ctx.title(change);
  const c = ctx.change(change);
  if (c) {
    row["conflicts"] = fieldOrNull(c, "conflict_count");
    row["versions"] = fieldOrNull(c, "version_count");
    row["landed"] = fieldOrNull(c, "landing_count");
    const latest = isJsonObject(c["latest"]) ? c["latest"] : null;
    row["updated"] = latest ? fieldOrNull(latest, "created") : null;
    row["version"] = latest ? fieldOrNull(latest, "commit") : null;
    row["version_seq"] = latest ? fieldOrNull(latest, "seq") : null;
    const commit = latest && typeof latest["commit"] === "string"
      ? latest["commit"]
      : "";
    const cachedFiles = ctx.raw.files.get(commit);
    if (cachedFiles) {
      row["files"] = [...cachedFiles[0]];
      row["files_total"] = cachedFiles[1];
    }
  }
  return row;
}

function machineName(dirs: readonly JsonObject[]): JsonValue {
  for (const d of dirs) {
    if (isJsonObject(d["who"]) && typeof d["who"]["machine"] === "string") {
      return d["who"]["machine"];
    }
  }
  return null;
}

function agentOf(agent: JsonObject | null, dir: string | null): JsonValue {
  if (agent === null || dir === null) return null;
  const list = Array.isArray(agent["dirs"]) ? agent["dirs"] : [];
  const d = list.find((item) => isJsonObject(item) && item["dir"] === dir);
  if (!d || !isJsonObject(d)) return {};
  const heldArr = Array.isArray(d["held"]) ? d["held"] : [];
  let todos = 0;
  for (const h of heldArr) {
    if (isJsonObject(h) && h["todo"] === true) todos++;
  }
  const alarmsArr = Array.isArray(d["alarms"]) ? d["alarms"] : [];
  return {
    session: fieldOrNull(d, "session"),
    session_ended: fieldOrNull(d, "session_ended"),
    last_hook: fieldOrNull(d, "last_hook"),
    idle: fieldOrNull(d, "idle"),
    blocked: fieldOrNull(d, "blocked"),
    main_conflict: fieldOrNull(d, "main_conflict"),
    alarms: alarmsArr.length,
    held: heldArr.length,
    todos,
  };
}

function stateOf(agent: JsonObject | null, a: JsonValue): JsonValue {
  if (agent === null || a === null || !isJsonObject(a)) return null;
  const session = a["session"];
  const sessionEnded = a["session_ended"];
  if (
    session === null ||
    session === undefined ||
    (sessionEnded !== null && sessionEnded !== undefined)
  ) {
    return "none";
  }
  const alarms = typeof a["alarms"] === "number" ? a["alarms"] : 0;
  const todos = typeof a["todos"] === "number" ? a["todos"] : 0;
  const mainConflict = a["main_conflict"];
  if (
    alarms > 0 ||
    (mainConflict !== null && mainConflict !== undefined) ||
    todos > 0
  ) {
    return "stuck";
  }
  if (typeof a["idle"] === "number") return "idle";
  return "busy";
}

function buildConflicts(ctx: Ctx): JsonValue[] {
  const seen = new Set<string>();
  const list: JsonValue[] = [];
  for (const [id, change] of ctx.changes) {
    const conflicts = Array.isArray(change["conflicts"])
      ? change["conflicts"]
      : [];
    for (const c of conflicts) {
      if (!isJsonObject(c)) continue;
      const withId = typeof c["with"] === "string" ? c["with"] : null;
      const key = withId === null
        ? `${id}\0`
        : cmpStr(withId, id) < 0
        ? `${withId}\0${id}`
        : `${id}\0${withId}`;
      if (seen.has(key)) continue;
      seen.add(key);
      list.push({
        a: ctx.brief(id),
        b: withId === null ? null : ctx.brief(withId),
        paths: fieldOrNull(c, "paths"),
        since: fieldOrNull(c, "since"),
      });
    }
  }
  return list;
}

/** 交叉检查挑出来、还在的会坏的调用。没装 `aigit-crosscheck` 是 null。 */
export function buildCrosscheck(ctx: Ctx): JsonValue {
  const cc = ctx.plugin("crosscheck");
  if (!cc) return null;
  const hits = Array.isArray(cc["hits"]) ? cc["hits"] : [];
  const out: JsonValue[] = [];
  for (const h of hits) {
    if (!isJsonObject(h) || h["active"] !== true) continue;
    const change = typeof h["change"] === "string" ? h["change"] : "";
    const landingId = typeof h["landing"] === "string" ? h["landing"] : null;
    const a = ctx.briefWithLanding(
      change,
      ctx.landingBy(landingId, change),
    );
    const other = typeof h["other"] === "string" && h["other"].length > 0
      ? h["other"]
      : null;
    const b = other === null ? null : ctx.briefWithLanding(
      other,
      ctx.landingBy(
        typeof h["other_landing"] === "string" ? h["other_landing"] : null,
        other,
      ),
    );
    const at = isJsonObject(h["at"]) ? h["at"] : null;
    out.push({
      a,
      b,
      kind: fieldOrNull(h, "kind"),
      key: fieldOrNull(h, "key"),
      file: at ? fieldOrNull(at, "file") : null,
      text: fieldOrNull(h, "text"),
      since: fieldOrNull(h, "first_seen"),
    });
  }
  return out;
}
