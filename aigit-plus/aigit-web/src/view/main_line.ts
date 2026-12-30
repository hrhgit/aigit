// 主干：排队的请求、最近的落地和结果、测试好没好、坏了是哪次落地、谁在修。

import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import type { JsonObject, JsonValue } from "@aigit/web-kit/kit/error.ts";
import { parseTestsNote } from "@aigit/web-kit/kit/notes.ts";
import { type Ctx, whoText } from "./mod.ts";

export function buildMainLine(
  ctx: Ctx,
  queue: JsonValue | null,
  landings: JsonValue | null,
): JsonObject {
  let queueRows: JsonValue = null;
  if (queue !== null) {
    const entries = isJsonObject(queue) && Array.isArray(queue["entries"])
      ? queue["entries"]
      : [];
    queueRows = entries.map((e) => {
      if (!isJsonObject(e)) return null;
      const change = typeof e["change"] === "string" ? e["change"] : "";
      return {
        entry: fieldOrNull(e, "entry"),
        state: fieldOrNull(e, "state"),
        message: fieldOrNull(e, "message"),
        reason: fieldOrNull(e, "reason"),
        detail: fieldOrNull(e, "detail"),
        enqueued: fieldOrNull(e, "enqueued"),
        updated: fieldOrNull(e, "updated"),
        attempts: fieldOrNull(e, "attempts"),
        change: change.length === 0 ? null : ctx.brief(change),
      };
    });
  }

  let landingRows: JsonObject[] | null = null;
  if (landings !== null) {
    const rawList = Array.isArray(landings) ? landings : [];
    landingRows = [];
    for (const c of rawList) {
      if (!isJsonObject(c)) continue;
      const row = structuredClone(c);
      const author = typeof c["author"] === "string" ? c["author"] : "";
      const cWho = fieldOrNull(c, "who");
      if (cWho !== null) {
        row["who"] = structuredClone(cWho);
        row["who_text"] = whoText(cWho, author);
      } else if (typeof c["change"] === "string") {
        const [who, text] = ctx.who(c["change"]);
        row["who"] = who;
        row["who_text"] = text.length === 0 ? author : text;
      }
      row["tests"] = noteTests(fieldOrNull(c, "note"));
      landingRows.push(row);
    }
  }

  const commit = landingRows && landingRows[0]
    ? fieldOrNull(landingRows[0], "commit")
    : null;
  const tests = buildTests(ctx, landingRows);
  return {
    commit,
    queue: queueRows,
    landings: landingRows,
    tests,
  };
}

function noteTests(note: JsonValue): JsonValue {
  if (typeof note !== "string") return null;
  const parsed = parseTestsNote(note);
  return parsed ? parsed.outcome : null;
}

function buildTests(
  ctx: Ctx,
  landings: readonly JsonObject[] | null,
): JsonValue {
  const list = landings ?? [];
  const t = ctx.plugin("test");
  if (t) {
    const rawFailures = Array.isArray(t["failures"]) ? t["failures"] : [];
    const failures: JsonObject[] = [];
    for (const item of rawFailures) {
      if (!isJsonObject(item)) continue;
      const f = structuredClone(item);
      delete f["output_tail"];
      f["culprit_landing"] = buildCulprit(
        ctx,
        list,
        fieldOrNull(item, "culprit"),
      );
      failures.push(f);
    }
    const hasFailing = failures.some((f) => f["state"] !== "flaky");
    const hasFlaky = failures.some((f) => f["state"] === "flaky");
    const lastTested = fieldOrNull(t, "last_tested");
    const lastPassed = fieldOrNull(t, "last_passed");
    const state = hasFailing
      ? "fail"
      : hasFlaky
      ? "flaky"
      : lastTested !== null && lastTested === lastPassed
      ? "pass"
      : "unknown";
    const untestedObj = isJsonObject(t["untested"]) ? t["untested"] : null;
    return {
      source: "aigit-test",
      state,
      tested: lastTested,
      shared: fieldOrNull(t, "shared"),
      passed: lastPassed,
      running: fieldOrNull(t, "running"),
      untested: untestedObj ? fieldOrNull(untestedObj, "count") : null,
      failures,
      configured: fieldOrNull(t, "configured"),
    };
  }

  let notedIdx = -1;
  for (let i = 0; i < list.length; i++) {
    if (list[i]!["tests"] !== null && list[i]!["tests"] !== undefined) {
      notedIdx = i;
      break;
    }
  }
  if (notedIdx < 0) return null;
  const noted = list[notedIdx]!;
  const commit = fieldOrNull(noted, "commit");
  const testState = fieldOrNull(noted, "tests");
  return {
    source: "note",
    state: testState,
    tested: commit,
    passed: testState === "pass" ? commit : null,
    running: null,
    untested: notedIdx,
    failures: [],
    configured: null,
    note: fieldOrNull(noted, "note"),
  };
}

function buildCulprit(
  ctx: Ctx,
  landings: readonly JsonObject[],
  culprit: JsonValue,
): JsonValue {
  if (!isJsonObject(culprit)) return null;
  const commit = culprit["commit"];
  if (typeof commit !== "string") return null;
  const external = culprit["external"] === true;
  const landing = landings.find((c) => c["commit"] === commit) ??
    ctx.raw.culpritLandings.get(commit) ??
    null;
  const change = typeof culprit["change"] === "string"
    ? culprit["change"]
    : landing && typeof landing["change"] === "string"
    ? landing["change"]
    : null;
  if (change === null) {
    return { commit, change: null, external, fixer: null };
  }
  const brief = ctx.briefWithLanding(change, landing);
  const cDir = fieldOrNull(culprit, "dir");
  if (brief["dir"] === null && cDir !== null) {
    brief["dir"] = cDir;
  }
  const openObj = ctx.change(change);
  const open = openObj !== null && openObj["state"] === "open";
  const fixer = open ? ctx.brief(change) : null;
  return {
    commit,
    change: brief,
    subject: landing ? fieldOrNull(landing, "subject") : null,
    external,
    fixer,
  };
}
