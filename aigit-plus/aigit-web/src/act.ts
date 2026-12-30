// 网页上动手：落地、重试、取消、撤回、给某个目录挂一句话、任务卡与跨机留言。

import {
  queueWaitAsync,
  sendTellAsync,
  type TellOutcome,
  type TellRecipient,
  type TellTarget,
} from "@aigit/web-kit/kit/aigit.ts";
import { fieldOrNull, isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  charCount,
  type JsonObject,
  type JsonValue,
  KitError,
} from "@aigit/web-kit/kit/error.ts";
import {
  type Ran,
  ranMessage,
  runAigitAsync,
  runAigitRawAsync,
} from "./cmd.ts";
import type { Source } from "./fetch.ts";

/** 排进队的请求最多等多久出结果（秒）。 */
const WAIT_SECS = 120;
/** 一句话最长多少字。 */
const MAX_TEXT = 4000;

const decoder = new TextDecoder();
const encoder = new TextEncoder();

interface Plan {
  args: string[];
  input: JsonValue | null;
  command: string;
  queued: boolean;
}

function makePlan(args: string[], queued: boolean): Plan {
  return {
    args,
    input: null,
    command: `aigit ${args.join(" ")}`,
    queued,
  };
}

function usage(op: string, text: string): [number, JsonObject] {
  return [
    400,
    {
      ok: false,
      op,
      command: null,
      answer: null,
      entry: null,
      pending: false,
      error: "usage",
      message: text,
    },
  ];
}

function failed(
  out: JsonObject,
  code: string,
  message: string,
): [number, JsonObject] {
  out["error"] = code;
  out["message"] = message;
  return [200, out];
}

function succeeded(ran: Ran): boolean {
  return ran.ok && isJsonObject(ran.value) && ran.value["ok"] !== false;
}

/** 提交号、改动号：只认十六进制，不让它被当成命令的选项。 */
export function validId(s: string): boolean {
  return s.length >= 4 && s.length <= 64 && /^[0-9a-fA-F]+$/.test(s);
}

function hexField(req: JsonObject, key: string): string {
  const v = req[key];
  if (typeof v === "string" && validId(v)) return v;
  throw new Error(`${key} 要是十六进制的号（4 到 64 个字）`);
}

function requiredText(req: JsonObject, key: string): string {
  const raw = typeof req[key] === "string" ? req[key].trim() : "";
  if (raw.length === 0 || raw.startsWith("-") || raw.includes("\0")) {
    throw new Error(`请填写有效的 ${key}`);
  }
  return raw;
}

function parseTellPaths(value: JsonValue | undefined): string[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value)) throw new Error("paths 要是文件路径的列表");
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== "string") throw new Error("paths 要是文件路径的列表");
    const trimmed = item.trim();
    if (trimmed.length === 0) throw new Error("paths 要是文件路径的列表");
    out.push(trimmed);
  }
  return out;
}

async function planLandAsync(source: Source, req: JsonObject): Promise<Plan> {
  const change = hexField(req, "change");
  let version: string;
  if (req["version"] === undefined || req["version"] === null) {
    const shown = await runAigitAsync(
      source.cwd,
      ["show", change],
      undefined,
      source.timeoutMs,
    );
    if (!shown.ok) throw new Error(shown.error);
    if (!succeeded(shown.ran)) {
      throw new Error(`没找到改动 ${change}：${ranMessage(shown.ran)}`);
    }
    const verObj = isJsonObject(shown.ran.value) &&
        isJsonObject(shown.ran.value["version"])
      ? shown.ran.value["version"]
      : null;
    const commit = verObj && typeof verObj["commit"] === "string"
      ? verObj["commit"]
      : null;
    if (!commit) throw new Error(`改动 ${change} 还没有版本`);
    version = commit;
  } else {
    version = hexField(req, "version");
  }
  const input: JsonObject = {
    protocol: 2,
    op: "enqueue",
    change,
    version,
    message: "",
  };
  const plan = makePlan(["request"], true);
  plan.command = `aigit request <<< '${JSON.stringify(input)}'`;
  plan.input = input;
  return plan;
}

function planEntryOp(op: string, req: JsonObject): Plan {
  const entry = req["entry"];
  if (typeof entry !== "number" || !Number.isInteger(entry) || entry <= 0) {
    throw new Error("entry 要是排队请求的号（正整数）");
  }
  return makePlan(["queue", op, String(entry)], op === "retry");
}

function planRevert(req: JsonObject): Plan {
  const landing = hexField(req, "landing");
  return makePlan(["revert", landing, "--no-wait"], true);
}

function planCard(req: JsonObject): Plan {
  const args = ["card", "new", "--by=web"];
  const specs: Array<[string, string, boolean]> = [
    ["goal", "goal", true],
    ["to", "to", true],
    ["model", "model", true],
    ["effort", "effort", true],
    ["done_when", "done-when", false],
    ["on", "on", false],
  ];
  for (const [key, opt, required] of specs) {
    const val = typeof req[key] === "string" ? req[key].trim() : "";
    if (charCount(val) > MAX_TEXT) {
      throw new Error(`${key} 最多 ${MAX_TEXT} 个字`);
    }
    if (val.length > 0) {
      args.push(`--${opt}=${val}`);
    } else if (required) {
      throw new Error(`要写明 ${key}`);
    }
  }
  if (Array.isArray(req["bounds"])) {
    for (const item of req["bounds"]) {
      if (typeof item !== "string") throw new Error("bounds 要是文字的列表");
      const b = item.trim();
      if (charCount(b) > MAX_TEXT) {
        throw new Error(`每条边界最多 ${MAX_TEXT} 个字`);
      }
      if (b.length > 0) args.push(`--bound=${b}`);
    }
  }
  let files: string[];
  try {
    files = parseTellPaths(req["files"]);
  } catch {
    throw new Error("files 要是文件路径的列表");
  }
  for (const f of files) args.push(`--file=${f}`);
  return makePlan(args, false);
}

function planMessage(req: JsonObject): Plan {
  const to = requiredText(req, "to");
  const slash = to.indexOf("/");
  const host = slash >= 0 ? to.slice(0, slash) : "";
  const session = slash >= 0 ? to.slice(slash + 1) : "";
  if (
    slash < 0 || host.length === 0 || session.length === 0 ||
    session.includes("/")
  ) {
    throw new Error("接收者要写成宿主/会话号");
  }
  const args = [
    "message",
    "send",
    requiredText(req, "on"),
    requiredText(req, "text"),
    "--to-agent",
    to,
  ];
  if (req["path"] !== undefined && req["path"] !== null) {
    args.push("--path", requiredText(req, "path"));
  }
  const todo = req["todo"];
  if (todo === true) {
    args.push("--todo");
  } else if (todo !== false && todo !== null && todo !== undefined) {
    throw new Error("todo 要是 true 或 false");
  }
  return makePlan(args, false);
}

function planCardOrder(verb: string, req: JsonObject): Plan {
  const args = ["card", verb, hexField(req, "card")];
  if (verb === "say") {
    args.push("--text", requiredText(req, "text"));
  } else if (verb === "move") {
    args.push("--on", requiredText(req, "on"));
  }
  const say = typeof req["say"] === "string" ? req["say"].trim() : "";
  if (charCount(say) > MAX_TEXT) {
    throw new Error(`say 最多 ${MAX_TEXT} 个字`);
  }
  if (verb === "continue" && say.length > 0) {
    args.push(`--say=${say}`);
  }
  return makePlan(args, false);
}

async function parseTellTargetAsync(
  source: Source,
  req: JsonObject,
): Promise<TellTarget> {
  if (req["change"] !== undefined && req["change"] !== null) {
    return { kind: "change", change: hexField(req, "change") };
  }
  const dir = typeof req["dir"] === "string" ? req["dir"] : "";
  const listed = await runAigitAsync(
    source.cwd,
    ["dirs"],
    undefined,
    source.timeoutMs,
  );
  if (!listed.ok) throw new Error(listed.error);
  if (!succeeded(listed.ran)) {
    throw new Error(`没能列出工作目录：${ranMessage(listed.ran)}`);
  }
  const dirs = isJsonObject(listed.ran.value) &&
      Array.isArray(listed.ran.value["dirs"])
    ? listed.ran.value["dirs"]
    : [];
  const found = dir.length > 0 &&
    dirs.some((d) => isJsonObject(d) && d["dir"] === dir);
  if (!found) {
    throw new Error(
      `${dir} 不是这台机器上用着 aigit 的工作目录（aigit dirs 里没有）`,
    );
  }
  return { kind: "local_dir", dir };
}

function tellFailure(
  out: JsonObject,
  other: Exclude<TellOutcome, { kind: "delivered" }>,
): [number, JsonObject] {
  const ans = isJsonObject(out["answer"]) ? out["answer"] : null;
  const ansErr = ans && typeof ans["error"] === "string" &&
      ans["error"].length > 0
    ? ans["error"]
    : null;
  const ansMsg = ans && typeof ans["message"] === "string" &&
      ans["message"].trim().length > 0
    ? ans["message"].trim()
    : null;

  let fallbackCode: string;
  let fallbackMsg: string;
  switch (other.kind) {
    case "failed":
      fallbackCode = other.code;
      fallbackMsg = other.message;
      break;
    case "no_agent":
      fallbackCode = "no_agent";
      fallbackMsg =
        "没有找到程序 aigit-agent（可把插件所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>，立即生效、不用重启服务）";
      break;
    case "no_paths":
      fallbackCode = "no_paths";
      fallbackMsg =
        "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事";
      break;
    case "dir_gone":
      fallbackCode = "dir_gone";
      fallbackMsg = "改动对应的工作目录已经没了";
      break;
    case "dir_remote":
      fallbackCode = "dir_remote";
      fallbackMsg = "改动对应的工作目录在别的机器上，本机无法送达";
      break;
    case "dir_unknown":
      fallbackCode = "dir_unknown";
      fallbackMsg = "没找到这个改动的工作目录";
      break;
  }
  return failed(out, ansErr ?? fallbackCode, ansMsg ?? fallbackMsg);
}

async function runTellAsync(
  source: Source,
  req: JsonObject,
): Promise<[number, JsonObject]> {
  const text = typeof req["text"] === "string" ? req["text"].trim() : "";
  if (text.length === 0 || charCount(text) > MAX_TEXT) {
    return usage(
      "tell",
      `text 要是一句话，不能是空的，最多 ${MAX_TEXT} 个字`,
    );
  }
  const todo = typeof req["todo"] === "boolean" ? req["todo"] : true;
  let paths: string[];
  try {
    paths = parseTellPaths(req["paths"]);
  } catch (err) {
    return usage("tell", err instanceof Error ? err.message : String(err));
  }
  if (!todo && paths.length === 0) {
    return usage(
      "tell",
      "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事",
    );
  }

  let to: TellRecipient;
  if (!Object.hasOwn(req, "to")) {
    if (paths.length > 0) {
      to = { kind: "writers" };
    } else {
      return usage("tell", "没有填写文件时，请指定接收者编号");
    }
  } else if (typeof req["to"] === "string" && req["to"].trim().length > 0) {
    to = { kind: "id", id: req["to"].trim() };
  } else {
    return usage("tell", "请填写接收者编号");
  }

  const out: JsonObject = {
    ok: false,
    op: "tell",
    command: null,
    answer: null,
    entry: null,
    pending: false,
    error: null,
    message: null,
  };
  let target: TellTarget;
  try {
    target = await parseTellTargetAsync(source, req);
  } catch (err) {
    return usage("tell", err instanceof Error ? err.message : String(err));
  }

  const key = `web-${Date.now()}`;
  const prefixed = `aigit-web：${text}`;
  const report = await sendTellAsync(
    source.cwd,
    { target, key, to, text: prefixed, todo, paths },
    (cwd, args, input) => runAigitRawAsync(cwd, args, input, source.timeoutMs),
  );
  out["command"] = report.command;
  out["answer"] = report.answer;
  if (report.outcome.kind === "delivered") {
    out["ok"] = true;
    return [200, out];
  }
  return tellFailure(out, report.outcome);
}

/** 命令回答里的排队请求：`enqueue`/`queue retry` 回答就是它，`revert --no-wait` 在 `entry` 下面。 */
export function entryOf(answer: JsonValue): JsonValue {
  if (isJsonObject(answer) && isJsonObject(answer["entry"])) {
    return answer["entry"];
  }
  return answer;
}

function waitedEntry(said: JsonValue): JsonObject | null {
  if (!isJsonObject(said)) return null;
  if (isJsonObject(said["entry"])) return said["entry"];
  if (isJsonObject(said["data"]) && isJsonObject(said["data"]["entry"])) {
    return said["data"]["entry"];
  }
  return null;
}

async function waitEntryAsync(
  source: Source,
  entry: JsonValue,
): Promise<
  { ok: true; entry: JsonValue } | { ok: false; code: string; message: string }
> {
  const id = isJsonObject(entry) && typeof entry["entry"] === "number" &&
      Number.isInteger(entry["entry"])
    ? entry["entry"]
    : null;
  if (id === null) return { ok: true, entry };
  try {
    const res = await queueWaitAsync(source.cwd, id, WAIT_SECS, false);
    const found = waitedEntry(res.said);
    if (found) return { ok: true, entry: found };
    const code = isJsonObject(res.said) && typeof res.said["error"] === "string"
      ? res.said["error"]
      : "aigit";
    const msg = isJsonObject(res.said) &&
        typeof res.said["message"] === "string" &&
        res.said["message"].trim().length > 0
      ? res.said["message"]
      : "aigit queue wait 没有给出队列条目";
    return { ok: false, code, message: msg };
  } catch (err) {
    if (err instanceof KitError) {
      return { ok: false, code: err.code, message: err.message };
    }
    return {
      ok: false,
      code: "aigit",
      message: err instanceof Error ? err.message : String(err),
    };
  }
}

/** 排进队的请求的结果。 */
export function settle(
  out: JsonObject,
  entry: JsonValue,
): [number, JsonObject] {
  const entryObj = isJsonObject(entry) ? entry : null;
  const state = entryObj && typeof entryObj["state"] === "string"
    ? entryObj["state"]
    : "";
  out["entry"] = entry;
  const detailObj = entryObj && isJsonObject(entryObj["detail"])
    ? entryObj["detail"]
    : null;
  const detail = (key: string): string =>
    detailObj && typeof detailObj[key] === "string" ? detailObj[key] : "";

  let message: string;
  switch (state) {
    case "landed":
      message = "落地了";
      break;
    case "noop":
      message = "主干上已经是这个内容，不用再落";
      break;
    case "waiting":
      message = `hook 说还要等：${detail("message")}`;
      break;
    case "queued":
      out["pending"] = true;
      message =
        `等了 ${WAIT_SECS} 秒还在队里（${state}），结果会随事件推到页面`;
      break;
    case "canceled":
      message = "被取消了";
      break;
    default: {
      const reason = entryObj && typeof entryObj["reason"] === "string"
        ? entryObj["reason"]
        : "";
      switch (reason) {
        case "conflict":
          message = "被拒：和主干冲突";
          break;
        case "hook":
          message = `被拒：hook 不放行。${detail("message")}`;
          break;
        case "missing":
          message = "被拒：主干上已经没有要撤回的那个提交了";
          break;
        case "error":
          message = `被拒：处理时出错（${detail("message")}）`;
          break;
        default:
          message = `被拒：${reason}`;
          break;
      }
      break;
    }
  }
  const ok = state === "landed" || state === "noop" || state === "waiting" ||
    state === "queued";
  out["ok"] = ok;
  if (!ok) {
    out["error"] = state === "canceled" ? "canceled" : "rejected";
  }
  out["message"] = message;
  return [200, out];
}

const VALID_OPS = new Set([
  "land",
  "retry",
  "cancel",
  "revert",
  "card",
  "card-stop",
  "card-continue",
  "card-say",
  "card-move",
  "message",
]);

/** 一次动手的结果：HTTP 状态码和回答。 */
export async function runActionAsync(
  source: Source,
  body: Uint8Array,
): Promise<[number, JsonObject]> {
  let req: JsonValue;
  try {
    req = JSON.parse(decoder.decode(body)) as JsonValue;
  } catch {
    return usage(
      "",
      '请求体要是一个 JSON 对象，比如 {"op":"land","change":…}',
    );
  }
  if (!isJsonObject(req)) {
    return usage(
      "",
      '请求体要是一个 JSON 对象，比如 {"op":"land","change":…}',
    );
  }
  const op = typeof req["op"] === "string" ? req["op"] : "";
  if (op === "tell") {
    return await runTellAsync(source, req);
  }
  if (!VALID_OPS.has(op)) {
    return usage(
      op,
      "op 要是 land、retry、cancel、revert、tell、card、card-stop、card-continue、card-say、card-move、message 中的一个",
    );
  }

  const out: JsonObject = {
    ok: false,
    op,
    command: null,
    answer: null,
    entry: null,
    pending: false,
    error: null,
    message: null,
  };

  let plan: Plan;
  try {
    if (op === "land") {
      plan = await planLandAsync(source, req);
    } else if (op === "retry" || op === "cancel") {
      plan = planEntryOp(op, req);
    } else if (op === "revert") {
      plan = planRevert(req);
    } else if (op === "card") {
      plan = planCard(req);
    } else if (op === "message") {
      plan = planMessage(req);
    } else {
      plan = planCardOrder(op.slice("card-".length), req);
    }
  } catch (err) {
    return usage(op, err instanceof Error ? err.message : String(err));
  }

  const input = plan.input !== null
    ? encoder.encode(JSON.stringify(plan.input))
    : undefined;
  out["command"] = plan.command;
  const res = await runAigitAsync(
    source.cwd,
    plan.args,
    input,
    source.timeoutMs,
  );
  if (!res.ok) return failed(out, "aigit", res.error);
  const ran = res.ran;
  out["answer"] = ran.value;

  if (!succeeded(ran)) {
    const valObj = isJsonObject(ran.value) ? ran.value : null;
    const code = valObj && typeof valObj["error"] === "string"
      ? valObj["error"]
      : "failed";
    let message = ranMessage(ran);
    if (
      message.length === 0 &&
      valObj &&
      typeof valObj["state"] === "string"
    ) {
      message = `没做成：第 ${String(valObj["entry"])} 号请求现在是 ${
        valObj["state"]
      }`;
      out["entry"] = ran.value;
    } else if (message.length === 0) {
      message = "退出码不是 0，没说原因";
    }
    return failed(out, code, message);
  }

  if (!plan.queued) {
    const valObj = isJsonObject(ran.value) ? ran.value : null;
    if (
      op.startsWith("card-") &&
      valObj &&
      isJsonObject(valObj["response"]) &&
      valObj["response"]["ok"] === false
    ) {
      const response = valObj["response"];
      const code = typeof response["error"] === "string"
        ? response["error"]
        : "failed";
      const msg = typeof response["message"] === "string"
        ? response["message"]
        : "对方拒绝了操作";
      return failed(out, code, msg);
    }
    out["ok"] = true;
    out["message"] = valObj ? fieldOrNull(valObj, "note") : null;
    const delivery = valObj && isJsonObject(valObj["delivery"])
      ? valObj["delivery"]
      : null;
    if (valObj?.["pending"] === true || delivery?.["pending"] === true) {
      out["pending"] = true;
      if (op === "message" || op === "card-say") {
        out["message"] = "留言已保存在本机，等待同步";
      } else if (op.startsWith("card-")) {
        out["message"] = "请求已发出，等待对方回复";
      }
    }
    return [200, out];
  }

  const waited = await waitEntryAsync(source, entryOf(ran.value));
  if (!waited.ok) return failed(out, waited.code, waited.message);
  return settle(out, waited.entry);
}
