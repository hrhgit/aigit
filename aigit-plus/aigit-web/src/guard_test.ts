// 对应 guard.rs 的单元测试。

import assert from "node:assert/strict";
import type { HttpRequest } from "@aigit/web-kit/http.ts";
import { checkAction, checkToken, newToken } from "./guard.ts";

function makeReq(headers: Array<[string, string]>): HttpRequest {
  return {
    method: "POST",
    path: "/api/do",
    query: [],
    headers,
    body: new Uint8Array(0),
  };
}

const GOOD: Array<[string, string]> = [
  ["Host", "127.0.0.1:7171"],
  ["Origin", "http://127.0.0.1:7171"],
  ["Content-Type", "application/json"],
  ["X-Aigit-Web-Token", "abc"],
];

function withHeader(key: string, val: string): HttpRequest {
  const h = GOOD.filter(([k]) => k !== key);
  if (val.length > 0) h.push([key, val]);
  return makeReq(h);
}

function actionCode(req: HttpRequest): string {
  const r = checkAction(req, "abc");
  return r.ok ? "ok" : r.error;
}

Deno.test("only the page itself with the token may act", () => {
  assert.equal(actionCode(makeReq(GOOD)), "ok");
  assert.equal(actionCode(withHeader("Host", "evil.example:7171")), "host");
  assert.equal(actionCode(withHeader("Origin", "")), "origin");
  assert.equal(
    actionCode(withHeader("Origin", "http://evil.example")),
    "origin",
  );
  assert.equal(
    actionCode(withHeader("Origin", "http://127.0.0.1:9999")),
    "origin",
  );
  assert.equal(actionCode(withHeader("Origin", "null")), "origin");
  assert.equal(
    actionCode(withHeader("Content-Type", "text/plain")),
    "content_type",
  );
  assert.equal(actionCode(withHeader("X-Aigit-Web-Token", "")), "token");
  assert.equal(actionCode(withHeader("X-Aigit-Web-Token", "abd")), "token");
  assert.equal(actionCode(withHeader("X-Aigit-Web-Token", "ab")), "token");
  assert.equal(
    actionCode(makeReq([...GOOD, ["Sec-Fetch-Site", "cross-site"]])),
    "origin",
  );
  assert.equal(
    actionCode(makeReq([...GOOD, ["Sec-Fetch-Site", "same-origin"]])),
    "ok",
  );
  assert.equal(
    actionCode(makeReq([
      ["Host", "localhost:9000"],
      ["Origin", "http://localhost:9000"],
      ["Content-Type", "application/json"],
      ["X-Aigit-Web-Token", "abc"],
    ])),
    "ok",
  );
});

Deno.test("tokens are random and long", () => {
  const a = newToken();
  const b = newToken();
  assert.equal(a.length, 32);
  assert.notEqual(a, b);
});

Deno.test("token guard blocks cross origin and missing token", () => {
  assert.equal(
    checkToken(
      makeReq([["Host", "127.0.0.1:7171"], ["X-Aigit-Web-Token", "abc"]]),
      "abc",
    ).ok,
    true,
  );
  const noTok = checkToken(makeReq([["Host", "127.0.0.1:7171"]]), "abc");
  assert.equal(noTok.ok ? "ok" : noTok.error, "token");
  const crossOrigin = checkToken(
    makeReq([
      ["Host", "127.0.0.1:7171"],
      ["Origin", "http://evil.example"],
      ["X-Aigit-Web-Token", "abc"],
    ]),
    "abc",
  );
  assert.equal(crossOrigin.ok ? "ok" : crossOrigin.error, "origin");
  const crossSite = checkToken(
    makeReq([
      ["Host", "127.0.0.1:7171"],
      ["Sec-Fetch-Site", "cross-site"],
      ["X-Aigit-Web-Token", "abc"],
    ]),
    "abc",
  );
  assert.equal(crossSite.ok ? "ok" : crossSite.error, "origin");
  const badHost = checkToken(
    makeReq([["Host", "127.0.0.1:evil"], ["X-Aigit-Web-Token", "abc"]]),
    "abc",
  );
  assert.equal(badHost.ok ? "ok" : badHost.error, "host");
});
