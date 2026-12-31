// 对 `aigit-multi-kit/samples/cases.json` 与 `aigit-max-kit/samples/cases.json` 的共用样例核对，
// 以及 RefWatch、监听地址解析和 Git blob 散列的单元测试。

import assert from "node:assert/strict";
import path from "node:path";
import { KitError } from "@aigit/web-kit/kit/error.ts";
import { parseCli, summary } from "./main.ts";
import {
  concatBytes,
  decodePartBytes,
  gitBlobOidAsync,
  parseManifestBytesAsync,
} from "./manifest.ts";
import {
  parseMessageStateBytes,
  readMessageDirectory,
  validateMessageState,
} from "./message.ts";
import { parseMachineRef, remoteMainRef } from "./refs.ts";
import { isLoopbackAddr, parseListenAddr } from "./server.ts";
import { RefWatch } from "./watch.ts";

const HERE = path.dirname(new URL(import.meta.url).pathname);
const MULTI_CASES = JSON.parse(
  Deno.readTextFileSync(
    path.resolve(HERE, "../../aigit-multi-kit/samples/cases.json"),
  ),
);
const MAX_CASES = JSON.parse(
  Deno.readTextFileSync(
    path.resolve(HERE, "../../aigit-max/aigit-max-kit/samples/cases.json"),
  ),
);
const encoder = new TextEncoder();
const decoder = new TextDecoder();

Deno.test("multi samples: refs match cases.json", () => {
  for (const [branch, expected] of MULTI_CASES.refs.remote_main) {
    assert.equal(remoteMainRef(branch), expected);
  }
  for (const [refname, expected] of MULTI_CASES.refs.parse_machine) {
    assert.equal(parseMachineRef(refname), expected);
  }
});

Deno.test("multi samples: aigit-part decoding matches cases.json", () => {
  for (const c of MULTI_CASES.parts.valid) {
    const chunks = (c.commits as string[]).map((raw) =>
      decodePartBytes(encoder.encode(raw))
    );
    assert.equal(decoder.decode(concatBytes(chunks)), c.expected, c.about);
  }
  for (const c of MULTI_CASES.parts.invalid) {
    assert.throws(
      () => decodePartBytes(encoder.encode(c.commit)),
      KitError,
      c.about,
    );
  }
});

Deno.test("multi samples: manifests match cases.json", async () => {
  for (const c of MULTI_CASES.manifests.active) {
    const bytes = encoder.encode(JSON.stringify(c.json));
    const parsed = await parseManifestBytesAsync(bytes, () => {
      assert.ok(c.versions_offer !== null, c.about);
      return Promise.resolve(encoder.encode(JSON.stringify(c.versions_offer)));
    });
    assert.equal(parsed.kind, "active", c.about);
    const m = parsed.manifest;
    const changeLatest: Record<string, string | null> = {};
    for (const [k, v] of Object.entries(m.changes)) {
      changeLatest[k] = v.latest;
    }
    assert.deepEqual(
      {
        machine: m.machine,
        name: m.name,
        site: m.site,
        written: m.written,
        seq: m.seq,
        branch: m.branch,
        main: m.main,
        drafts_paused: m.drafts_paused,
        facts: Object.keys(m.facts),
        change_latest: changeLatest,
      },
      c.expected,
      c.about,
    );
  }

  for (const c of MULTI_CASES.manifests.forgotten) {
    const bytes = encoder.encode(JSON.stringify(c.json));
    const parsed = await parseManifestBytesAsync(bytes, () => {
      throw new Error("should not read parts for forgotten manifest");
    });
    assert.equal(parsed.kind, "forgotten", c.about);
    const f = parsed.manifest;
    assert.deepEqual(
      { machine: f.machine, name: f.name, written: f.written, seq: f.seq },
      c.expected,
      c.about,
    );
  }

  for (const c of MULTI_CASES.manifests.unsupported) {
    const bytes = encoder.encode(JSON.stringify(c.json));
    const parsed = await parseManifestBytesAsync(bytes, () => {
      throw new Error("should not read parts for unsupported manifest");
    });
    assert.equal(parsed.kind, "unsupported_format", c.about);
    assert.deepEqual(
      {
        format: parsed.format,
        machine: parsed.machine,
        written: parsed.written,
        seq: parsed.seq,
      },
      c.expected,
      c.about,
    );
  }

  for (const c of MULTI_CASES.manifests.invalid) {
    const bytes = encoder.encode(c.raw);
    const offerRaw: string | undefined = c.versions_offer_raw;
    await assert.rejects(
      () =>
        parseManifestBytesAsync(
          bytes,
          () => Promise.resolve(encoder.encode(offerRaw ?? "")),
        ),
      KitError,
      c.about,
    );
  }
});

Deno.test("max samples: message state and directory match cases.json", () => {
  for (const c of MAX_CASES.valid) {
    const bytes = encoder.encode(JSON.stringify(c.state));
    const state = parseMessageStateBytes(bytes);
    assert.equal(validateMessageState(state), null, c.about);
    const dir = readMessageDirectory(state);
    assert.deepEqual(
      {
        sessions: dir.sessions,
        turns: dir.turns,
        errors: dir.errors,
      },
      c.expected,
      c.about,
    );
  }

  for (const c of MAX_CASES.invalid_parse) {
    assert.throws(
      () => parseMessageStateBytes(encoder.encode(c.raw)),
      KitError,
      c.about,
    );
  }

  for (const c of MAX_CASES.invalid_validate) {
    const state = parseMessageStateBytes(
      encoder.encode(JSON.stringify(c.state)),
    );
    assert.notEqual(validateMessageState(state), null, c.about);
  }
});

Deno.test("gitBlobOidAsync matches standard git blob hashes", async () => {
  // git hash-object -t blob /dev/null -> e69de29bb2d1d6434b8b29ae775ad8c2e48c5391
  assert.equal(
    await gitBlobOidAsync(new Uint8Array(0), false),
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
  );
  // printf 'hello\n' | git hash-object --stdin -> ce013625030ba8dba906f756967f9e9ca394464a
  assert.equal(
    await gitBlobOidAsync(encoder.encode("hello\n"), false),
    "ce013625030ba8dba906f756967f9e9ca394464a",
  );
});

Deno.test("parseListenAddr and isLoopbackAddr enforce loopback addresses", () => {
  const loopbacks = [
    "127.0.0.1:7172",
    "127.0.0.1:0",
    "127.1.2.3:8080",
    "[::1]:7172",
    "[0:0:0:0:0:0:0:1]:0",
  ];
  for (const s of loopbacks) {
    const a = parseListenAddr(s);
    assert.ok(a !== null, s);
    assert.equal(isLoopbackAddr(a), true, s);
  }
  const nonLoopbacks = [
    "0.0.0.0:0",
    "192.168.1.1:7172",
    "[::]:7172",
    "[fe80::1]:7172",
  ];
  for (const s of nonLoopbacks) {
    const a = parseListenAddr(s);
    assert.ok(a !== null, s);
    assert.equal(isLoopbackAddr(a), false, s);
  }
  for (
    const bad of [
      "localhost:7172",
      "127.0.0.1",
      "999.0.0.1:80",
      "127.0.0.1:99999",
      "[::1]",
    ]
  ) {
    assert.equal(parseListenAddr(bad), null, bad);
  }
});

Deno.test("RefWatch detects ref directory and packed-refs updates", () => {
  const dir = Deno.makeTempDirSync();
  try {
    Deno.mkdirSync(path.join(dir, "refs/heads"), { recursive: true });
    const watch = new RefWatch(dir, ["refs/heads/"]);
    assert.equal(watch.changed(), false);
    Deno.writeTextFileSync(path.join(dir, "packed-refs"), "# pack\n");
    assert.equal(watch.changed(), true);
    assert.equal(watch.changed(), false);
    Deno.mkdirSync(path.join(dir, "refs/heads/team"), { recursive: true });
    assert.equal(watch.changed(), true);
    watch.addParents(dir, ["refs/heads/team/main"]);
    assert.equal(watch.changed(), false);
    Deno.writeTextFileSync(path.join(dir, "refs/heads/team/main"), "abc\n");
    assert.equal(watch.changed(), true);
  } finally {
    Deno.removeSync(dir, { recursive: true });
  }
});

Deno.test("CLI parsing and summary formatting", () => {
  const serve = parseCli([
    "serve",
    "/srv/demo.git",
    "--listen",
    "127.0.0.1:0",
    "--json",
  ]);
  assert.equal(serve.json, true);
  assert.equal(serve.cmd?.kind, "serve");
  if (serve.cmd?.kind === "serve") {
    assert.equal(serve.cmd.repository, "/srv/demo.git");
    assert.equal(serve.cmd.listen.port, 0);
  }
  const work = parseCli(["-C", "/tmp", "work", "demo.git"]);
  assert.equal(work.dir, "/tmp");
  assert.equal(work.cmd?.kind, "work");
  assert.equal(
    summary({ machines: [], sessions: [], errors: [] }),
    "还没有工作记录",
  );
});
