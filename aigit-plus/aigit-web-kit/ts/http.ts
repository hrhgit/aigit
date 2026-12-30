// 本机 HTTP 辅助：Host 校验、查询串解码、带安全头的回答与本机 HTTP 客户端。

import { KitError } from "./kit/error.ts";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const MAX_HEAD = 16 * 1024;
const MAX_BODY = 64 * 1024;

export interface HttpRequest {
  method: string;
  path: string;
  query: Array<[string, string]>;
  headers: Array<[string, string]>;
  body: Uint8Array;
}

export function httpHeader(req: HttpRequest, name: string): string | null {
  const lower = name.toLowerCase();
  for (const [k, v] of req.headers) {
    if (k.toLowerCase() === lower) return v;
  }
  return null;
}

export function httpParam(req: HttpRequest, name: string): string | null {
  for (const [k, v] of req.query) {
    if (k === name) return v;
  }
  return null;
}

function httpReason(status: number): string {
  switch (status) {
    case 200:
      return "OK";
    case 400:
      return "Bad Request";
    case 403:
      return "Forbidden";
    case 404:
      return "Not Found";
    case 405:
      return "Method Not Allowed";
    case 503:
      return "Service Unavailable";
    default:
      return "Error";
  }
}

const NO_FRAMES =
  "X-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\n";

function findHeaderEnd(
  buf: Uint8Array,
  len: number,
): { end: number; sep: number } | null {
  for (let i = 0; i < len; i++) {
    if (
      i + 3 < len &&
      buf[i] === 13 && buf[i + 1] === 10 &&
      buf[i + 2] === 13 && buf[i + 3] === 10
    ) {
      return { end: i, sep: 4 };
    }
    if (i + 1 < len && buf[i] === 10 && buf[i + 1] === 10) {
      return { end: i, sep: 2 };
    }
  }
  return null;
}

/** 从 TCP 连接读一个 HTTP/1.1 请求。对端没发就关返回 null。 */
export async function readHttpRequest(
  conn: Deno.Conn,
  timeoutMs: number,
): Promise<HttpRequest | null> {
  const buf = new Uint8Array(MAX_HEAD + 1024);
  let filled = 0;
  let headerEnd: { end: number; sep: number } | null = null;
  const deadline = Date.now() + timeoutMs;

  while (!headerEnd) {
    const rem = deadline - Date.now();
    if (rem <= 0) throw new KitError("timeout", "读请求超时");
    const chunk = new Uint8Array(Math.min(4096, buf.length - filled));
    if (chunk.length === 0) throw new KitError("io", "请求头太长");
    const n = await withTimeout(conn.read(chunk), rem, "读请求超时");
    if (n === null) {
      if (filled === 0) return null;
      throw new KitError("io", "请求头不完整");
    }
    buf.set(chunk.subarray(0, n), filled);
    filled += n;
    headerEnd = findHeaderEnd(buf, filled);
    if (!headerEnd && filled > MAX_HEAD) {
      throw new KitError("io", "请求头太长");
    }
  }
  if (headerEnd.end + headerEnd.sep > MAX_HEAD) {
    throw new KitError("io", "请求头太长");
  }

  const headText = decoder.decode(buf.subarray(0, headerEnd.end));
  const lines = headText.split(/\r?\n/);
  const firstLine = lines[0] ?? "";
  const parts = firstLine.trim().split(/\s+/);
  const method = parts[0];
  const target = parts[1];
  if (!method || !target) throw new KitError("io", "请求行不对");
  const qIdx = target.indexOf("?");
  const reqPath = qIdx >= 0 ? target.slice(0, qIdx) : target;
  const queryStr = qIdx >= 0 ? target.slice(qIdx + 1) : "";

  const headers: Array<[string, string]> = [];
  for (let i = 1; i < lines.length; i++) {
    const line = lines[i]!;
    const colon = line.indexOf(":");
    if (colon >= 0) {
      headers.push([line.slice(0, colon).trim(), line.slice(colon + 1).trim()]);
    }
  }

  const req: HttpRequest = {
    method,
    path: reqPath,
    query: parseQuery(queryStr),
    headers,
    body: new Uint8Array(0),
  };

  const clRaw = httpHeader(req, "content-length");
  const contentLen = clRaw !== null && /^\d+$/.test(clRaw.trim())
    ? Number(clRaw.trim())
    : 0;
  if (contentLen > MAX_BODY) {
    throw new KitError("io", "请求体太长");
  }
  if (contentLen > 0) {
    const body = new Uint8Array(contentLen);
    const bodyStart = headerEnd.end + headerEnd.sep;
    const avail = Math.min(contentLen, filled - bodyStart);
    if (avail > 0) {
      body.set(buf.subarray(bodyStart, bodyStart + avail), 0);
    }
    let got = avail;
    while (got < contentLen) {
      const rem = deadline - Date.now();
      if (rem <= 0) throw new KitError("timeout", "读请求体超时");
      const n = await withTimeout(
        conn.read(body.subarray(got)),
        rem,
        "读请求体超时",
      );
      if (n === null) throw new KitError("io", "请求体不完整");
      got += n;
    }
    req.body = body;
  }
  return req;
}

export async function writeConnAll(
  conn: Deno.Conn,
  data: Uint8Array,
  timeoutMs: number,
): Promise<void> {
  await withTimeout(writeAll(conn, data), timeoutMs, "写入超时");
}

/** 写一个完整的 HTTP/1.1 回答（带 Connection: close 与安全头），写完由调用方关闭连接。 */
export async function writeHttpResponse(
  conn: Deno.Conn,
  status: number,
  contentType: string,
  body: string | Uint8Array,
  timeoutMs = 30_000,
): Promise<void> {
  const bytes = typeof body === "string" ? encoder.encode(body) : body;
  const head =
    `HTTP/1.1 ${status} ${
      httpReason(status)
    }\r\nContent-Type: ${contentType}\r\n` +
    `Content-Length: ${bytes.byteLength}\r\nCache-Control: no-store\r\n` +
    `X-Content-Type-Options: nosniff\r\n${NO_FRAMES}Connection: close\r\n\r\n`;
  const headBytes = encoder.encode(head);
  const full = new Uint8Array(headBytes.byteLength + bytes.byteLength);
  full.set(headBytes, 0);
  full.set(bytes, headBytes.byteLength);
  await writeConnAll(conn, full, timeoutMs);
}

export function writeJsonHttpResponse(
  conn: Deno.Conn,
  status: number,
  value: unknown,
  timeoutMs = 30_000,
): Promise<void> {
  return writeHttpResponse(
    conn,
    status,
    "application/json; charset=utf-8",
    JSON.stringify(value),
    timeoutMs,
  );
}

/** 不让别的网页把页面嵌进去、骗人点按钮。 */
export const SECURITY_HEADERS: Record<string, string> = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "X-Frame-Options": "DENY",
  "Content-Security-Policy": "frame-ancestors 'none'",
  "Connection": "close",
};

export function textResponse(
  status: number,
  contentType: string,
  body: string | Uint8Array,
): Response {
  const bytes = typeof body === "string" ? encoder.encode(body) : body;
  return new Response(bytes as BodyInit, {
    status,
    headers: {
      "Content-Type": contentType,
      "Content-Length": String(bytes.byteLength),
      ...SECURITY_HEADERS,
    },
  });
}

export function jsonResponse(status: number, value: unknown): Response {
  return textResponse(
    status,
    "application/json; charset=utf-8",
    JSON.stringify(value),
  );
}

/** 请求的 Host 是不是本机名字（127.0.0.1 / localhost / [::1]，端口不看，供 ssh -L 转发）。 */
export function localHost(host: string | null): boolean {
  if (!host) return false;
  let name: string;
  let port: string | null = null;
  if (host.startsWith("[")) {
    const close = host.indexOf("]");
    if (close < 0) return false;
    name = host.slice(1, close);
    const tail = host.slice(close + 1);
    if (tail === "") {
      port = null;
    } else if (tail.startsWith(":")) {
      port = tail.slice(1);
    } else {
      return false;
    }
  } else {
    const colon = host.indexOf(":");
    if (colon >= 0) {
      name = host.slice(0, colon);
      port = host.slice(colon + 1);
    } else {
      name = host;
    }
  }
  if (port !== null && (port.length === 0 || !/^\d+$/.test(port))) {
    return false;
  }
  const lower = name.toLowerCase();
  return lower === "127.0.0.1" || lower === "localhost" || lower === "::1";
}

/** `%xx` 和 `+` 还原成原来的字（非法 `%` 原样保留，与 Rust `http::unescape` 一致）。 */
export function unescapeQuery(text: string): string {
  const src = encoder.encode(text);
  const out: number[] = [];
  const hexVal = (b: number): number => {
    if (b >= 48 && b <= 57) return b - 48;
    if (b >= 65 && b <= 70) return b - 55;
    if (b >= 97 && b <= 102) return b - 87;
    return -1;
  };
  for (let i = 0; i < src.length; i++) {
    const b = src[i]!;
    if (b === 0x2b) {
      out.push(0x20);
    } else if (b === 0x25 && i + 2 < src.length) {
      const hi = hexVal(src[i + 1]!);
      const lo = hexVal(src[i + 2]!);
      if (hi >= 0 && lo >= 0) {
        out.push((hi << 4) | lo);
        i += 2;
      } else {
        out.push(0x25);
      }
    } else {
      out.push(b);
    }
  }
  return decoder.decode(new Uint8Array(out));
}

export function parseQuery(query: string): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  for (const part of query.split("&")) {
    if (!part) continue;
    const eq = part.indexOf("=");
    if (eq >= 0) {
      out.push([
        unescapeQuery(part.slice(0, eq)),
        unescapeQuery(part.slice(eq + 1)),
      ]);
    } else {
      out.push([unescapeQuery(part), ""]);
    }
  }
  return out;
}

export function parseHostPort(
  addr: string,
): { hostname: string; port: number } | null {
  const trimmed = addr.trim();
  let hostname: string;
  let portStr: string;
  if (trimmed.startsWith("[")) {
    const close = trimmed.indexOf("]");
    if (close < 0 || trimmed[close + 1] !== ":") return null;
    hostname = trimmed.slice(1, close);
    portStr = trimmed.slice(close + 2);
  } else {
    const colon = trimmed.lastIndexOf(":");
    if (colon < 0) return null;
    hostname = trimmed.slice(0, colon);
    portStr = trimmed.slice(colon + 1);
  }
  if (!/^\d+$/.test(portStr)) return null;
  const port = Number(portStr);
  if (!Number.isInteger(port) || port < 0 || port > 65535) return null;
  return { hostname, port };
}

export function formatSocketAddr(hostname: string, port: number): string {
  return hostname.includes(":")
    ? `[${hostname}]:${port}`
    : `${hostname}:${port}`;
}

/** 本机 HTTP/1.1 请求（Host 固定 127.0.0.1，用于 CLI 调 /api/health 和 /api/stop）。 */
export async function httpSend(
  addr: string,
  method: string,
  reqPath: string,
  headers: ReadonlyArray<[string, string]>,
  body: Uint8Array,
  timeoutMs: number,
): Promise<{ status: number; body: string }> {
  const target = parseHostPort(addr);
  if (!target) throw new KitError("io", `无效的地址：${addr}`);

  const conn = await withTimeout(
    Deno.connect({ hostname: target.hostname, port: target.port }),
    timeoutMs,
    "连接超时",
  );
  try {
    let head =
      `${method} ${reqPath} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: ${body.byteLength}\r\nConnection: close\r\n`;
    for (const [k, v] of headers) {
      head += `${k}: ${v}\r\n`;
    }
    head += "\r\n";
    const headBytes = encoder.encode(head);
    const reqBytes = new Uint8Array(headBytes.length + body.length);
    reqBytes.set(headBytes, 0);
    reqBytes.set(body, headBytes.length);

    await withTimeout(writeAll(conn, reqBytes), timeoutMs, "写入超时");
    const raw = await withTimeout(readAll(conn), timeoutMs, "读取超时");
    const text = decoder.decode(raw);
    const sep = text.indexOf("\r\n\r\n");
    const respHead = sep >= 0 ? text.slice(0, sep) : text;
    const respBody = sep >= 0 ? text.slice(sep + 4) : "";
    const statusLine = respHead.split("\r\n")[0] ?? "";
    const statusNum = Number(statusLine.split(/\s+/)[1]);
    if (!Number.isInteger(statusNum) || statusNum < 100) {
      throw new KitError("io", "回答的状态行不对");
    }
    return { status: statusNum, body: respBody };
  } finally {
    try {
      conn.close();
    } catch {
      // ignore
    }
  }
}

export function httpCall(
  addr: string,
  method: string,
  reqPath: string,
  headers: ReadonlyArray<[string, string]>,
  timeoutMs: number,
): Promise<{ status: number; body: string }> {
  return httpSend(addr, method, reqPath, headers, new Uint8Array(0), timeoutMs);
}

async function writeAll(conn: Deno.Conn, data: Uint8Array): Promise<void> {
  let off = 0;
  while (off < data.length) {
    const n = await conn.write(data.subarray(off));
    if (n <= 0) break;
    off += n;
  }
}

async function readAll(conn: Deno.Conn): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  let total = 0;
  const buf = new Uint8Array(8192);
  while (true) {
    const n = await conn.read(buf);
    if (n === null || n === 0) break;
    const copy = buf.slice(0, n);
    chunks.push(copy);
    total += n;
  }
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}

function withTimeout<T>(
  promise: Promise<T>,
  ms: number,
  msg: string,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new KitError("timeout", msg)), ms);
    promise.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}
