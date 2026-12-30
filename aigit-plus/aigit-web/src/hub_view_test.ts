// 对应 hub/tests.rs 与 view/tests.rs 的单元测试。

import assert from "node:assert/strict";
import type { JsonObject, JsonValue } from "@aigit/web-kit/kit/error.ts";
import { Git } from "@aigit/web-kit/kit/git.ts";
import { emptyRaw, type Raw, Source } from "./fetch.ts";
import { Hub } from "./hub.ts";
import { buildView, whoText } from "./view/mod.ts";

const A = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const R = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";

function testHub(): Hub {
  const source = new Source("", new Git("", ""), 1000, 1);
  return Hub.createForTest(source, 0);
}

Deno.test("poke before stream register wakes runner", async () => {
  const hub = testHub();
  const waiter = hub.waitForRoundAsync();
  await new Promise((r) => setTimeout(r, 20));
  hub.poke();
  const client = hub.registerClient();
  assert.ok(client !== null);
  const woke = await waiter;
  client.release();
  hub.stop();
  assert.equal(woke, "full");
});

Deno.test("poke before last client leaves triggers background refresh", async () => {
  const hub = testHub();
  const client = hub.registerClient()!;
  hub.poke();
  client.release();
  const waiter = hub.waitForRoundAsync();
  assert.equal(hub.state(), "{}");
  const woke = await waiter;
  if (woke) hub.finishRound(woke);
  hub.stop();
  assert.equal(woke, "full");
});

function mkChange(
  id: string,
  machine: string,
  dirPath: string,
  gone: JsonValue,
  commit: string,
  versions: number,
  conflicts: JsonValue[],
): JsonObject {
  return {
    id,
    name: "aigit",
    title: `t-${id.slice(0, 1)}`,
    state: "open",
    dir: { machine, path: dirPath, gone },
    latest: { base: "base", commit, created: 100 },
    conflict_count: conflicts.length,
    conflicts,
    version_count: versions,
    landing_count: 0,
  };
}

function sampleRaw(): Raw {
  const raw = emptyRaw();
  raw.machine = "m-local";
  const conflict = (withId: string): JsonValue[] => [
    { with: withId, paths: ["f.txt"], since: 5 },
  ];
  raw.changes = {
    ok: true,
    value: {
      changes: [
        mkChange(A, "m-local", "/w/a", false, "va", 2, conflict(B)),
        mkChange(B, "m-local", "/w/b", false, "vb", 3, conflict(A)),
        mkChange(R, "m-far", "/far/r", null, "vr", 1, []),
      ],
    },
  };
  raw.dirs = {
    ok: true,
    value: {
      dirs: [
        { dir: "/w/a", branch: "aigit/a", change: A },
        { dir: "/w/b", branch: "aigit/b", change: B },
        { dir: "/w/c", branch: "aigit/c", change: null },
      ],
    },
  };
  raw.queue = { ok: true, value: { entries: [] } };
  raw.landings = {
    ok: true,
    value: [
      {
        commit: "m2",
        time: 9,
        author: "x",
        subject: "s2",
        change: A,
        version: "v",
        note: null,
      },
      {
        commit: "m1",
        time: 8,
        author: "x",
        subject: "s1",
        change: null,
        version: null,
        note: "tests: fail\n- all",
      },
    ],
  };
  raw.files.set("va", [["f.txt"], 1]);
  raw.plugins.set("crosscheck", { kind: "missing" });
  return raw;
}

Deno.test("view: dirs grouped by machine, conflicts deduped, missing plugins null", () => {
  const v = buildView(sampleRaw(), 1000);
  const machines = v["machines"] as JsonObject[];
  assert.equal(machines.length, 2);
  const local = machines.find((m) => m["local"] === true)!;
  const localDirs = local["dirs"] as JsonObject[];
  assert.equal(localDirs.length, 3);
  assert.deepEqual(localDirs[0]!["files"], ["f.txt"]);
  assert.equal(localDirs[0]!["versions"], 2);
  assert.equal(localDirs[2]!["change"], null);
  assert.equal((v["conflicts"] as JsonValue[]).length, 1);
  assert.equal(v["crosscheck"], null);
  const main = v["main"] as JsonObject;
  const tests = main["tests"] as JsonObject;
  assert.equal(tests["source"], "note");
  assert.equal(tests["state"], "fail");
  assert.equal(main["commit"], "m2");
  assert.deepEqual(v["errors"], []);
});

Deno.test("view: blocked history is not stuck and repo alarms survive dirs", () => {
  const raw = sampleRaw();
  const dirAlarm: JsonObject = {
    kind: "session_ended",
    text: "会话结束了",
    since: 50,
  };
  const dirSummary: JsonObject = { ...dirAlarm, dir: "/w/b" };
  const repoAlarm: JsonObject = {
    kind: "corrupt_state",
    text: "1 个状态文件损坏",
    since: 60,
  };
  const todoHeld: JsonObject = {
    dir: "/w/c",
    key: "k",
    todo: true,
    paths: [],
    text: "请修",
    reason: "waiting",
    since: 40,
  };
  raw.plugins.set("agent", {
    kind: "ok",
    value: {
      alarms: [dirSummary, repoAlarm],
      held: [todoHeld],
      dirs: [
        {
          dir: "/w/a",
          session: "s1",
          session_ended: null,
          last_hook: 990,
          idle: 980,
          blocked: 5,
          main_conflict: null,
          alarms: [],
          held: [],
        },
        {
          dir: "/w/b",
          session: "s2",
          session_ended: null,
          last_hook: 990,
          idle: null,
          blocked: 0,
          main_conflict: null,
          alarms: [dirAlarm],
          held: [],
        },
        {
          dir: "/w/c",
          session: "s3",
          session_ended: null,
          last_hook: 990,
          idle: 980,
          blocked: 0,
          main_conflict: null,
          alarms: [],
          held: [todoHeld],
        },
      ],
    },
  });
  const v = buildView(raw, 1000);
  const local = (v["machines"] as JsonObject[]).find((m) =>
    m["local"] === true
  )!;
  const dirs = local["dirs"] as JsonObject[];
  assert.equal(dirs[0]!["state"], "idle");
  assert.equal(dirs[1]!["state"], "stuck");
  assert.equal(dirs[2]!["state"], "stuck");

  const alarms = v["alarms"] as JsonObject[];
  assert.equal(alarms.length, 2);
  assert.ok(
    alarms.some((a) => a["kind"] === "session_ended" && a["dir"] === "/w/b"),
  );
  assert.ok(
    alarms.some((a) =>
      a["kind"] === "corrupt_state" && !Object.hasOwn(a, "dir")
    ),
  );
});

Deno.test("view: whoText follows three-part name", () => {
  assert.equal(
    whoText(
      { name: "alice", machine: "laptop", agent: "claude/5f3a9b" },
      "x",
    ),
    "alice@laptop/claude#5f3a",
  );
  assert.equal(
    whoText({ name: "alice", machine: "laptop", agent: null }, "x"),
    "alice@laptop",
  );
  assert.equal(whoText(null, "aigit"), "aigit");
});

Deno.test("view: crosscheck null other and closed landing fallback", () => {
  const raw = sampleRaw();
  const closedId = "cccccccccccccccccccccccccccccccc";
  raw.landings = {
    ok: true,
    value: [
      {
        commit: "m2",
        time: 9,
        author: "alice",
        subject: "closed landing",
        change: closedId,
        version: "vc",
        who: {
          name: "alice",
          email: "a@example.com",
          machine: "laptop",
          machine_id: "m1",
          agent: "claude/5f3a9b",
        },
        note: null,
      },
    ],
  };
  raw.plugins.set("crosscheck", {
    kind: "ok",
    value: {
      ok: true,
      installed: true,
      alarms: [],
      held: [],
      hits: [
        {
          kind: "unique",
          rule: "err",
          key: "E100",
          change: A,
          other: null,
          other_landed: true,
          at: { file: "f.txt", line: 1, text: "E100" },
          first_seen: 10,
          last_seen: 10,
          active: true,
          text: "和主干重号",
        },
        {
          kind: "name",
          rule: null,
          key: "foo",
          change: B,
          other: closedId,
          other_landed: true,
          other_landing: "m2",
          at: { file: "f.txt", line: 2, text: "foo()" },
          first_seen: 20,
          last_seen: 20,
          active: true,
          text: "foo 被删了",
        },
      ],
    },
  });
  const v = buildView(raw, 1000);
  const cc = v["crosscheck"] as JsonObject[];
  assert.equal(cc.length, 2);
  assert.equal(cc[0]!["b"], null);
  const b1 = cc[1]!["b"] as JsonObject;
  assert.equal(b1["change"], closedId);
  assert.equal(b1["title"], "closed landing");
  assert.equal(b1["who_text"], "alice@laptop/claude#5f3a");
});
