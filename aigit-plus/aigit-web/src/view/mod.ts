// 把拿到的原始数据整理成页面要的样子：`GET /api/state` 的回答。纯计算，不跑命令。

import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  type JsonObject,
  type JsonValue,
  takeChars,
} from "@aigit/web-kit/kit/error.ts";
import type { Fetched } from "../cmd.ts";
import type { Raw } from "../fetch.ts";
import { buildAlerts } from "./alerts.ts";
import { buildCrosscheck, buildDirs } from "./dirs.ts";
import { buildMainLine } from "./main_line.ts";

/** 整理时大家都要看的东西。 */
export class Ctx {
  readonly raw: Raw;
  readonly open: readonly JsonValue[];
  readonly changes: Map<string, JsonObject>;
  readonly landings: JsonValue | null;

  constructor(
    raw: Raw,
    open: readonly JsonValue[],
    landings: JsonValue | null,
  ) {
    this.raw = raw;
    this.open = open;
    this.landings = landings;
    const pairs: Array<[string, JsonObject]> = [];
    for (const c of open) {
      if (isJsonObject(c) && typeof c["id"] === "string") {
        pairs.push([c["id"], c]);
      }
    }
    pairs.sort((a, b) => cmpStr(a[0], b[0]));
    this.changes = new Map(pairs);
  }

  /** 插件问到的 `status --json`；没装或没成是 null。 */
  plugin(name: string): JsonObject | null {
    const p = this.raw.plugins.get(name);
    if (p?.kind === "ok" && isJsonObject(p.value)) return p.value;
    return null;
  }

  change(id: string): JsonObject | null {
    return this.changes.get(id) ?? null;
  }

  /** 一个改动是谁：有三段名字就用 who，没有退回 name。 */
  who(id: string): [JsonValue, string] {
    const c = this.change(id);
    const who = c ? fieldOrNull(c, "who") : null;
    const name = c && typeof c["name"] === "string" ? c["name"] : "";
    return [who, whoText(who, name)];
  }

  title(id: string): JsonValue {
    const c = this.change(id);
    return c ? fieldOrNull(c, "title") : null;
  }

  dirOf(id: string): JsonValue {
    const c = this.change(id);
    if (!c || !isJsonObject(c["dir"])) return null;
    return fieldOrNull(c["dir"], "path");
  }

  brief(id: string): JsonObject {
    const [who, text] = this.who(id);
    return {
      change: id,
      title: this.title(id),
      who,
      who_text: text,
      dir: this.dirOf(id),
    };
  }

  /** 按提交号或改动号从主干落地表（含补查表）找一条落地记录。 */
  landingBy(commit: string | null, change: string | null): JsonObject | null {
    const list = Array.isArray(this.landings) ? this.landings : [];
    if (commit !== null) {
      for (const l of list) {
        if (isJsonObject(l) && l["commit"] === commit) return l;
      }
      const hit = this.raw.culpritLandings.get(commit);
      if (hit) return hit;
    }
    if (change === null) return null;
    for (const l of list) {
      if (isJsonObject(l) && l["change"] === change) return l;
    }
    for (const l of this.raw.culpritLandings.values()) {
      if (l["change"] === change) return l;
    }
    return null;
  }

  /** 改动的简短样子；改动已关闭不在开放表里时，用主干落地记录补全标题与三段名字。 */
  briefWithLanding(id: string, landing: JsonObject | null): JsonObject {
    const brief = this.brief(id);
    if (landing) {
      const lWho = fieldOrNull(landing, "who");
      const author = typeof landing["author"] === "string"
        ? landing["author"]
        : "";
      if (brief["who"] === null && lWho !== null) {
        brief["who"] = structuredClone(lWho);
        brief["who_text"] = whoText(lWho, author);
      } else if (
        (typeof brief["who_text"] !== "string" ||
          brief["who_text"].length === 0) &&
        author.length > 0
      ) {
        brief["who_text"] = author;
      }
      const subject = fieldOrNull(landing, "subject");
      if (brief["title"] === null && subject !== null) {
        brief["title"] = subject;
      }
    }
    return brief;
  }
}

/**
 * 三段名字给人看的写法：`alice@laptop/claude#5f3a`，没有 agent 时 `alice@laptop`
 * （见 `docs/core/names.md`）。没有 `who` 时就是 `name`。
 */
export function whoText(who: JsonValue, name: string): string {
  if (!isJsonObject(who)) return name;
  const n = who["name"];
  if (typeof n !== "string" || n.length === 0) return name;
  let text = n;
  const m = who["machine"];
  if (typeof m === "string" && m.length > 0) {
    text += `@${m}`;
  }
  const agent = who["agent"];
  if (typeof agent === "string" && agent.length > 0) {
    const slash = agent.indexOf("/");
    const host = slash >= 0 ? agent.slice(0, slash) : agent;
    const session = slash >= 0 ? agent.slice(slash + 1) : "";
    text += `/${host}`;
    if (session.length > 0) {
      text += `#${takeChars(session, 4)}`;
    }
  }
  return text;
}

/** 整理一遍。`now` 是现在的 Unix 秒。 */
export function buildView(raw: Raw, now: number): JsonObject {
  const errors: JsonObject[] = [];
  const take = (what: string, f: Fetched | null): JsonValue | null => {
    if (f === null) return null;
    if (f.ok) return f.value;
    errors.push({ what, message: f.error });
    return null;
  };

  const changesVal = take("changes", raw.changes);
  const open = isJsonObject(changesVal) && Array.isArray(changesVal["changes"])
    ? changesVal["changes"]
    : [];
  const dirs = take("dirs", raw.dirs);
  const queue = take("queue", raw.queue);
  const landings = take("landings", raw.landings);

  const plugins: JsonObject[] = [];
  for (const name of [...raw.plugins.keys()].sort(cmpStr)) {
    const st = raw.plugins.get(name)!;
    if (st.kind === "missing") {
      plugins.push({ name, state: "missing", error: null });
    } else if (st.kind === "failed") {
      errors.push({ what: `${name} status`, message: st.error });
      plugins.push({ name, state: "failed", error: st.error });
    } else {
      plugins.push({ name, state: "ok", error: null });
    }
  }

  const ctx = new Ctx(raw, open, landings);
  const [machines, conflicts] = buildDirs(ctx, dirs);
  const main = buildMainLine(ctx, queue, landings);
  const alerts = buildAlerts(ctx, queue, main);

  const multi = ctx.plugin("multi");
  const sync: JsonValue = multi
    ? (() => {
      const trunk = isJsonObject(multi["trunk"]) ? multi["trunk"] : null;
      return {
        remote: fieldOrNull(multi, "remote"),
        shared: trunk ? fieldOrNull(trunk, "shared") : null,
        relation: trunk ? fieldOrNull(trunk, "relation") : null,
        running: fieldOrNull(multi, "running"),
        paused: fieldOrNull(multi, "paused"),
        offline_since: fieldOrNull(multi, "offline_since"),
        notification: fieldOrNull(multi, "notification"),
      };
    })()
    : null;

  const cardPlugin = ctx.plugin("card");
  const dispatchPlugin = ctx.plugin("dispatch");

  return {
    ok: true,
    time: now,
    machines,
    sync,
    cards: cardPlugin ? fieldOrNull(cardPlugin, "sent") : null,
    dispatch_running: dispatchPlugin
      ? fieldOrNull(dispatchPlugin, "running")
      : null,
    conflicts,
    crosscheck: buildCrosscheck(ctx),
    main,
    alarms: alerts.alarms,
    held: alerts.held,
    decisions: alerts.decisions,
    plugins,
    errors,
  };
}
