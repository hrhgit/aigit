// 工作记录（首页）：每个会话的每次请求、它改了什么、落了什么，按机器分开，`GET /api/work`。

import { PluginLocator } from "@aigit/web-kit/kit/aigit.ts";
import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import type { JsonObject, JsonValue } from "@aigit/web-kit/kit/error.ts";
import {
  buildWork,
  Commits,
  measureAsync,
  unsharedAsync,
  type WorkInput,
} from "@aigit/web-kit/work/mod.ts";
import { aigitJsonAsync, type Fetched } from "../cmd.ts";
import type { Raw, Source } from "../fetch.ts";
import { WorkLog } from "./log.ts";

/** 看多少天以内的。 */
const DAYS = 14;
/** 会话标题隔多久重问一次：要翻各宿主的历史，比别的命令慢。 */
const TITLES_TTL_MS = 60_000;

/** 用上次的版本号查列表。不带版本号的回答只用这一轮。 */
class Rows {
  revision: string | null = null;
  value: JsonValue | null = null;

  queryAsync(source: Source, args: readonly string[]): Promise<Fetched> {
    const full = this.revision !== null
      ? [...args, "--if-revision", this.revision]
      : [...args];
    return aigitJsonAsync(source.cwd, full, source.timeoutMs);
  }

  update(key: string, reply: JsonValue | null): void {
    if (reply === null) {
      this.revision = null;
      this.value = null;
      return;
    }
    if (!isJsonObject(reply)) {
      this.revision = null;
      this.value = null;
      return;
    }
    if (reply["unchanged"] !== true) {
      this.revision = typeof reply["revision"] === "string"
        ? reply["revision"]
        : null;
      this.value = fieldOrNull(reply, key);
    }
  }
}

/** 跨几次整理留着的。 */
export class WorkCache {
  readonly log: WorkLog = new WorkLog();
  readonly commits: Commits = new Commits();
  titles: { atMs: number; value: JsonValue } | null = null;
  readonly cards: Rows = new Rows();
  readonly turns: Rows = new Rows();
  readonly reported: Rows = new Rows();
  since = 0;
  readonly distance: Map<string, JsonValue> = new Map();
}

/** 一次整理的结果。 */
export interface WorkSnapshot {
  /** 页面要的总表，原话和回复只带开头。 */
  view: JsonObject;
  /** 本机请求的全文，`GET /api/turn` 从这里找。 */
  turns: JsonValue;
}

async function refreshWorkAsync(
  source: Source,
  cache: WorkCache,
  raw: Raw,
  since: number,
  from: number,
  events: readonly JsonValue[],
): Promise<JsonValue[]> {
  if (cache.since !== since) {
    cache.turns.revision = null;
    cache.since = since;
  }
  const errors: JsonValue[] = [];
  const take = (what: string, got: Fetched | null): JsonValue | null => {
    if (got === null) return null;
    if (got.ok) return got.value;
    errors.push({ what, message: got.error });
    return null;
  };

  const hasAgent = raw.plugins.get("agent")?.kind === "ok";
  const locator = PluginLocator.load(source.git);
  const hasMessage = locator.find("message") !== null;
  const hasCard = locator.find("card") !== null;
  const oldTitles = cache.titles;
  cache.titles = null;
  const sinceArg = String(since);

  const turnsTask = hasAgent
    ? cache.turns.queryAsync(source, ["agent", "turns", "--since", sinceArg])
    : Promise.resolve(null);
  const reportedTask = hasMessage
    ? cache.reported.queryAsync(source, [
      "message",
      "turns",
      "--skip-local-turns",
    ])
    : Promise.resolve(null);
  const cardsTask = hasCard
    ? cache.cards.queryAsync(source, ["card", "ls", "--all", "--summary"])
    : Promise.resolve(null);
  const titlesTask = (async (): Promise<
    { atMs: number; value: JsonValue } | null
  > => {
    if (oldTitles !== null && Date.now() - oldTitles.atMs < TITLES_TTL_MS) {
      return oldTitles;
    }
    if (!hasAgent) return null;
    const res = await aigitJsonAsync(
      source.cwd,
      ["agent", "sessions"],
      source.timeoutMs,
    );
    if (res.ok && isJsonObject(res.value)) {
      return { atMs: Date.now(), value: fieldOrNull(res.value, "sessions") };
    }
    return oldTitles;
  })();
  const readTask = cache.log.readNewAsync(source, from, events);

  const [turns, reported, cards, titles, readErr] = await Promise.all([
    turnsTask,
    reportedTask,
    cardsTask,
    titlesTask,
    readTask,
  ]);

  cache.turns.update("turns", take("agent turns", turns));
  cache.reported.update("machines", take("message turns", reported));
  const cardsReply = take("card ls", cards);
  if (cardsReply === null && hasCard) {
    // 卡片临时查不到时保留上轮结果，下次重新取全量。
    cache.cards.revision = null;
  } else {
    cache.cards.update("cards", cardsReply);
  }
  if (readErr !== null) {
    errors.push({ what: "events", message: readErr });
  }
  cache.titles = titles;
  return errors;
}

export async function snapshotWorkAsync(
  source: Source,
  cache: WorkCache,
  raw: Raw,
  state: JsonObject,
  now: number,
  from: number,
  events: readonly JsonValue[],
): Promise<WorkSnapshot> {
  // 按整天取，不然每一秒都算变了。
  const since = (Math.floor(now / 86400) - DAYS) * 86400;
  const errors = await refreshWorkAsync(
    source,
    cache,
    raw,
    since,
    from,
    events,
  );
  cache.log.changes.forgetBefore(since);

  const cards = Array.isArray(cache.cards.value) ? cache.cards.value : [];
  const wantedCommits: string[] = [...cache.log.changes.landedCommits()];
  for (const c of cards) {
    if (isJsonObject(c) && Array.isArray(c["landed"])) {
      for (const commit of c["landed"]) {
        if (typeof commit === "string") wantedCommits.push(commit);
      }
    }
  }
  await cache.commits.loadAsync(source.git, wantedCommits);

  const multiState = raw.plugins.get("multi");
  const sync = multiState?.kind === "ok" && isJsonObject(multiState.value)
    ? multiState.value
    : null;
  const trunk = sync && isJsonObject(sync["trunk"]) ? sync["trunk"] : null;
  const shared = trunk && typeof trunk["shared"] === "string"
    ? trunk["shared"]
    : null;
  const machines = sync && Array.isArray(sync["machines"])
    ? sync["machines"]
    : [];

  const [unshared] = await Promise.all([
    shared !== null ? unsharedAsync(source.git, shared) : Promise.resolve(null),
    measureAsync(source.git, machines, shared, cache.distance),
  ]);

  const machineNames = new Map<string, JsonValue>();
  if (Array.isArray(state["machines"])) {
    for (const m of state["machines"]) {
      if (!isJsonObject(m)) continue;
      const id = typeof m["machine"] === "string" ? m["machine"] : "";
      machineNames.set(id, fieldOrNull(m, "name"));
    }
  }
  if (Array.isArray(state["errors"])) {
    for (const e of state["errors"]) errors.push(e);
  }

  const input: WorkInput = {
    now,
    since,
    repo: fieldOrNull(state, "repo"),
    decisions: fieldOrNull(state, "decisions"),
    errors,
    localMachine: raw.machine ?? "",
    turns: cache.turns.value,
    titles: cache.titles ? cache.titles.value : null,
    cards,
    reported: cache.reported.value,
    machines,
    machineNames,
    shared,
    changes: cache.log.changes,
    commits: cache.commits,
    unshared,
    distance: cache.distance,
  };
  return {
    view: buildWork(input),
    turns: cache.turns.value ?? null,
  };
}
