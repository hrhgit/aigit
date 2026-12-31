// 连接只关心工作记录的版本。所有页面共用一次文件戳检查和一份总表。

import {
  formatSocketAddr,
  httpHeader,
  localHost,
  parseHostPort,
  readHttpRequest,
  writeConnAll,
  writeHttpResponse,
} from "@aigit/web-kit/http.ts";
import { KitError, toKitError } from "@aigit/web-kit/kit/error.ts";
import { logFailed } from "@aigit/web-kit/kit/log.ts";
import { writeJsonLine, writeLine } from "@aigit/web-kit/kit/out.ts";
import { WORK_CSS, WORK_HTML, WORK_JS } from "@aigit/web-kit/page.ts";
import {
  encodeSse,
  SSE_KEEPALIVE_MS,
  SSE_START_BYTES,
  ssePing,
  sseWork,
} from "@aigit/web-kit/sse.ts";
import type { Site } from "./site.ts";

const POLL_MS = 250;
const READ_TIMEOUT_MS = 10_000;
const WRITE_TIMEOUT_MS = 30_000;
const JSON_TYPE = "application/json; charset=utf-8";
const HTML_TYPE = "text/html; charset=utf-8";
const CSS_TYPE = "text/css; charset=utf-8";
const JS_TYPE = "text/javascript; charset=utf-8";
const HELLO_BYTES = encodeSse("event: hello\ndata: {}\n\n");

export interface ListenAddr {
  hostname: string;
  port: number;
  isIpv6: boolean;
}

function parseIpv4(host: string): number[] | null {
  const parts = host.split(".");
  if (parts.length !== 4) return null;
  const out: number[] = [];
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null;
    if (part.length > 1 && part.startsWith("0")) return null;
    const n = Number(part);
    if (n < 0 || n > 255) return null;
    out.push(n);
  }
  return out;
}

function parseIpv6Groups(host: string): number[] | null {
  if (host.length === 0 || host.includes("%")) return null;
  const dbl = host.split("::");
  if (dbl.length > 2) return null;
  const parseSide = (side: string): number[] | null => {
    if (side.length === 0) return [];
    const tokens = side.split(":");
    const groups: number[] = [];
    for (let i = 0; i < tokens.length; i++) {
      const tok = tokens[i]!;
      if (tok.includes(".")) {
        if (i !== tokens.length - 1) return null;
        const v4 = parseIpv4(tok);
        if (!v4) return null;
        groups.push((v4[0]! << 8) | v4[1]!, (v4[2]! << 8) | v4[3]!);
      } else {
        if (!/^[0-9a-fA-F]{1,4}$/.test(tok)) return null;
        groups.push(parseInt(tok, 16));
      }
    }
    return groups;
  };
  const left = parseSide(dbl[0]!);
  if (!left) return null;
  if (dbl.length === 1) {
    return left.length === 8 ? left : null;
  }
  const right = parseSide(dbl[1]!);
  if (!right) return null;
  const missing = 8 - left.length - right.length;
  if (missing < 1) return null;
  return [...left, ...new Array<number>(missing).fill(0), ...right];
}

/** 按 Rust `SocketAddr` 口径解析监听地址（IPv4 `a.b.c.d:port` 或 IPv6 `[addr]:port`）。 */
export function parseListenAddr(raw: string): ListenAddr | null {
  const parsed = parseHostPort(raw);
  if (!parsed) return null;
  const trimmed = raw.trim();
  if (trimmed.startsWith("[")) {
    const groups = parseIpv6Groups(parsed.hostname);
    if (!groups) return null;
    return { hostname: parsed.hostname, port: parsed.port, isIpv6: true };
  }
  const v4 = parseIpv4(parsed.hostname);
  if (!v4) return null;
  return { hostname: parsed.hostname, port: parsed.port, isIpv6: false };
}

/** 判断 IP 是否为本机回环地址（IPv4 `127.0.0.0/8` 或 IPv6 `::1`）。 */
export function isLoopbackAddr(addr: ListenAddr): boolean {
  if (!addr.isIpv6) {
    const v4 = parseIpv4(addr.hostname);
    return v4 !== null && v4[0] === 127;
  }
  const groups = parseIpv6Groups(addr.hostname);
  if (!groups) return false;
  for (let i = 0; i < 7; i++) {
    if (groups[i] !== 0) return false;
  }
  return groups[7] === 1;
}

class Pages {
  readonly site: Site;
  lastPollMs: number | null = null;
  private chain: Promise<void> = Promise.resolve();

  constructor(site: Site) {
    this.site = site;
  }

  private runSerialized<T>(fn: () => Promise<T>): Promise<T> {
    const next = this.chain.then(fn, fn);
    this.chain = next.then(() => undefined, () => undefined);
    return next;
  }

  workAsync(): Promise<string> {
    return this.runSerialized(async () => {
      const view = await this.site.workAsync();
      return JSON.stringify(view);
    });
  }

  pollRevAsync(force: boolean): Promise<number> {
    return this.runSerialized(async () => {
      if (
        force ||
        this.lastPollMs === null ||
        Date.now() - this.lastPollMs >= POLL_MS
      ) {
        await this.site.workAsync();
        this.lastPollMs = Date.now();
      }
      return this.site.rev;
    });
  }
}

export async function serveSiteAsync(
  site: Site,
  addr: ListenAddr,
  asJson: boolean,
): Promise<void> {
  if (!isLoopbackAddr(addr)) {
    throw new KitError("listen", "只允许监听本机回环地址");
  }
  let listener: Deno.TcpListener;
  try {
    listener = Deno.listen({ hostname: addr.hostname, port: addr.port });
  } catch (err) {
    throw toKitError(err, "listen");
  }
  const pages = new Pages(site);
  const stopCtrl = new AbortController();
  const shutdown = () => {
    if (stopCtrl.signal.aborted) return;
    stopCtrl.abort();
    try {
      listener.close();
    } catch {
      // ignore
    }
  };
  const signals: Deno.Signal[] = Deno.build.os === "windows"
    ? ["SIGINT"]
    : ["SIGINT", "SIGTERM"];
  for (const sig of signals) {
    try {
      Deno.addSignalListener(sig, shutdown);
    } catch {
      // ignore
    }
  }

  const bound = listener.addr;
  const url = `http://${formatSocketAddr(bound.hostname, bound.port)}/`;
  if (asJson) {
    writeJsonLine({ ok: true, url });
  } else {
    writeLine(url);
  }

  const inFlight = new Set<Promise<void>>();
  try {
    if (!stopCtrl.signal.aborted) {
      for await (const conn of listener) {
        if (stopCtrl.signal.aborted) {
          try {
            conn.close();
          } catch {
            // ignore
          }
          break;
        }
        const task = answerConnectionAsync(conn, pages, stopCtrl.signal).catch(
          () => undefined,
        );
        inFlight.add(task);
        task.finally(() => inFlight.delete(task));
      }
    }
  } catch {
    // listener closed on shutdown
  } finally {
    for (const sig of signals) {
      try {
        Deno.removeSignalListener(sig, shutdown);
      } catch {
        // ignore
      }
    }
    try {
      listener.close();
    } catch {
      // ignore
    }
    await Promise.allSettled([...inFlight]);
  }
}

async function answerConnectionAsync(
  conn: Deno.Conn,
  pages: Pages,
  shutdown: AbortSignal,
): Promise<void> {
  let closeConn = true;
  try {
    const req = await readHttpRequest(conn, READ_TIMEOUT_MS);
    if (req === null) return;

    if (!localHost(httpHeader(req, "host"))) {
      await writeHttpResponse(conn, 403, JSON_TYPE, "", WRITE_TIMEOUT_MS);
      return;
    }
    if (req.method !== "GET") {
      await writeHttpResponse(conn, 405, JSON_TYPE, "", WRITE_TIMEOUT_MS);
      return;
    }
    switch (req.path) {
      case "/":
        await writeHttpResponse(
          conn,
          200,
          HTML_TYPE,
          WORK_HTML,
          WRITE_TIMEOUT_MS,
        );
        return;
      case "/work.css":
        await writeHttpResponse(
          conn,
          200,
          CSS_TYPE,
          WORK_CSS,
          WRITE_TIMEOUT_MS,
        );
        return;
      case "/work.js":
        await writeHttpResponse(
          conn,
          200,
          JS_TYPE,
          WORK_JS,
          WRITE_TIMEOUT_MS,
        );
        return;
      case "/api/health":
        await writeHttpResponse(
          conn,
          200,
          JSON_TYPE,
          '{"ok":true}',
          WRITE_TIMEOUT_MS,
        );
        return;
      case "/api/stream":
        closeConn = false;
        await streamWorkAsync(conn, pages, shutdown);
        return;
      case "/api/work":
        try {
          const body = await pages.workAsync();
          await writeHttpResponse(conn, 200, JSON_TYPE, body, WRITE_TIMEOUT_MS);
        } catch (err) {
          const kitErr = toKitError(err, "io");
          logFailed(kitErr);
          await writeHttpResponse(
            conn,
            503,
            JSON_TYPE,
            JSON.stringify(kitErr.toJson()),
            WRITE_TIMEOUT_MS,
          );
        }
        return;
      default:
        await writeHttpResponse(conn, 404, JSON_TYPE, "", WRITE_TIMEOUT_MS);
        return;
    }
  } finally {
    if (closeConn) {
      try {
        conn.close();
      } catch {
        // ignore
      }
    }
  }
}

async function streamWorkAsync(
  conn: Deno.Conn,
  pages: Pages,
  shutdown: AbortSignal,
): Promise<void> {
  const peerCtrl = new AbortController();
  const onShutdown = () => peerCtrl.abort();
  if (shutdown.aborted) {
    peerCtrl.abort();
  } else {
    shutdown.addEventListener("abort", onShutdown, { once: true });
  }

  const peerWatch = (async () => {
    const buf = new Uint8Array(1);
    try {
      while (!peerCtrl.signal.aborted) {
        const n = await conn.read(buf);
        if (n === null) break;
      }
    } catch {
      // peer closed or reset
    } finally {
      peerCtrl.abort();
    }
  })();

  try {
    await writeConnAll(conn, SSE_START_BYTES, WRITE_TIMEOUT_MS);
    await writeConnAll(conn, HELLO_BYTES, WRITE_TIMEOUT_MS);
    let sent = 0;
    let lastWriteMs = Date.now();
    while (!peerCtrl.signal.aborted) {
      let rev: number;
      try {
        rev = await pages.pollRevAsync(sent === 0);
      } catch (err) {
        logFailed(toKitError(err, "io"));
        return;
      }
      if (peerCtrl.signal.aborted) return;
      if (rev !== sent) {
        await writeConnAll(conn, sseWork(rev), WRITE_TIMEOUT_MS);
        sent = rev;
        lastWriteMs = Date.now();
      } else if (Date.now() - lastWriteMs >= SSE_KEEPALIVE_MS) {
        await writeConnAll(conn, ssePing(), WRITE_TIMEOUT_MS);
        lastWriteMs = Date.now();
      }
      await sleepAbortableAsync(POLL_MS, peerCtrl.signal);
    }
  } finally {
    shutdown.removeEventListener("abort", onShutdown);
    peerCtrl.abort();
    try {
      conn.close();
    } catch {
      // ignore
    }
    await peerWatch;
  }
}

function sleepAbortableAsync(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}
