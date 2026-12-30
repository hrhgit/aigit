// 对应 aigit-web-kit/src/http.rs 的单元测试。

import assert from "node:assert/strict";
import {
  formatSocketAddr,
  localHost,
  parseHostPort,
  parseQuery,
  unescapeQuery,
} from "./http.ts";

Deno.test("host must be a local name", () => {
  assert.equal(localHost("127.0.0.1:7171"), true);
  assert.equal(localHost("localhost:9000"), true);
  assert.equal(localHost("LOCALHOST"), true);
  assert.equal(localHost("[::1]:7171"), true);
  assert.equal(localHost("evil.example:7171"), false);
  assert.equal(localHost("127.0.0.1.evil.example"), false);
  assert.equal(localHost(null), false);
});

Deno.test("query is split and unescaped", () => {
  const q = parseQuery("since=12&x=a%20b+c&flag");
  assert.deepEqual(q[0], ["since", "12"]);
  assert.deepEqual(q[1], ["x", "a b c"]);
  assert.deepEqual(q[2], ["flag", ""]);
  assert.equal(unescapeQuery("100%"), "100%");
  assert.equal(unescapeQuery("%e4%b8%ad"), "中");
});

Deno.test("parseHostPort and formatSocketAddr handle IPv4 and IPv6", () => {
  assert.deepEqual(parseHostPort("127.0.0.1:7171"), {
    hostname: "127.0.0.1",
    port: 7171,
  });
  assert.deepEqual(parseHostPort("[::1]:7171"), {
    hostname: "::1",
    port: 7171,
  });
  assert.equal(parseHostPort("127.0.0.1"), null);
  assert.equal(formatSocketAddr("127.0.0.1", 7171), "127.0.0.1:7171");
  assert.equal(formatSocketAddr("::1", 7171), "[::1]:7171");
});
