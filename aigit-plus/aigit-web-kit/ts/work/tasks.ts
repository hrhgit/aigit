// 把仓库里的任务卡整理成以“仓库任务”为主轴的列表（与 `aigit-web-kit/src/work/tasks.rs` 一致）。

import { cmpStr, type JsonObject, type JsonValue } from "../kit/error.ts";
import { fieldOrNull, isJsonObject } from "../kit/decode.ts";
import {
  clipCard,
  intOf,
  landingRow,
  type Lane,
  laneKey,
  type Lanes,
  textOf,
  type WorkInput,
} from "./build.ts";
import type { Change } from "./log.ts";

const MAX_ACTUAL = 200;

interface CardItem {
  card: JsonObject;
  id: string;
  machine: string;
  lane: string | null;
  laneAgent: string | null;
  start: number;
  end: number | null;
}

function cmpOptInt(a: number | null, b: number | null): number {
  if (a === null && b === null) return 0;
  if (a === null) return -1;
  if (b === null) return 1;
  return a - b;
}

function arrayOrEmpty(v: JsonValue | undefined): JsonValue {
  return Array.isArray(v) ? v : [];
}

function matchLane(
  lanes: Lanes,
  machine: string,
  card: JsonObject,
): { key: string; agent: string } | null {
  const agent = textOf(card["agent"]);
  if (agent.length > 0) {
    const key = laneKey(machine, agent);
    if (lanes.has(key)) return { key, agent };
  }
  const dir = typeof card["dir"] === "string" && card["dir"].length > 0
    ? card["dir"]
    : null;
  if (dir === null) return null;
  let found: Lane | null = null;
  let count = 0;
  for (const lane of lanes.values()) {
    if (
      lane.machine === machine && lane.agent.length > 0 && lane.dir === dir
    ) {
      found = lane;
      count++;
      if (count > 1) return null;
    }
  }
  return found
    ? { key: laneKey(found.machine, found.agent), agent: found.agent }
    : null;
}

function collectCards(
  lanes: Lanes,
  input: WorkInput,
  local: string,
): CardItem[] {
  const out: CardItem[] = [];
  const seen = new Set<string>();
  for (const raw of input.cards) {
    if (!isJsonObject(raw)) continue;
    const id = textOf(raw["id"]);
    if (!id) continue;
    const machine = typeof raw["machine"] === "string" ? raw["machine"] : local;
    const dedupKey = `${machine}\0${id}`;
    if (seen.has(dedupKey)) continue;
    seen.add(dedupKey);
    const startRaw = intOf(raw["start"]);
    const start = (startRaw !== null && startRaw > 0)
      ? startRaw
      : (intOf(raw["published"]) ?? 0);
    if (start <= 0) continue;
    const end = intOf(raw["end"]);
    const last = intOf(raw["last"]) ?? end ?? start;
    const state = raw["state"];
    const active = state === "active" || state === "waiting" ||
      state === "paused";
    if (!active && last < input.since && start < input.since) continue;
    const matched = matchLane(lanes, machine, raw);
    out.push({
      card: raw,
      id,
      machine,
      lane: matched?.key ?? null,
      laneAgent: matched?.agent ?? null,
      start,
      end,
    });
  }
  return out;
}

function turnStop(
  turn: JsonObject,
  next: JsonObject | undefined,
  now: number,
): number {
  const start = intOf(turn["start"]) ?? 0;
  const end = intOf(turn["end"]);
  if (end !== null) return Math.max(end, start);
  if (turn["state"] === "running") return Math.max(now, start);
  const seen = Math.max(intOf(turn["last_seen"]) ?? start, start);
  const nextStart = next ? intOf(next["start"]) : null;
  return Math.max(nextStart === null ? seen : Math.min(seen, nextStart), start);
}

function resolveActor(
  card: JsonObject,
  laneAgent: string | null,
): [string, string] {
  const raw = textOf(card["agent"]);
  if (raw.length > 0) {
    const slash = raw.indexOf("/");
    return slash >= 0 ? [raw.slice(0, slash), raw.slice(slash + 1)] : [raw, ""];
  }
  if (laneAgent && laneAgent.length > 0) {
    const slash = laneAgent.indexOf("/");
    return slash >= 0
      ? [laneAgent.slice(0, slash), laneAgent.slice(slash + 1)]
      : [laneAgent, ""];
  }
  return [textOf(card["to"]), ""];
}

function changeRow(id: string, c: Change): JsonObject {
  return {
    change: id,
    title: c.title,
    start: c.start,
    end: c.last,
    open: c.open,
    conflict: c.conflict === null ? null : [...c.conflict],
    landings: [],
    turn: null,
  };
}

function buildCardTask(
  item: CardItem,
  turns: JsonObject[],
  lanes: Lanes,
  input: WorkInput,
  commitLandings: Map<string, JsonObject>,
  claimedChanges: Set<string>,
  claimedCommits: Set<string>,
): JsonObject {
  const card = item.card;
  const landingMap = new Map<string, JsonObject>();
  if (Array.isArray(card["landed"])) {
    for (const c of card["landed"]) {
      if (typeof c !== "string") continue;
      claimedCommits.add(c);
      if (!landingMap.has(c)) {
        const hit = commitLandings.get(c);
        if (hit) {
          landingMap.set(c, hit);
        } else {
          const meta = input.commits.get(c);
          const metaObj = isJsonObject(meta) ? meta : null;
          const shared = input.unshared === null
            ? null
            : !input.unshared.includes(c);
          landingMap.set(c, {
            commit: c,
            time: item.end ?? item.start,
            subject: metaObj ? fieldOrNull(metaObj, "subject") : null,
            files: metaObj ? fieldOrNull(metaObj, "files") : null,
            files_total: metaObj ? fieldOrNull(metaObj, "files_total") : null,
            shared,
            conflicts: 0,
            rejected: 0,
          });
        }
      }
    }
  }
  for (const turn of turns) {
    if (!Array.isArray(turn["landings"])) continue;
    for (const l of turn["landings"]) {
      if (isJsonObject(l) && typeof l["commit"] === "string") {
        claimedCommits.add(l["commit"]);
        if (!landingMap.has(l["commit"])) {
          landingMap.set(l["commit"], l);
        }
      }
    }
  }
  const landings = [...landingMap.keys()]
    .sort(cmpStr)
    .map((k) => landingMap.get(k)!)
    .sort((a, b) => cmpOptInt(intOf(a["time"]), intOf(b["time"])));

  const changes: JsonObject[] = [];
  const seenChanges = new Set<string>();
  const conflicts = new Set<string>();
  if (Array.isArray(card["pending"])) {
    for (const cid of card["pending"]) {
      if (typeof cid !== "string") continue;
      claimedChanges.add(cid);
      if (!seenChanges.has(cid)) {
        seenChanges.add(cid);
        const c = input.changes.all.get(cid);
        if (c) {
          if (c.conflict) {
            for (const f of c.conflict) conflicts.add(f);
          }
          changes.push(changeRow(cid, c));
        }
      }
    }
  }
  if (item.lane !== null) {
    const lane = lanes.get(item.lane);
    if (lane) {
      for (const c of lane.changes) {
        const cid = textOf(c["change"]);
        if (!cid || seenChanges.has(cid)) continue;
        const cStart = intOf(c["start"]) ?? 0;
        const cEnd = intOf(c["end"]) ?? cStart;
        if (cEnd >= item.start && (item.end === null || cStart <= item.end)) {
          claimedChanges.add(cid);
          seenChanges.add(cid);
          if (Array.isArray(c["conflict"])) {
            for (const f of c["conflict"]) {
              if (typeof f === "string") conflicts.add(f);
            }
          }
          changes.push(c);
        }
      }
    }
  }

  const actualSet = new Set<string>();
  if (Array.isArray(card["actual"])) {
    for (const f of card["actual"]) {
      if (typeof f === "string") actualSet.add(f);
    }
  }
  for (const l of landings) {
    if (Array.isArray(l["files"])) {
      for (const f of l["files"]) {
        if (typeof f === "string") actualSet.add(f);
      }
    }
  }
  for (const f of conflicts) actualSet.add(f);
  const declaredTotal = typeof card["actual_total"] === "number" &&
      card["actual_total"] >= 0
    ? Math.trunc(card["actual_total"])
    : 0;
  const sortedActual = [...actualSet].sort(cmpStr);
  const actualTotal = Math.max(sortedActual.length, declaredTotal);
  const actual = sortedActual.slice(0, MAX_ACTUAL);

  let last = Math.max(intOf(card["last"]) ?? item.start, item.start);
  if (item.end !== null) last = Math.max(last, item.end);
  for (const t of turns) {
    const tEnd = intOf(t["end"]) ?? intOf(t["last_seen"]) ??
      intOf(t["start"]) ?? 0;
    last = Math.max(last, tEnd);
  }
  for (const l of landings) {
    last = Math.max(last, intOf(l["time"]) ?? 0);
  }

  const [host, session] = resolveActor(card, item.laneAgent);
  const row: JsonObject = {
    id: item.id,
    auto: card["auto"] === true,
    goal: fieldOrNull(card, "goal"),
    state: fieldOrNull(card, "state"),
    reason: fieldOrNull(card, "reason"),
    waiting_for: fieldOrNull(card, "waiting_for"),
    wait: fieldOrNull(card, "wait"),
    confirmed: fieldOrNull(card, "confirmed"),
    live_landings: fieldOrNull(card, "live_landings"),
    machine: item.machine,
    agent: host,
    session,
    dir: fieldOrNull(card, "dir"),
    start: item.start,
    end: item.end,
    last,
    published: fieldOrNull(card, "published"),
    minutes: fieldOrNull(card, "minutes"),
    done_when: fieldOrNull(card, "done_when"),
    plan: fieldOrNull(card, "plan"),
    bounds: arrayOrEmpty(card["bounds"]),
    alters: arrayOrEmpty(card["alters"]),
    tests: arrayOrEmpty(card["tests"]),
    after: arrayOrEmpty(card["after"]),
    follows: fieldOrNull(card, "follows"),
    to: fieldOrNull(card, "to"),
    model: fieldOrNull(card, "model"),
    effort: fieldOrNull(card, "effort"),
    on: fieldOrNull(card, "on"),
    order: fieldOrNull(card, "order"),
    result: fieldOrNull(card, "result"),
    result_from: fieldOrNull(card, "result_from"),
    lessons: arrayOrEmpty(card["lessons"]),
    files: arrayOrEmpty(card["files"]),
    actual,
    actual_total: actualTotal,
    conflict: [...conflicts].sort(cmpStr),
    turns,
    landings,
    changes,
    left: arrayOrEmpty(card["left"]),
    replaced_by: fieldOrNull(card, "replaced_by"),
  };
  return clipCard(row) as JsonObject;
}

function buildUnclaimedChanges(
  lanes: Lanes,
  input: WorkInput,
  local: string,
  claimedChanges: Set<string>,
  claimedCommits: Set<string>,
  claimedTurns: Set<string>,
): JsonObject[] {
  const out: JsonObject[] = [];
  for (const cid of [...input.changes.all.keys()].sort(cmpStr)) {
    const c = input.changes.all.get(cid)!;
    if (claimedChanges.has(cid)) continue;
    if (!c.open && c.landings.length === 0) continue;
    if (
      c.landings.length > 0 &&
      c.landings.every((l) => claimedCommits.has(l.commit))
    ) {
      continue;
    }
    if (!c.open && c.last < input.since) continue;

    const machine = c.machine ?? local;
    const agentRaw = c.agent ?? "";
    const slash = agentRaw.indexOf("/");
    const host = slash >= 0 ? agentRaw.slice(0, slash) : agentRaw;
    const session = slash >= 0 ? agentRaw.slice(slash + 1) : "";
    const key = laneKey(machine, agentRaw);
    const lane = lanes.get(key);

    const landings = c.landings
      .filter((l) => !claimedCommits.has(l.commit))
      .map((l) => landingRow(input, l, c))
      .sort((a, b) => cmpOptInt(intOf(a["time"]), intOf(b["time"])));

    const turns: JsonObject[] = [];
    if (lane) {
      let made = c.start;
      if (c.versions.size > 0) {
        made = -Infinity;
        for (const ts of c.versions.values()) {
          if (ts > made) made = ts;
        }
      }
      let ti = -1;
      for (let i = lane.turns.length - 1; i >= 0; i--) {
        const s = intOf(lane.turns[i]!["start"]);
        if (s !== null && s <= made) {
          ti = i;
          break;
        }
      }
      if (ti >= 0) {
        const tStart = intOf(lane.turns[ti]!["start"]);
        if (tStart !== null && !claimedTurns.has(`${key}\0${tStart}\0${ti}`)) {
          turns.push(lane.turns[ti]!);
        }
      }
    }

    const actualSet = new Set<string>();
    for (const l of landings) {
      if (Array.isArray(l["files"])) {
        for (const f of l["files"]) {
          if (typeof f === "string") actualSet.add(f);
        }
      }
    }
    const conflict = c.conflict ? [...c.conflict] : [];
    for (const f of conflict) actualSet.add(f);
    const sortedActual = [...actualSet].sort(cmpStr);
    const actualTotal = sortedActual.length;
    const actual = sortedActual.slice(0, MAX_ACTUAL);

    const firstTurnLine = (() => {
      const txt = turns[0]?.["text"];
      if (typeof txt !== "string") return null;
      for (const line of txt.split(/\r?\n/)) {
        const t = line.trim();
        if (t.length > 0) return t;
      }
      return null;
    })();
    const firstLandingSubj = (() => {
      const s = landings[0]?.["subject"];
      return typeof s === "string" && s.length > 0 ? s : null;
    })();
    const goal = firstTurnLine ?? firstLandingSubj ??
      (c.title.length > 0 ? c.title : "未建卡改动");

    const short = cid.slice(0, Math.min(cid.length, 8));
    const dir = lane ? lane.dir : null;
    const state = c.open ? "active" : "closed";
    const end = c.open ? null : c.last;
    const changes = c.open ? [changeRow(cid, c)] : [];

    const row: JsonObject = {
      id: `chg-${short}`,
      auto: true,
      goal,
      state,
      reason: c.open ? null : "done",
      wait: null,
      machine,
      agent: host,
      session,
      dir,
      start: c.start,
      end,
      last: c.last,
      published: null,
      minutes: null,
      done_when: null,
      plan: null,
      bounds: [],
      alters: [],
      tests: [],
      after: [],
      follows: null,
      to: null,
      model: null,
      effort: null,
      on: null,
      order: null,
      result: null,
      result_from: null,
      lessons: [],
      files: [],
      actual,
      actual_total: actualTotal,
      conflict,
      turns,
      landings,
      changes,
      left: [],
      replaced_by: null,
    };
    out.push(clipCard(row) as JsonObject);
  }
  return out;
}

export function buildTasks(
  lanes: Lanes,
  input: WorkInput,
  local: string,
): JsonObject[] {
  const commitLandings = new Map<string, JsonObject>();
  for (const cid of [...input.changes.all.keys()].sort(cmpStr)) {
    const c = input.changes.all.get(cid)!;
    for (const l of c.landings) {
      if (!commitLandings.has(l.commit)) {
        commitLandings.set(l.commit, landingRow(input, l, c));
      }
    }
  }

  const items = collectCards(lanes, input, local);
  const byLane = new Map<string, number[]>();
  for (let idx = 0; idx < items.length; idx++) {
    const key = items[idx]!.lane;
    if (key !== null) {
      let arr = byLane.get(key);
      if (!arr) {
        arr = [];
        byLane.set(key, arr);
      }
      arr.push(idx);
    }
  }
  for (const indices of byLane.values()) {
    indices.sort((a, b) =>
      (items[a]!.start - items[b]!.start) ||
      cmpStr(items[a]!.id, items[b]!.id)
    );
  }

  const cardTurns: JsonObject[][] = items.map(() => []);
  const claimedTurns = new Set<string>();
  for (const [key, indices] of byLane) {
    const lane = lanes.get(key);
    if (!lane) continue;
    for (let ti = 0; ti < lane.turns.length; ti++) {
      const turn = lane.turns[ti]!;
      const tStart = intOf(turn["start"]);
      if (tStart === null) continue;
      const tStop = turnStop(turn, lane.turns[ti + 1], input.now);
      let owner = -1;
      for (let k = indices.length - 1; k >= 0; k--) {
        const idx = indices[k]!;
        const it = items[idx]!;
        if (it.start <= tStop && (it.end === null || it.end >= tStart)) {
          owner = idx;
          break;
        }
      }
      if (owner >= 0) {
        cardTurns[owner]!.push(turn);
        claimedTurns.add(`${key}\0${tStart}\0${ti}`);
      }
    }
  }

  const tasks: JsonObject[] = [];
  const claimedChanges = new Set<string>();
  const claimedCommits = new Set<string>();
  for (let idx = 0; idx < items.length; idx++) {
    tasks.push(
      buildCardTask(
        items[idx]!,
        cardTurns[idx]!,
        lanes,
        input,
        commitLandings,
        claimedChanges,
        claimedCommits,
      ),
    );
  }
  tasks.push(
    ...buildUnclaimedChanges(
      lanes,
      input,
      local,
      claimedChanges,
      claimedCommits,
      claimedTurns,
    ),
  );

  const isActive = (v: JsonObject) =>
    v["state"] === "active" || v["state"] === "waiting" ||
    v["state"] === "paused";
  tasks.sort((a, b) => {
    const act = Number(isActive(b)) - Number(isActive(a));
    if (act !== 0) return act;
    const last = cmpOptInt(intOf(b["last"]), intOf(a["last"]));
    if (last !== 0) return last;
    const start = cmpOptInt(intOf(b["start"]), intOf(a["start"]));
    if (start !== 0) return start;
    return cmpStr(textOf(a["id"]), textOf(b["id"]));
  });
  return tasks;
}
