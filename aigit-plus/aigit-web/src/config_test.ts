// 对应 config.rs 的单元测试。

import assert from "node:assert/strict";
import { KitError } from "@aigit/web-kit/kit/error.ts";
import { parseListen } from "./config.ts";

Deno.test("listen takes loopback and bare port and refuses others", () => {
  assert.equal(parseListen("8080").text, "127.0.0.1:8080");
  assert.equal(parseListen("127.0.0.1:0").text, "127.0.0.1:0");
  assert.equal(parseListen("[::1]:9").text, "[::1]:9");
  assert.throws(
    () => parseListen("0.0.0.0:80"),
    (err: unknown) => err instanceof KitError && err.code === "not_local",
  );
  assert.throws(
    () => parseListen("10.1.2.3:80"),
    (err: unknown) => err instanceof KitError && err.code === "not_local",
  );
  assert.throws(
    () => parseListen("nonsense"),
    (err: unknown) => err instanceof KitError && err.code === "config",
  );
});
