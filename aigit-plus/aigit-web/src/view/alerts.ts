// 报警、没送出的话、要人决定的事。

import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  cmpStr,
  type JsonObject,
  type JsonValue,
  shortId,
} from "@aigit/web-kit/kit/error.ts";
import type { Ctx } from "./mod.ts";

export interface Alerts {
  alarms: JsonValue[];
  held: JsonValue[];
  decisions: JsonValue[];
}

function optInt(v: JsonValue | undefined): number | null {
  return typeof v === "number" && Number.isInteger(v) ? v : null;
}

function cmpSinceDesc(a: JsonObject, b: JsonObject): number {
  const sa = optInt(a["since"]);
  const sb = optInt(b["since"]);
  if (sa === null && sb === null) return 0;
  if (sa === null) return 1;
  if (sb === null) return -1;
  return sb - sa;
}

export function buildAlerts(
  ctx: Ctx,
  queue: JsonValue | null,
  main: JsonObject,
): Alerts {
  const alarms: JsonObject[] = [];
  if (isJsonObject(queue) && Array.isArray(queue["alarms"])) {
    for (const a of queue["alarms"]) {
      if (!isJsonObject(a)) continue;
      alarms.push({
        kind: fieldOrNull(a, "alarm"),
        plugin: fieldOrNull(a, "by"),
        text: fieldOrNull(a, "text"),
        since: fieldOrNull(a, "first_seen"),
      });
    }
  }

  const held: JsonObject[] = [];
  for (const name of [...ctx.raw.plugins.keys()].sort(cmpStr)) {
    const state = ctx.raw.plugins.get(name)!;
    if (state.kind !== "ok" || !isJsonObject(state.value)) continue;
    const v = state.value;
    const take = (obj: JsonObject, dir: JsonValue): void => {
      if (Array.isArray(obj["alarms"])) {
        for (const item of obj["alarms"]) {
          if (!isJsonObject(item)) continue;
          const a = structuredClone(item);
          a["plugin"] = name;
          if (
            (a["dir"] === null || a["dir"] === undefined) &&
            dir !== null
          ) {
            a["dir"] = dir;
          }
          alarms.push(a);
        }
      }
      if (Array.isArray(obj["held"])) {
        for (const item of obj["held"]) {
          if (!isJsonObject(item)) continue;
          const h = structuredClone(item);
          h["plugin"] = name;
          held.push(h);
        }
      }
    };

    if (Array.isArray(v["dirs"])) {
      for (const d of v["dirs"]) {
        if (!isJsonObject(d)) continue;
        take(d, fieldOrNull(d, "dir"));
      }
      if (Array.isArray(v["alarms"])) {
        for (const item of v["alarms"]) {
          if (!isJsonObject(item)) continue;
          if (item["dir"] === null || item["dir"] === undefined) {
            const a = structuredClone(item);
            a["plugin"] = name;
            alarms.push(a);
          }
        }
      }
    } else {
      take(v, null);
    }
  }

  alarms.sort(cmpSinceDesc);
  held.sort(cmpSinceDesc);
  const decisions = buildDecisions(ctx, alarms, main);
  return { alarms, held, decisions };
}

function option(label: string, effect: string): JsonObject {
  return { label, effect };
}

function decision(
  kind: string,
  title: string,
  detail: JsonValue,
  since: JsonValue,
  options: JsonObject[],
): JsonObject {
  return { kind, title, detail, since, options };
}

function buildDecisions(
  ctx: Ctx,
  alarms: readonly JsonObject[],
  main: JsonObject,
): JsonObject[] {
  const out: JsonObject[] = [];

  for (const a of alarms) {
    if (a["kind"] !== "session_ended") continue;
    const dir = typeof a["dir"] === "string" ? a["dir"] : "?";
    out.push(
      decision(
        "session_ended",
        `${dir} 的会话结束了，还有没办完的事`,
        fieldOrNull(a, "text"),
        fieldOrNull(a, "since"),
        [
          option(
            "开一个会话接着做",
            "话和没落地的修改都还在，新会话改到有关的文件时会看到",
          ),
          option(
            "丢掉这些修改（aigit abandon）",
            "主干没有的内容先留备份再丢，改动关掉",
          ),
          option("先不管", "一直挂在这个目录上，报警不会消失"),
        ],
      ),
    );
  }

  if (Array.isArray(main["queue"])) {
    for (const e of main["queue"]) {
      if (!isJsonObject(e) || e["state"] !== "waiting") continue;
      const changeObj = isJsonObject(e["change"]) ? e["change"] : null;
      const title = (changeObj && typeof changeObj["title"] === "string"
        ? changeObj["title"]
        : null) ??
        (typeof e["message"] === "string" ? e["message"] : "");
      out.push(
        decision(
          "waiting",
          `落地请求 ${formatJsonVal(e["entry"])} 在等：${title}`,
          fieldOrNull(e, "detail"),
          fieldOrNull(e, "updated"),
          [
            option("等着", "等的那件事办完，插件会让它重问"),
            option(
              "重问一次（aigit queue retry）",
              "撤掉“还要等”的结论，让检查程序重新看一次",
            ),
            option("取消（aigit queue cancel）", "这次不落了，改动照旧开着"),
          ],
        ),
      );
    }
  }

  const tests = isJsonObject(main["tests"]) ? main["tests"] : null;
  if (tests && Array.isArray(tests["failures"])) {
    for (const f of tests["failures"]) {
      if (!isJsonObject(f)) continue;
      const cl = isJsonObject(f["culprit_landing"])
        ? f["culprit_landing"]
        : null;
      if (
        f["state"] === "flaky" ||
        (cl !== null && cl["fixer"] !== null && cl["fixer"] !== undefined)
      ) {
        continue;
      }
      const block = typeof f["block"] === "string" ? f["block"] : "?";
      const culpritCommit = cl && typeof cl["commit"] === "string"
        ? cl["commit"]
        : null;
      const external = cl !== null && cl["external"] === true;
      const what = culpritCommit !== null
        ? external
          ? `坏在非落地提交 ${shortId(culpritCommit)}`
          : `坏在 ${shortId(culpritCommit)}，那个改动已经没人在做`
        : "还没找到是哪次落地";
      out.push(
        decision(
          "tests_failing",
          `主干的测试 ${block} 坏了，${what}`,
          `连续 ${formatJsonVal(f["subsequent_failures"])} 次没修好`,
          fieldOrNull(f, "updated_at"),
          [
            option(
              "派一个人修",
              "在一个目录里修好后落地，测试过了报警自己消失",
            ),
            option(
              "撤回那次落地（aigit revert）",
              "主干加一个撤回提交，各工作目录照常跟随主干",
            ),
            option("先不管", "后面的落地照常进主干，测试一直是坏的"),
          ],
        ),
      );
    }
  }

  for (const c of ctx.open) {
    if (!isJsonObject(c)) continue;
    const dir = isJsonObject(c["dir"]) ? c["dir"] : null;
    if (!dir || dir["gone"] !== true) continue;
    const id = typeof c["id"] === "string" ? c["id"] : "";
    const label = typeof c["title"] === "string" ? c["title"] : shortId(id);
    const latest = isJsonObject(c["latest"]) ? c["latest"] : null;
    out.push(
      decision(
        "dir_gone",
        `改动 ${label} 的目录没了`,
        fieldOrNull(dir, "path"),
        latest ? fieldOrNull(latest, "created") : null,
        [
          option("关掉（aigit close）", "不再和别人算冲突，记过的版本还在"),
          option("落地它最新的一版", "在一个目录里取回这一版再 aigit land"),
          option("先留着", "它照样和别的改动算冲突"),
        ],
      ),
    );
  }

  return out;
}

function formatJsonVal(v: JsonValue | undefined): string {
  if (v === undefined || v === null) return "null";
  if (typeof v === "string") return v;
  return JSON.stringify(v);
}
