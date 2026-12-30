// 对应 act.rs、fetch.rs、fetch/plugins.rs 与 work/log.rs 的单元测试。

import assert from "node:assert/strict";
import type { JsonObject, JsonValue } from "@aigit/web-kit/kit/error.ts";
import { entryOf, settle } from "./act.ts";
import { MAX_CULPRITS, pruneCulprits } from "./fetch.ts";
import { pluginHasLiveState } from "./fetch/plugins.ts";
import { WorkLog } from "./work/log.ts";

Deno.test("the outcome of a queued request is said as the kernel says it", () => {
  const base = (): JsonObject => ({
    ok: false,
    error: null,
    message: null,
    pending: false,
  });
  let [, out] = settle(base(), { entry: 3, state: "landed" });
  assert.equal(out["ok"], true);

  [, out] = settle(base(), {
    entry: 3,
    state: "rejected",
    reason: "hook",
    detail: { message: "测试没过" },
  });
  assert.equal(out["ok"], false);
  assert.equal(out["error"], "rejected");
  assert.ok((out["message"] as string).startsWith("被拒："));
  assert.ok((out["message"] as string).includes("测试没过"));
  assert.ok(!(out["message"] as string).includes("aigit.pluginPath"));

  [, out] = settle(base(), {
    entry: 3,
    state: "rejected",
    reason: "hook",
    detail: {
      message:
        "aigit-gate：没有找到程序 aigit-gate；若它不在 PATH 里，可把所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>（配置 aigit.preLand 里登记了 gate）",
    },
  });
  const msg2 = out["message"] as string;
  assert.equal(msg2.split("git config --add aigit.pluginPath").length - 1, 1);

  [, out] = settle(base(), {
    entry: 3,
    state: "waiting",
    detail: { message: "等人工确认" },
  });
  assert.equal(out["ok"], true);
  assert.equal(out["message"], "hook 说还要等：等人工确认");

  [, out] = settle(base(), { entry: 3, state: "queued" });
  assert.equal(out["ok"], true);
  assert.equal(out["pending"], true);

  assert.equal(
    (entryOf({ entry: { entry: 4, state: "queued" } }) as JsonObject)["entry"],
    4,
  );
  assert.equal(
    (entryOf({ entry: 5, state: "queued" }) as JsonObject)["entry"],
    5,
  );
});

Deno.test("culprits cache is pruned above limit", () => {
  const cache = new Map<string, JsonObject>();
  for (let i = 0; i < MAX_CULPRITS + 20; i++) {
    const id = i.toString(16).padStart(8, "0");
    cache.set(id, { commit: id });
  }
  const active = new Map<string, JsonObject>([
    ["00000001", { commit: "00000001" }],
  ]);
  pruneCulprits(cache, active);
  assert.equal(cache.size, 1);
  assert.ok(cache.has("00000001"));
});

Deno.test("installed false with live alarms or held is not treated as missing", () => {
  assert.equal(
    pluginHasLiveState({ ok: true, installed: false, alarms: [], held: [] }),
    false,
  );
  assert.equal(
    pluginHasLiveState({
      ok: true,
      installed: false,
      alarms: [{ kind: "failing", text: "x", since: 1 }],
      held: [],
    }),
    true,
  );
  assert.equal(
    pluginHasLiveState({
      ok: true,
      installed: false,
      alarms: [],
      held: [{ key: "k", dir: "/w", reason: "no_agent", since: 1 }],
    }),
    true,
  );
});

Deno.test("a change keeps who made each landed version and when", () => {
  const log = new WorkLog();
  const ev = (kind: string, time: number, data: JsonValue): JsonObject => ({
    change: "c1",
    kind,
    time,
    data,
  });
  log.apply(ev("opened", 10, { title: "甲" }));
  log.apply(
    ev("version", 11, {
      version: "v1",
      who: { agent: "codex/s1", machine_id: "m1" },
    }),
  );
  log.apply(ev("conflict_found", 50, { with: null, paths: ["a"] }));
  let c = log.changes.all.get("c1")!;
  assert.equal(c.last, 11);
  assert.deepEqual(c.conflict, ["a"]);

  log.apply(ev("conflict_cleared", 60, { with: null }));
  log.apply(
    ev("landed", 70, { version: "v1", main: "m", who: { agent: null } }),
  );
  log.apply(ev("closed", 71, { reason: "landed" }));
  c = log.changes.all.get("c1")!;
  assert.equal(c.open, false);
  assert.equal(c.conflict, null);
  assert.equal(c.conflicts, 1);
  assert.equal(c.landings[0]!.made, 11);
  assert.equal(c.landings[0]!.time, 70);
  assert.equal(c.landings[0]!.agent, "codex/s1");

  log.changes.forgetBefore(72);
  assert.equal(log.changes.all.size, 0);
});
