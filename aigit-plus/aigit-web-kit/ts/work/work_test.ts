// 对应 aigit-web-kit/src/work/{mod,log,build/tests,tasks}.rs 的单元测试。

import assert from "node:assert/strict";
import type { JsonObject, JsonValue } from "../kit/error.ts";
import { Git } from "../kit/git.ts";
import {
  buildWork,
  type Change,
  Changes,
  Commits,
  distanceKey,
  makeChange,
  measureAsync,
  type WorkInput,
} from "./mod.ts";

class Case {
  localMachine: string | null = "me";
  changes: Changes;
  machines: JsonValue[] = [];
  turns: JsonValue | null = [];
  reported: JsonValue | null = null;
  cards: JsonValue[] = [];

  constructor(entries: Array<[string, Change]>) {
    this.changes = new Changes();
    for (const [k, v] of entries) this.changes.all.set(k, v);
  }

  view(): JsonObject {
    const input: WorkInput = {
      now: 1000,
      since: 0,
      localMachine: this.localMachine,
      repo: null,
      decisions: [],
      machines: this.machines,
      machineNames: new Map(),
      shared: null,
      turns: this.turns,
      reported: this.reported,
      cards: this.cards,
      titles: [
        { agent: "codex", session: "s1", title: "会话标题", dir: "/w" },
      ],
      changes: this.changes,
      commits: new Commits(),
      unshared: ["m2"],
      distance: new Map(),
      errors: [],
    };
    return buildWork(input);
  }
}

function turn(start: number, end: number | null): JsonObject {
  return {
    agent: "codex",
    session: "s1",
    dir: "/w/a",
    start,
    end,
    state: "done",
    text: "字".repeat(500),
    reply: null,
    last_seen: end,
  };
}

function landed(
  change: string,
  made: number,
  time: number,
  commit: string,
  agent: string | null,
): [string, Change] {
  const c = makeChange(made);
  c.title = change;
  c.machine = "me";
  c.agent = agent;
  c.last = time;
  c.open = false;
  c.versions.set("v", made);
  c.landings.push({ commit, time, made, agent });
  return [change, c];
}

Deno.test("two machines at the same commit keep the cached distance", async () => {
  const git = new Git("", "");
  const machines: JsonValue[] = [{ main: "local" }, { main: "local" }];
  const key = distanceKey("local", "shared");
  const dist = { ahead: 1, behind: 2 };
  const known = new Map<string, JsonValue>([[key, dist]]);
  await measureAsync(git, machines, "shared", known);
  assert.deepEqual(known.get(key), dist);
});

Deno.test("the same landing from events and cards needs only one read", () => {
  const commits = new Commits();
  commits.setForTest("known", { subject: "已存" });
  commits.setForTest("expired", { subject: "旧记录" });
  assert.deepEqual(commits.missing(["known", "new", "known", "new"]), ["new"]);
  assert.deepEqual((commits.get("known") as JsonObject)["subject"], "已存");
  assert.equal(commits.get("expired"), null);
});

Deno.test("commit records split subject and files", () => {
  const commits = new Commits();
  commits.parse("\x1eaa\x1f标题\x1f\0\na b.rs\0中文.md\0\x1ebb\x1f空\x1f\0");
  assert.deepEqual((commits.get("aa") as JsonObject)["files"], [
    "a b.rs",
    "中文.md",
  ]);
  assert.equal((commits.get("bb") as JsonObject)["files_total"], 0);
  assert.equal(commits.get("cc"), null);
});

Deno.test("a landing belongs to the request that made the version", () => {
  const c = new Case([
    landed("c1", 150, 320, "m1", "codex/s1"),
    landed("c2", 160, 310, "m0", "codex/s1"),
  ]);
  c.turns = [turn(300, 400), turn(100, 200)];
  const v = c.view();
  const s = (v["sessions"] as JsonObject[])[0]!;
  assert.equal(s["title"], "会话标题");
  const turns = s["turns"] as JsonObject[];
  assert.equal(turns[0]!["start"], 100);
  const landings = turns[0]!["landings"] as JsonObject[];
  assert.equal(landings[0]!["commit"], "m0");
  assert.equal(landings[1]!["commit"], "m1");
  assert.equal(landings[1]!["shared"], true);
  assert.deepEqual(turns[1]!["landings"], []);
  assert.deepEqual(s["changes"], []);
  assert.equal(Array.from(turns[0]!["text"] as string).length, 400);
});

Deno.test("work without a known request is listed on its own", () => {
  const c = new Case([
    landed("c1", 50, 60, "m2", "codex/s1"),
    landed("c2", 500, 510, "m3", null),
  ]);
  c.turns = [turn(100, 200)];
  const v = c.view();
  const sessions = v["sessions"] as JsonObject[];
  const find = (session: string) =>
    sessions.find((s) => s["session"] === session)!;
  const known = (find("s1")["changes"] as JsonObject[])[0]!;
  assert.equal(known["change"], "c1");
  assert.equal(known["turn"], null);
  assert.equal((known["landings"] as JsonObject[])[0]!["shared"], false);
  const unknown = find("");
  assert.equal(unknown["agent"], "");
  assert.equal((unknown["changes"] as JsonObject[])[0]!["change"], "c2");
});

Deno.test("an open conflict points back at its request", () => {
  const ch = makeChange(110);
  ch.title = "t";
  ch.machine = "me";
  ch.agent = "codex/s1";
  ch.last = 120;
  ch.open = true;
  ch.conflict = ["a"];
  ch.conflicts = 1;
  ch.versions.set("v", 120);
  const c = new Case([["c", ch]]);
  c.turns = [turn(100, 200), turn(300, null)];
  const out =
    ((c.view()["sessions"] as JsonObject[])[0]!["changes"] as JsonObject[])[0]!;
  assert.equal(out["turn"], 100);
  assert.equal(out["end"], 120);
  assert.equal(out["open"], true);
  assert.deepEqual(out["conflict"], ["a"]);
});

Deno.test("other machines say whether they report requests", () => {
  const c = new Case([]);
  const row = (id: string, gone: boolean): JsonObject => ({
    machine: id,
    name: id,
    site: "x",
    written: 9,
    main: null,
    forgotten: gone,
  });
  c.machines = [
    row("old", false),
    row("new", false),
    row("me", false),
    row("gone", true),
  ];
  const reportedTurn: JsonObject = {
    agent: "codex",
    session: "r",
    start: 5,
    end: 6,
    state: "done",
  };
  c.reported = [
    { machine: "me", local: true, turns: [reportedTurn], sessions: [] },
    { machine: "old", local: false, turns: null, sessions_at: 7, sessions: [] },
    {
      machine: "new",
      local: false,
      turns: [reportedTurn],
      sessions_at: 8,
      sessions: [{ agent: "codex", session: "r", dir: "/r", title: "远处" }],
    },
  ];
  const v = c.view();
  const machines = v["machines"] as JsonObject[];
  assert.deepEqual(
    machines.map((m) => [m["machine"], m["turns"] === true]),
    [["me", true], ["old", false], ["new", true]],
  );
  const sessions = v["sessions"] as JsonObject[];
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0]!["title"], "远处");
  assert.equal(sessions[0]!["dir"], "/r");
  assert.equal((sessions[0]!["turns"] as JsonObject[])[0]!["text"], null);
});

Deno.test("without the agent plugin the page is told nothing is recorded", () => {
  const c = new Case([]);
  c.turns = null;
  const v = c.view();
  assert.equal(v["recording"], false);
  assert.equal((v["machines"] as JsonObject[])[0]!["local"], true);
});

Deno.test("without a local machine all reports are remote", () => {
  const c = new Case([]);
  c.localMachine = null;
  c.turns = null;
  c.machines = [{ machine: "one", self: true }, { machine: "two" }];
  c.reported = [
    { machine: "one", local: true, turns: [turn(10, 20)] },
    { machine: "two", turns: [turn(30, 40)] },
  ];
  const v = c.view();
  const machines = v["machines"] as JsonObject[];
  assert.equal(machines.length, 2);
  assert.ok(machines.every((m) => m["local"] === false && m["turns"] === true));
  const sessions = v["sessions"] as JsonObject[];
  assert.equal(sessions[0]!["machine"], "one");
  assert.equal(sessions[1]!["machine"], "two");
});

Deno.test("cards follow machine session or unique directory", () => {
  const c = new Case([]);
  c.turns = [turn(10, null)];
  c.reported = [{ machine: "peer", turns: [turn(10, null)] }];
  c.cards = [
    { id: "later", agent: "codex/s1", start: 20, auto: false },
    { id: "earlier", agent: null, dir: "/w/a", start: 10, auto: false },
    { id: "other", machine: "peer", agent: "codex/s1", start: 11, auto: false },
    { id: "auto", agent: "codex/s1", start: 30, auto: true },
    { id: "missing", machine: "unknown", dir: "/w/a", start: 1, auto: false },
  ];
  const sessions = c.view()["sessions"] as JsonObject[];
  assert.equal(sessions.length, 2);
  const s0Cards = sessions[0]!["cards"] as JsonObject[];
  assert.equal(s0Cards.length, 2);
  assert.equal(s0Cards[0]!["id"], "earlier");
  assert.equal(s0Cards[1]!["id"], "later");
  assert.equal((sessions[1]!["cards"] as JsonObject[])[0]!["id"], "other");
});

Deno.test("tasks include cards and waiting and exclude pure qa turns", () => {
  const c = new Case([
    landed("c1", 150, 180, "m1", "codex/s1"),
    landed("c2", 520, 530, "m2", "codex/orphan"),
  ]);
  c.turns = [
    turn(100, 200),
    {
      agent: "codex",
      session: "qa",
      dir: "/w/qa",
      start: 300,
      end: 350,
      state: "done",
      text: "只问个问题",
      reply: "纯回答",
      last_seen: 350,
    },
  ];
  c.cards = [
    {
      id: "card1",
      auto: false,
      state: "closed",
      reason: "done",
      agent: "codex/s1",
      dir: "/w/a",
      goal: "修模块 A",
      start: 90,
      end: 210,
      last: 210,
      files: ["src/a/"],
      actual: ["src/a/lib.rs"],
      actual_total: 1,
      landed: ["m1"],
      pending: [],
    },
    {
      id: "cardq",
      auto: false,
      state: "waiting",
      agent: null,
      dir: "",
      goal: "排队任务",
      start: 400,
      published: 400,
      last: 400,
      to: "codex",
      files: ["docs/"],
      actual: [],
      actual_total: 0,
      landed: [],
      pending: [],
    },
    {
      id: "cardauto",
      auto: true,
      state: "active",
      agent: "codex/s2",
      dir: "/w/b",
      goal: "自动建卡",
      start: 450,
      last: 460,
      files: ["src/b.rs"],
      actual: ["src/b.rs"],
      actual_total: 1,
      landed: [],
      pending: [],
    },
  ];
  const tasks = c.view()["tasks"] as JsonObject[];
  assert.deepEqual(
    tasks.map((t) => t["id"]),
    ["cardauto", "cardq", "chg-c2", "card1"],
  );
  const c1 = tasks.find((t) => t["id"] === "card1")!;
  assert.equal((c1["turns"] as JsonValue[]).length, 1);
  assert.equal((c1["landings"] as JsonObject[])[0]!["commit"], "m1");
  assert.deepEqual(c1["actual"], ["src/a/lib.rs"]);
  assert.deepEqual(c1["files"], ["src/a/"]);
  assert.equal(c1["state"], "closed");
  assert.equal(c1["reason"], "done");
  const cq = tasks.find((t) => t["id"] === "cardq")!;
  assert.equal(cq["state"], "waiting");
  assert.equal(cq["agent"], "codex");
});

Deno.test("card wait is preserved in work tasks", () => {
  const out = buildWork({
    now: 1000,
    since: 0,
    repo: "demo",
    decisions: [],
    errors: [],
    localMachine: "m1",
    turns: null,
    titles: null,
    cards: [
      {
        id: "c81f03aa",
        auto: false,
        goal: "等额度续做",
        state: "waiting",
        reason: null,
        to: "codex",
        model: "m1",
        effort: "high",
        start: 900,
        last: 950,
        wait: { reason: "quota", check_at: 1600, since: 950 },
      },
    ],
    reported: null,
    machines: [],
    machineNames: new Map(),
    shared: null,
    changes: new Changes(),
    commits: new Commits(),
    unshared: null,
    distance: new Map(),
  });
  const task = (out["tasks"] as JsonObject[])[0]!;
  const wait = task["wait"] as JsonObject;
  assert.equal(wait["reason"], "quota");
  assert.equal(wait["check_at"], 1600);
  assert.equal(wait["since"], 950);
});
