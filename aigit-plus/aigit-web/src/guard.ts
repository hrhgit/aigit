// 能动手的接口防别的网页借浏览器来发请求（CSRF、DNS 重绑定、把页面嵌进别的网页骗人点）。

import {
  httpHeader,
  type HttpRequest,
  localHost,
} from "@aigit/web-kit/http.ts";

/** 口令放在哪个请求头里。 */
export const TOKEN_HEADER = "x-aigit-web-token";

export type GuardResult =
  | { ok: true }
  | {
    ok: false;
    error: "host" | "origin" | "content_type" | "token";
    message: string;
  };

const encoder = new TextEncoder();

/** 比较口令，花的时间不随第几个字不同而变。 */
function constantTimeSame(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) {
    diff |= a[i]! ^ b[i]!;
  }
  return diff === 0;
}

/**
 * 仅需口令保护的本机管理接口（`POST /api/stop`）：
 * 查本机 `Host`、若带浏览器来源头则必须同源，并用常量时间核对 `X-Aigit-Web-Token`。
 */
export function checkToken(req: HttpRequest, token: string): GuardResult {
  const host = httpHeader(req, "host");
  if (!localHost(host)) {
    return {
      ok: false,
      error: "host",
      message: "只答本机的名字（127.0.0.1、localhost）",
    };
  }
  const hostStr = host ?? "";
  const origin = httpHeader(req, "origin");
  if (
    origin !== null &&
    origin.toLowerCase() !== `http://${hostStr}`.toLowerCase()
  ) {
    return {
      ok: false,
      error: "origin",
      message: `来源 ${origin} 不是这个服务（http://${hostStr}）的页面`,
    };
  }
  const site = httpHeader(req, "sec-fetch-site");
  if (site !== null && site.toLowerCase() !== "same-origin") {
    return {
      ok: false,
      error: "origin",
      message: `浏览器说这个请求来自 ${site}，不是同一个页面`,
    };
  }
  const given = httpHeader(req, TOKEN_HEADER);
  if (given === null) {
    return {
      ok: false,
      error: "token",
      message: "没有口令（X-Aigit-Web-Token）",
    };
  }
  if (!constantTimeSame(encoder.encode(given), encoder.encode(token))) {
    return {
      ok: false,
      error: "token",
      message: "口令不对：服务重启过就重新打开页面",
    };
  }
  return { ok: true };
}

/** 一个能动手的请求放不放行：放行是 `{ ok: true }`，不放行给出错误码和原因。 */
export function checkAction(req: HttpRequest, token: string): GuardResult {
  const host = httpHeader(req, "host");
  if (!localHost(host)) {
    return {
      ok: false,
      error: "host",
      message: "只答本机的名字（127.0.0.1、localhost）",
    };
  }
  const hostStr = host ?? "";
  const origin = httpHeader(req, "origin");
  if (origin === null) {
    return {
      ok: false,
      error: "origin",
      message: "没有 Origin：动手要从总览的页面上发",
    };
  }
  if (origin.toLowerCase() !== `http://${hostStr}`.toLowerCase()) {
    return {
      ok: false,
      error: "origin",
      message: `来源 ${origin} 不是这个服务（http://${hostStr}）的页面`,
    };
  }
  const site = httpHeader(req, "sec-fetch-site");
  if (site !== null && site.toLowerCase() !== "same-origin") {
    return {
      ok: false,
      error: "origin",
      message: `浏览器说这个请求来自 ${site}，不是同一个页面`,
    };
  }
  const ct = httpHeader(req, "content-type");
  const isJson = ct !== null &&
    (ct.split(";")[0] ?? "").trim().toLowerCase() === "application/json";
  if (!isJson) {
    return {
      ok: false,
      error: "content_type",
      message: "请求体要是 application/json",
    };
  }
  const given = httpHeader(req, TOKEN_HEADER);
  if (given === null) {
    return {
      ok: false,
      error: "token",
      message: "没有口令（X-Aigit-Web-Token）",
    };
  }
  if (!constantTimeSame(encoder.encode(given), encoder.encode(token))) {
    return {
      ok: false,
      error: "token",
      message: "口令不对：服务重启过就重新打开页面",
    };
  }
  return { ok: true };
}

/** 一个新口令：操作系统给的 128 位随机数，写成 32 个十六进制字。 */
export function newToken(): string {
  const buf = new Uint8Array(16);
  crypto.getRandomValues(buf);
  let out = "";
  for (const b of buf) out += b.toString(16).padStart(2, "0");
  return out;
}
