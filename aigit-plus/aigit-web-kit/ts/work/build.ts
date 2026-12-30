// 把请求、改动和落地对成一张表：机器、会话、每次请求。纯计算，不跑命令。

import {
  cmpStr,
  type JsonArray,
  type JsonObject,
  type JsonValue,
  takeChars,
} from "../kit/error.ts";
import { fieldOrNull, isJsonObject } from "../kit/decode.ts";
import type { Change, Changes, Commits, Landing } from "./log.ts";
import { buildTasks } from "./tasks.ts";

/** 总表里原话和回复各带多少个字符，全文另取。 */
const BRIEF = 400;

export interface WorkInput {
  now: number;
  since: number;
  repo: JsonValue;
  decisions: JsonValue;
  errors: JsonValue[];
  localMachine: string | null;
  /** 本机请求，没有记录时为 null。 */
  turns: JsonValue | null;
  titles: JsonValue;
  cards: JsonValue[];
  /** 各台机器上报的请求和会话名单。 */
  reported: JsonValue | null;
  machines: JsonValue[];
  machineNames: Map<string, JsonValue>;
  shared: string | null;
  changes: Changes;
  commits: Commits;
  /** 本机主干上还没共享的提交，无法确定时为 null。 */
  unshared: string[] | null;
  distance: Map<string, JsonValue>;
}

export interface Lane {
  machine: string;
  agent: string;
  dir: JsonValue;
  title: JsonValue;
  turns: JsonObject[];
  changes: JsonObject[];
  cards: JsonObject[];
}

export type Lanes = Map<string, Lane>;

export function laneKey(machine: string, agent: string): string {
  return `${machine}\0${agent}`;
}

export function distanceKey(main: string, shared: string): string {
  return `${main}\0${shared}`;
}

export function textOf(v: JsonValue | undefined): string {
  return typeof v === "string" ? v : "";
}

export function intOf(v: JsonValue | undefined): number | null {
  return typeof v === "number" && Number.isInteger(v) ? v : null;
}

export function clipCard(value: JsonValue): JsonValue {
  if (typeof value === "string") {
    return takeChars(value, 1000);
  }
  if (Array.isArray(value)) {
    return value.map(clipCard);
  }
  if (isJsonObject(value)) {
    const out: JsonObject = {};
    for (const [k, v] of Object.entries(value)) {
      out[k] = clipCard(v);
    }
    return out;
  }
  return value;
}

function getOrCreateLane(lanes: Lanes, machine: string, agent: string): Lane {
  const key = laneKey(machine, agent);
  let lane = lanes.get(key);
  if (!lane) {
    lane = {
      machine,
      agent,
      dir: null,
      title: null,
      turns: [],
      changes: [],
      cards: [],
    };
    lanes.set(key, lane);
  }
  return lane;
}

function sortedLaneEntries(lanes: Lanes): Lane[] {
  return [...lanes.values()].sort((a, b) =>
    cmpStr(a.machine, b.machine) || cmpStr(a.agent, b.agent)
  );
}

function cmpOptInt(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0;
  if (a === null) return -1;
  if (b === null) return 1;
  return a - b;
}

function listOf(v: JsonValue | null | undefined): JsonValue[] {
  return Array.isArray(v) ? v : [];
}

function address(row: JsonObject): string {
  return `${textOf(row["agent"])}/${textOf(row["session"])}`;
}

function addTurn(lanes: Lanes, machine: string, raw: JsonValue): void {
  if (!isJsonObject(raw)) return;
  const lane = getOrCreateLane(lanes, machine, address(raw));
  if (raw["dir"] !== undefined && raw["dir"] !== null) {
    lane.dir = raw["dir"];
  }
  const brief = (key: string): JsonValue => {
    const s = raw[key];
    return typeof s === "string" ? takeChars(s, BRIEF) : null;
  };
  lane.turns.push({
    start: fieldOrNull(raw, "start"),
    end: fieldOrNull(raw, "end"),
    state: fieldOrNull(raw, "state"),
    last_seen: fieldOrNull(raw, "last_seen"),
    text: brief("text"),
    reply: brief("reply"),
    landings: [],
  });
}

/** 时间 `at` 落在哪次请求里：开始得最晚、又不晚于它的那次。 */
function turnAt(lane: Lane, at: number): number | null {
  for (let i = lane.turns.length - 1; i >= 0; i--) {
    const s = intOf(lane.turns[i]!["start"]);
    if (s !== null && s <= at) return i;
  }
  return null;
}

export function landingRow(
  input: WorkInput,
  l: Landing,
  c: Change,
): JsonObject {
  const commit = input.commits.get(l.commit);
  const commitObj = isJsonObject(commit) ? commit : null;
  const shared = input.unshared === null
    ? null
    : !input.unshared.includes(l.commit);
  return {
    commit: l.commit,
    time: l.time,
    subject: commitObj ? fieldOrNull(commitObj, "subject") : null,
    files: commitObj ? fieldOrNull(commitObj, "files") : null,
    files_total: commitObj ? fieldOrNull(commitObj, "files_total") : null,
    shared,
    conflicts: c.conflicts,
    rejected: c.rejected,
  };
}

function addChange(
  lanes: Lanes,
  input: WorkInput,
  local: string,
  id: string,
  c: Change,
): void {
  const machine = c.machine ?? local;
  const loose: JsonObject[] = [];
  for (const l of c.landings) {
    const row = landingRow(input, l, c);
    const lane = lanes.get(laneKey(machine, l.agent ?? ""));
    const idx = lane ? turnAt(lane, l.made) : null;
    if (lane && idx !== null) {
      const landings = lane.turns[idx]!["landings"];
      if (Array.isArray(landings)) landings.push(row);
    } else {
      loose.push(row);
    }
  }
  // 落地全都对上了请求、自己也结束了的改动，没有别的可说。
  if (!c.open && loose.length === 0 && c.landings.length > 0) {
    return;
  }
  const lane = getOrCreateLane(lanes, machine, c.agent ?? "");
  let made = c.start;
  if (c.versions.size > 0) {
    made = -Infinity;
    for (const ts of c.versions.values()) {
      if (ts > made) made = ts;
    }
  }
  const idx = turnAt(lane, made);
  const turn = idx !== null ? fieldOrNull(lane.turns[idx]!, "start") : null;
  lane.changes.push({
    change: id,
    title: c.title,
    start: c.start,
    end: c.last,
    open: c.open,
    conflict: c.conflict === null ? null : [...c.conflict],
    landings: loose,
    turn,
  });
}

function nameLanes(lanes: Lanes, input: WorkInput, local: string): void {
  const apply = (machine: string, rows: JsonValue | undefined) => {
    for (const item of listOf(rows)) {
      if (!isJsonObject(item)) continue;
      const lane = lanes.get(laneKey(machine, address(item)));
      if (!lane) continue;
      if (lane.title === null && item["title"] !== undefined) {
        lane.title = item["title"];
      }
      if (lane.dir === null && item["dir"] !== undefined) {
        lane.dir = item["dir"];
      }
    }
  };
  apply(local, input.titles);
  for (const m of listOf(input.reported)) {
    if (!isJsonObject(m)) continue;
    apply(textOf(m["machine"]), m["sessions"]);
  }
}

function addCards(lanes: Lanes, input: WorkInput, local: string): void {
  for (const raw of input.cards) {
    if (!isJsonObject(raw)) continue;
    if (raw["auto"] !== false || intOf(raw["start"]) === null) continue;
    const machine = typeof raw["machine"] === "string" ? raw["machine"] : local;
    const agent = textOf(raw["agent"]);
    const key = laneKey(machine, agent);
    let lane: Lane | undefined;
    if (agent.length > 0 && lanes.has(key)) {
      lane = lanes.get(key);
    } else {
      const cardDir = raw["dir"];
      let matched: Lane | undefined;
      let count = 0;
      for (const cand of lanes.values()) {
        if (
          cand.machine === machine &&
          cand.agent.length > 0 &&
          typeof cand.dir === "string" &&
          cand.dir === cardDir
        ) {
          matched = cand;
          count++;
          if (count > 1) break;
        }
      }
      if (count === 1) lane = matched;
    }
    if (lane) {
      const row: JsonObject = {};
      for (const [k, v] of Object.entries(raw)) {
        if (
          k === "machine" || k === "requests" || k === "reply" ||
          k === "turns_available"
        ) {
          continue;
        }
        row[k] = v;
      }
      if (Array.isArray(row["actual"])) {
        row["actual"] = (row["actual"] as JsonArray).slice(0, 100);
      }
      lane.cards.push(clipCard(row) as JsonObject);
    }
  }
  for (const lane of lanes.values()) {
    lane.cards.sort((a, b) => cmpOptInt(intOf(a["start"]), intOf(b["start"])));
  }
}

function buildMachines(
  input: WorkInput,
  local: string,
  reporting: Set<string>,
): JsonObject[] {
  const named = input.machineNames;
  const rows: JsonObject[] = [];
  for (const item of input.machines) {
    if (!isJsonObject(item) || item["forgotten"] === true) continue;
    const mId = textOf(item["machine"]);
    const here = input.localMachine !== null &&
      (typeof item["self"] === "boolean"
        ? item["self"]
        : item["machine"] === input.localMachine);
    const farVal = input.distance.get(
      distanceKey(textOf(item["main"]), input.shared ?? ""),
    );
    const far = isJsonObject(farVal) ? farVal : null;
    rows.push({
      machine: fieldOrNull(item, "machine"),
      name: fieldOrNull(item, "name"),
      local: here,
      site: fieldOrNull(item, "site"),
      written: fieldOrNull(item, "written"),
      main: fieldOrNull(item, "main"),
      ahead: far ? fieldOrNull(far, "ahead") : null,
      behind: far ? fieldOrNull(far, "behind") : null,
      turns: here || reporting.has(mId),
    });
  }
  if (input.localMachine !== null && !rows.some((r) => r["local"] === true)) {
    rows.push({
      machine: local,
      name: named.get(local) ?? null,
      local: true,
      site: null,
      written: null,
      main: null,
      ahead: null,
      behind: null,
      turns: true,
    });
  }
  const listed = new Set(rows.map((r) => textOf(r["machine"])));
  const changeIds = [...input.changes.all.keys()].sort(cmpStr);
  for (const cid of changeIds) {
    const id = input.changes.all.get(cid)!.machine;
    if (
      id !== null && !listed.has(id) && !rows.some((r) => r["machine"] === id)
    ) {
      rows.push({
        machine: id,
        name: named.get(id) ?? null,
        local: false,
        site: null,
        written: null,
        main: null,
        ahead: null,
        behind: null,
        turns: reporting.has(id),
      });
    }
  }
  const reportedList = listOf(input.reported);
  for (const row of rows) {
    const mVal = row["machine"];
    const found = reportedList.find((r) =>
      isJsonObject(r) && r["machine"] === mVal
    );
    if (isJsonObject(found) && Array.isArray(found["sessions"])) {
      row["sessions"] = {
        at: fieldOrNull(found, "sessions_at"),
        count: found["sessions"].length,
      };
    } else {
      row["sessions"] = null;
    }
  }
  rows.sort((a, b) =>
    Number(a["local"] !== true) - Number(b["local"] !== true)
  );
  return rows;
}

export function buildWork(input: WorkInput): JsonObject {
  const local = input.localMachine ?? "";
  const lanes: Lanes = new Map();
  for (const t of listOf(input.turns)) {
    addTurn(lanes, local, t);
  }
  const reporting = new Set<string>();
  for (const m of listOf(input.reported)) {
    if (!isJsonObject(m)) continue;
    const id = textOf(m["machine"]);
    const isLocal = input.localMachine !== null &&
      (typeof m["local"] === "boolean"
        ? m["local"]
        : id === input.localMachine);
    if (isLocal) continue;
    if (m["turns"] !== undefined && m["turns"] !== null) {
      reporting.add(id);
    }
    for (const t of listOf(m["turns"])) {
      if (!isJsonObject(t)) continue;
      const end = intOf(t["end"]);
      if (end === null || end >= input.since) {
        addTurn(lanes, id, t);
      }
    }
  }
  for (const lane of lanes.values()) {
    lane.turns.sort((a, b) => cmpOptInt(intOf(a["start"]), intOf(b["start"])));
  }
  // BTreeMap 顺序：按改动号字典序遍历
  for (const id of [...input.changes.all.keys()].sort(cmpStr)) {
    addChange(lanes, input, local, id, input.changes.all.get(id)!);
  }
  for (const lane of lanes.values()) {
    for (const t of lane.turns) {
      if (Array.isArray(t["landings"])) {
        (t["landings"] as JsonObject[]).sort((a, b) =>
          cmpOptInt(intOf(a["time"]), intOf(b["time"]))
        );
      }
    }
  }
  nameLanes(lanes, input, local);
  addCards(lanes, input, local);
  const tasks = buildTasks(lanes, input, local);
  const sessions = sortedLaneEntries(lanes).map((lane) => {
    const slash = lane.agent.indexOf("/");
    const host = slash >= 0 ? lane.agent.slice(0, slash) : lane.agent;
    const session = slash >= 0 ? lane.agent.slice(slash + 1) : "";
    return {
      machine: lane.machine,
      agent: host,
      session,
      dir: lane.dir,
      title: lane.title,
      turns: lane.turns,
      changes: lane.changes,
      cards: lane.cards,
    };
  });
  return {
    ok: true,
    time: input.now,
    since: input.since,
    repo: input.repo,
    recording: input.turns !== null,
    has_overview: input.localMachine !== null,
    has_conflicts: input.localMachine !== null,
    machines: buildMachines(input, local, reporting),
    sessions,
    tasks,
    decisions: input.decisions,
    errors: input.errors,
  };
}
