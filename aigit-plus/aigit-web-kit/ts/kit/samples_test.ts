// 与 aigit-plugin-kit/samples/cases.json 及严格解码/笔记/锁的核对测试。

import assert from "node:assert/strict";
import path from "node:path";
import {
  asObject,
  optString,
  parseJson,
  reqArray,
  reqBool,
  reqInt,
  reqString,
  reqStringArray,
} from "./decode.ts";
import { Fnv1a64, fnv1a64, isOid, KitError, utcTime } from "./error.ts";
import { trailers } from "./git.ts";
import {
  foldLogRows,
  type LogRow,
  parseLoggedArgs,
  tidyLogText,
} from "./log.ts";
import { latestParagraphs, parseTestsNote } from "./notes.ts";
import { settingsAnswer } from "./aigit.ts";
import { formatVersionText, parseVersionArgs } from "./version.ts";
import { probeLockBusy, tryLockExclusive } from "./lock.ts";

const CASES_PATH = path.resolve(
  path.dirname(new URL(import.meta.url).pathname),
  "../../../aigit-plugin-kit/samples/cases.json",
);
const CASES = JSON.parse(Deno.readTextFileSync(CASES_PATH));
const OPS_PATH = path.resolve(
  path.dirname(new URL(import.meta.url).pathname),
  "../../../aigit-plugin-kit/samples/operations.json",
);
const OPS = JSON.parse(Deno.readTextFileSync(OPS_PATH));

Deno.test("samples: version text matches cases.json", () => {
  for (const c of CASES.version) {
    assert.equal(
      formatVersionText({
        name: c.name,
        version: c.version,
        commit: c.commit,
        dirty: c.dirty,
      }),
      c.text,
    );
  }
});

Deno.test("samples: asks_version matches cases.json", () => {
  for (const c of CASES.asks_version) {
    assert.equal(parseVersionArgs(c.args), c.json);
  }
});

Deno.test("samples: KitError json matches cases.json", () => {
  const err = new KitError(CASES.error.code, CASES.error.message);
  assert.deepEqual(err.toJson(), CASES.error.json);
});

Deno.test("samples: utc_time matches cases.json", () => {
  for (const [secs, expected] of CASES.utc_time) {
    assert.equal(utcTime(secs), expected);
  }
});

Deno.test("samples: oid validation matches cases.json", () => {
  for (const [text, expected] of CASES.oid) {
    assert.equal(isOid(text), expected);
  }
});

Deno.test("samples: tidyLogText matches cases.json", () => {
  for (const [raw, expected] of CASES.tidy) {
    assert.equal(tidyLogText(raw), expected);
  }
});

Deno.test("samples: parseLoggedArgs matches cases.json", () => {
  for (const c of CASES.logged_args) {
    assert.deepEqual(parseLoggedArgs(c.args), { cmd: c.cmd, dir: c.dir });
  }
});

Deno.test("samples: foldLogRows matches cases.json", () => {
  const baseRow = (text: string, timeMs: number): LogRow => ({
    time_ms: timeMs,
    level: "error",
    program: "aigit-x",
    text,
    pid: 1,
    ran_ms: 0,
  });
  for (const c of CASES.fold) {
    const repeats: LogRow[] = c.repeats.map(
      (r: { text: string; last_ms: number; count?: number }) => ({
        ...baseRow(r.text, 0),
        last_ms: r.last_ms,
        ...(r.count !== undefined ? { count: r.count } : {}),
      }),
    );
    const written = foldLogRows(repeats, baseRow("新", 1_000_000));
    assert.equal(repeats.length, c.count, c.about);
    assert.deepEqual(
      written.map((r) => r.text),
      c.written,
      c.about,
    );
  }
});

Deno.test("samples: settingsAnswer matches cases.json", () => {
  const got = settingsAnswer([
    {
      key: "aigit-multi.fact.x",
      scope: "repo",
      type: "switch",
      default: "true",
      min: 0,
      on: "v1:both",
      off: "off",
      group: "共享",
      title: "开关",
    },
    {
      key: "aigit-multi.factRefresh.x",
      scope: "repo",
      type: "number",
      default: "60",
      min: 0,
      group: "共享",
      title: "间隔",
    },
  ]);
  assert.deepEqual(got, CASES.settings);
});

Deno.test("decode: strict JSON helpers reject missing or wrong-typed fields", () => {
  const obj = asObject(
    parseJson('{"a": "ok", "b": 42, "c": true, "d": ["x"], "e": null}', "test"),
    "test",
  );
  assert.equal(reqString(obj, "a", "test"), "ok");
  assert.equal(reqInt(obj, "b", "test"), 42);
  assert.equal(reqBool(obj, "c", "test"), true);
  assert.deepEqual(reqStringArray(obj, "d", "test"), ["x"]);
  assert.equal(optString(obj, "e", "test"), null);
  assert.equal(optString(obj, "missing", "test"), null);

  assert.throws(() => reqString(obj, "missing", "test"), KitError);
  assert.throws(() => reqString(obj, "b", "test"), KitError);
  assert.throws(() => reqInt(obj, "a", "test"), KitError);
  assert.throws(() => reqBool(obj, "a", "test"), KitError);
  assert.throws(() => reqArray(obj, "a", "test"), KitError);
  assert.throws(() => parseJson("{bad", "test"), KitError);
});

Deno.test("notes: latestParagraphs and parseTestsNote", () => {
  const note = [
    "tests: fail",
    "- culprit: 1234567",
    "",
    "other: hi",
    "",
    "tests: fail",
    "tests-culprit: ABCDEF0123",
    "culprit=deadbeef",
  ].join("\n");
  const paras = latestParagraphs(note);
  assert.equal(paras.length, 2);
  assert.equal(paras[0]?.source, "other");
  assert.equal(paras[1]?.source, "tests");
  const parsed = parseTestsNote(note);
  assert.deepEqual(parsed, {
    outcome: "fail",
    culprits: ["abcdef0123", "deadbeef"],
  });
});

Deno.test("lock: exclusive lock blocks concurrent lock and releases cleanly", () => {
  const dir = Deno.makeTempDirSync();
  try {
    const p = path.join(dir, "server.lock");
    const lock = tryLockExclusive(p);
    assert.ok(lock !== null);
    assert.equal(tryLockExclusive(p), null);
    assert.equal(probeLockBusy(p), true);
    lock.release();
    assert.equal(probeLockBusy(p), false);
    const again = tryLockExclusive(p);
    assert.ok(again !== null);
    again.release();
  } finally {
    Deno.removeSync(dir, { recursive: true });
  }
});

Deno.test("fnv1a64: 32-bit fast implementation matches BigInt reference", () => {
  const ref = (bytes: Uint8Array): bigint => {
    let h = 0xcbf29ce484222325n;
    for (const b of bytes) {
      h ^= BigInt(b);
      h = (h * 0x0100000001b3n) & 0xffffffffffffffffn;
    }
    return h;
  };
  const enc = new TextEncoder();
  const samples = [
    new Uint8Array(0),
    enc.encode("a"),
    enc.encode("foobar"),
    enc.encode("aigit-web 64-bit FNV-1a fast path test 0123456789"),
    new Uint8Array(256).map((_, i) => i),
  ];
  for (const s of samples) {
    assert.equal(fnv1a64(s), ref(s));
  }
  const streamed = new Fnv1a64()
    .update(samples[3]!.subarray(0, 10))
    .update(samples[3]!.subarray(10))
    .finish();
  assert.equal(streamed, ref(samples[3]!));
});

Deno.test("samples: hashes and trailers match operations.json", () => {
  const enc = new TextEncoder();
  for (const [text, expected] of OPS.hashes as Array<[string, string]>) {
    assert.equal(
      fnv1a64(enc.encode(text)).toString(16).padStart(16, "0"),
      expected,
    );
  }
  for (const [msg, expected] of OPS.trailers as Array<[string, string[]]>) {
    assert.deepEqual(trailers(msg, "Aigit-Change"), expected);
  }
});
