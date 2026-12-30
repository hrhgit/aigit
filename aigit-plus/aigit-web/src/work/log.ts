// 从中心事件里记下每个改动的经过。

import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import type { JsonValue } from "@aigit/web-kit/kit/error.ts";
import { Changes, makeChange } from "@aigit/web-kit/work/mod.ts";
import type { Source } from "../fetch.ts";
import { visitEventsAsync } from "../hub.ts";

function stringPaths(v: JsonValue | undefined): string[] {
  if (!Array.isArray(v)) return [];
  const out: string[] = [];
  for (const item of v) {
    if (typeof item === "string") out.push(item);
  }
  return out;
}

export class WorkLog {
  seq = 0;
  readonly changes: Changes = new Changes();

  /** 首轮补齐服务启动之前的历史，之后直接用总览本轮已经拿到的事件。 */
  async readNewAsync(
    source: Source,
    from: number,
    events: readonly JsonValue[],
  ): Promise<string | null> {
    if (this.seq < from) {
      const error = await visitEventsAsync(
        source,
        this.seq,
        from,
        (e) => this.apply(e),
      );
      if (error !== null) {
        this.seq = 0;
        this.changes.all.clear();
        return error;
      }
    }
    for (const event of events) {
      this.apply(event);
    }
    return null;
  }

  apply(e: JsonValue): void {
    if (!isJsonObject(e)) return;
    if (typeof e["seq"] === "number" && Number.isInteger(e["seq"])) {
      this.seq = Math.max(this.seq, e["seq"]);
    }
    const id = e["change"];
    const kind = e["kind"];
    if (typeof id !== "string" || typeof kind !== "string") return;
    const d = isJsonObject(e["data"]) ? e["data"] : null;
    const time = typeof e["time"] === "number" && Number.isInteger(e["time"])
      ? e["time"]
      : 0;

    let c = this.changes.all.get(id);
    if (!c) {
      c = makeChange(time);
      this.changes.all.set(id, c);
    }

    const who = d && isJsonObject(d["who"]) ? d["who"] : null;
    const agent = who && typeof who["agent"] === "string" &&
        who["agent"].length > 0
      ? who["agent"]
      : null;
    if (kind === "opened" || kind === "version" || kind === "landed") {
      if (agent !== null) c.agent = agent;
      if (who && typeof who["machine_id"] === "string") {
        c.machine = who["machine_id"];
      }
    }

    switch (kind) {
      case "opened":
        c.title = d && typeof d["title"] === "string" ? d["title"] : "";
        break;
      case "version":
        if (d && typeof d["version"] === "string") {
          c.versions.set(d["version"], time);
        }
        break;
      case "conflict_found":
        c.conflicts += 1;
        if (!d || d["with"] === null || d["with"] === undefined) {
          c.conflict = stringPaths(d?.["paths"]);
        }
        return;
      case "conflict_cleared":
        if (!d || d["with"] === null || d["with"] === undefined) {
          c.conflict = null;
        }
        return;
      case "rejected":
        c.rejected += 1;
        break;
      case "landed":
        if (d && typeof d["main"] === "string") {
          const version = typeof d["version"] === "string" ? d["version"] : "";
          c.landings.push({
            commit: d["main"],
            time,
            made: c.versions.get(version) ?? time,
            agent: agent ?? c.agent,
          });
        }
        break;
      case "closed":
        c.open = false;
        break;
      default:
        break;
    }
    c.last = Math.max(c.last, time);
  }
}
