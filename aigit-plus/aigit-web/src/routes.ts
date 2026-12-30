// HTTP 路由与静态页面分发：只服务本机，每个连接答完一个请求就关（SSE 推送除外）。

import {
  httpHeader,
  httpParam,
  type HttpRequest,
  localHost,
  readHttpRequest,
  writeHttpResponse,
  writeJsonHttpResponse,
} from "@aigit/web-kit/http.ts";
import { logNote, logWarn } from "@aigit/web-kit/kit/log.ts";
import { writeStderr } from "@aigit/web-kit/kit/out.ts";
import { BASE_CSS, WORK_CSS, WORK_HTML, WORK_JS } from "@aigit/web-kit/page.ts";
import OVERVIEW_HTML from "./page/overview.html" with { type: "text" };
import APP_CSS from "./page/app.css" with { type: "text" };
import APP_JS from "./page/app.js" with { type: "text" };
import ACT_JS_PART from "./page/act.js" with { type: "text" };
import MACHINES_JS_PART from "./page/machines.js" with { type: "text" };
import ISSUES_HTML from "./page/issues.html" with { type: "text" };
import ISSUES_JS from "./page/issues.js" with { type: "text" };
import { runActionAsync, validId } from "./act.ts";
import { checkAction, checkToken } from "./guard.ts";
import type { Hub } from "./hub.ts";

const CSS = `${BASE_CSS}${APP_CSS}`;
const ACT_JS = `${ACT_JS_PART}\n${MACHINES_JS_PART}`;

const JSON_TYPE = "application/json; charset=utf-8";
const HTML_TYPE = "text/html; charset=utf-8";
const CSS_TYPE = "text/css; charset=utf-8";
const JS_TYPE = "text/javascript; charset=utf-8";
const TEXT_TYPE = "text/plain; charset=utf-8";

const READ_TIMEOUT_MS = 10_000;
const WRITE_TIMEOUT_MS = 30_000;

const KNOWN_PATHS = new Set([
  "/",
  "/work.css",
  "/work.js",
  "/api/work",
  "/api/turn",
  "/overview",
  "/app.css",
  "/app.js",
  "/act.js",
  "/api/state",
  "/api/health",
  "/api/stream",
  "/api/do",
  "/api/models",
  "/api/card",
  "/api/sessions",
  "/issues",
  "/issues.js",
  "/api/issues",
  "/api/stop",
]);

function parseIntStrict(raw: string | null): number | null {
  if (raw === null) return null;
  const trimmed = raw.trim();
  if (!/^-?\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  return Number.isSafeInteger(n) ? n : null;
}

/** 页面看到的最后一个事件：浏览器重连时带的 `Last-Event-ID`，或者网址里的 `since`。 */
function sinceOf(req: HttpRequest): number | null {
  const fromHeader = parseIntStrict(httpHeader(req, "last-event-id"));
  if (fromHeader !== null) return fromHeader;
  return parseIntStrict(httpParam(req, "since"));
}

/** 答一个连接上的一个请求。非 SSE 请求在返回前关闭连接；SSE 由 `hub.streamAsync` 管理连接。 */
export async function handleConnection(
  hub: Hub,
  conn: Deno.Conn,
  token: string,
  onStop: () => void,
): Promise<void> {
  let closeConn = true;
  try {
    const req = await readHttpRequest(conn, READ_TIMEOUT_MS);
    if (req === null) return;

    if (!localHost(httpHeader(req, "host"))) {
      await writeHttpResponse(
        conn,
        403,
        TEXT_TYPE,
        "只答本机的名字（127.0.0.1、localhost）",
        WRITE_TIMEOUT_MS,
      );
      return;
    }

    const { method, path } = req;
    if (method === "GET") {
      switch (path) {
        case "/":
        case "/index.html":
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
        case "/api/work":
          await writeHttpResponse(
            conn,
            200,
            JSON_TYPE,
            hub.work(),
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/api/turn": {
          const agent = httpParam(req, "agent");
          const session = httpParam(req, "session");
          const start = parseIntStrict(httpParam(req, "start"));
          const turn = agent !== null && session !== null && start !== null
            ? hub.turn(agent, session, start)
            : null;
          if (turn !== null) {
            await writeJsonHttpResponse(
              conn,
              200,
              { ok: true, turn },
              WRITE_TIMEOUT_MS,
            );
          } else {
            await writeJsonHttpResponse(
              conn,
              404,
              { ok: false, error: "not_found" },
              WRITE_TIMEOUT_MS,
            );
          }
          return;
        }
        case "/overview":
          await writeHttpResponse(
            conn,
            200,
            HTML_TYPE,
            OVERVIEW_HTML.replaceAll("{{TOKEN}}", token),
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/issues":
          await writeHttpResponse(
            conn,
            200,
            HTML_TYPE,
            ISSUES_HTML,
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/issues.js":
          await writeHttpResponse(
            conn,
            200,
            JS_TYPE,
            ISSUES_JS,
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/api/issues": {
          const body = await hub.source.issuesAsync();
          await writeJsonHttpResponse(conn, 200, body, WRITE_TIMEOUT_MS);
          return;
        }
        case "/act.js":
          await writeHttpResponse(
            conn,
            200,
            JS_TYPE,
            ACT_JS,
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/app.css":
          await writeHttpResponse(conn, 200, CSS_TYPE, CSS, WRITE_TIMEOUT_MS);
          return;
        case "/app.js":
          await writeHttpResponse(
            conn,
            200,
            JS_TYPE,
            APP_JS,
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/api/state":
          await writeHttpResponse(
            conn,
            200,
            JSON_TYPE,
            hub.state(),
            WRITE_TIMEOUT_MS,
          );
          return;
        case "/api/models":
        case "/api/card":
        case "/api/sessions": {
          const on = httpParam(req, "on");
          const all = httpParam(req, "all");
          const id = httpParam(req, "id");
          let args: string[] | null = null;
          if (path === "/api/models") {
            if (on === null && all === null) {
              args = ["agent", "models"];
            } else if (on === null && all === "1") {
              args = ["agent", "models", "--all-machines"];
            } else if (
              on !== null && all === null &&
              on.trim().length > 0 && !on.startsWith("-")
            ) {
              args = ["agent", "models", "--on", on];
            }
          } else if (path === "/api/card") {
            if (id !== null && validId(id)) {
              args = ["card", "show", id, "--full", "--log", "--recent"];
            }
          } else if (path === "/api/sessions") {
            args = ["message", "sessions"];
          }
          if (args !== null) {
            const body = await hub.source.askAsync(args);
            await writeJsonHttpResponse(conn, 200, body, WRITE_TIMEOUT_MS);
          } else {
            await writeJsonHttpResponse(
              conn,
              400,
              { ok: false, error: "usage", message: "请核对机器或卡号" },
              WRITE_TIMEOUT_MS,
            );
          }
          return;
        }
        case "/api/health": {
          const { seq, clients } = hub.health();
          await writeJsonHttpResponse(
            conn,
            200,
            { ok: true, pid: Deno.pid, seq, clients },
            WRITE_TIMEOUT_MS,
          );
          return;
        }
        case "/api/stream":
          closeConn = false;
          await hub.streamAsync(conn, sinceOf(req));
          return;
        default:
          break;
      }
    } else if (method === "POST") {
      if (path === "/api/do") {
        const checked = checkAction(req, token);
        if (!checked.ok) {
          await writeJsonHttpResponse(
            conn,
            403,
            { ok: false, error: checked.error, message: checked.message },
            WRITE_TIMEOUT_MS,
          );
          return;
        }
        const [code, body] = await runActionAsync(hub.source, req.body);
        const command = typeof body["command"] === "string"
          ? body["command"]
          : "?";
        if (body["ok"] === true) {
          writeStderr(`aigit-web：网页上动手 ${command}：成了`);
          logNote("action", `网页上动手 ${command}：成了`);
        } else {
          const errCode = typeof body["error"] === "string"
            ? body["error"]
            : "action";
          logWarn(`aigit-web：网页上动手 ${command}：没成`, errCode);
        }
        hub.poke();
        await writeJsonHttpResponse(conn, code, body, WRITE_TIMEOUT_MS);
        return;
      }
      if (path === "/api/stop") {
        const checked = checkToken(req, token);
        if (!checked.ok) {
          await writeJsonHttpResponse(
            conn,
            403,
            { ok: false, error: checked.error, message: checked.message },
            WRITE_TIMEOUT_MS,
          );
          return;
        }
        await writeHttpResponse(
          conn,
          200,
          JSON_TYPE,
          '{"ok":true}',
          WRITE_TIMEOUT_MS,
        );
        writeStderr("aigit-web：叫停了");
        logNote("stopped", "叫停了");
        onStop();
        return;
      }
    }

    if (KNOWN_PATHS.has(path)) {
      await writeHttpResponse(
        conn,
        405,
        JSON_TYPE,
        '{"ok":false,"error":"method"}',
        WRITE_TIMEOUT_MS,
      );
      return;
    }
    await writeHttpResponse(
      conn,
      404,
      JSON_TYPE,
      '{"ok":false,"error":"not_found"}',
      WRITE_TIMEOUT_MS,
    );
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

export async function respondBusy(conn: Deno.Conn): Promise<void> {
  try {
    await writeHttpResponse(
      conn,
      503,
      JSON_TYPE,
      '{"ok":false,"error":"busy","message":"连接数已满"}',
      1000,
    );
    try {
      await conn.closeWrite();
    } catch {
      // ignore
    }
    const drain = new Uint8Array(512);
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        conn.read(drain).catch(() => null),
        new Promise((resolve) => {
          timer = setTimeout(resolve, 100);
        }),
      ]);
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  } catch {
    // ignore
  } finally {
    try {
      conn.close();
    } catch {
      // ignore
    }
  }
}
