// `aigit-site`：只读裸 Git 仓库，显示各台机器的工作记录。

import path from "node:path";
import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import {
  type JsonObject,
  KitError,
  toKitError,
} from "@aigit/web-kit/kit/error.ts";
import {
  BARE_LOG_DIR,
  logAbout,
  logBegin,
  logFailed,
  logFallback,
} from "@aigit/web-kit/kit/log.ts";
import {
  writeJsonLine,
  writeLine,
  writeStderr,
} from "@aigit/web-kit/kit/out.ts";
import { handleVersion } from "@aigit/web-kit/kit/version.ts";
import { type ListenAddr, parseListenAddr, serveSiteAsync } from "./server.ts";
import { Site } from "./site.ts";

const PROGRAM = "aigit-site";
const DEFAULT_LISTEN = "127.0.0.1:7172";

type Cmd =
  | { kind: "serve"; repository: string; listen: ListenAddr }
  | { kind: "work"; repository: string };

export interface ParsedCli {
  dir: string | null;
  json: boolean;
  help: string | null;
  cmd: Cmd | null;
}

function mainHelp(): string {
  return [
    "只读裸 Git 仓库，显示各台机器的工作记录",
    "",
    "Usage: aigit-site [OPTIONS] <COMMAND>",
    "",
    "Commands:",
    "  serve  在本机前台提供工作记录页",
    "  work   整理一次工作记录",
    "  help   Print this message or the help of the given subcommand(s)",
    "",
    "Options:",
    "  -C <DIR>      在指定目录里跑",
    "      --json    以 JSON 输出",
    "  -h, --help    Print help",
    "  -V, --version Print version",
  ].join("\n");
}

function subcommandHelp(sub: string): string | null {
  switch (sub) {
    case "serve":
      return [
        "在本机前台提供工作记录页",
        "",
        "Usage: aigit-site serve [OPTIONS] <REPOSITORY>",
        "",
        "Arguments:",
        "  <REPOSITORY>",
        "",
        "Options:",
        `      --listen <LISTEN>  [default: ${DEFAULT_LISTEN}]`,
        "  -C <DIR>               在指定目录里跑",
        "      --json             以 JSON 输出",
        "  -h, --help             Print help",
      ].join("\n");
    case "work":
      return [
        "整理一次工作记录",
        "",
        "Usage: aigit-site work [OPTIONS] <REPOSITORY>",
        "",
        "Arguments:",
        "  <REPOSITORY>",
        "",
        "Options:",
        "  -C <DIR>      在指定目录里跑",
        "      --json    以 JSON 输出",
        "  -h, --help    Print help",
      ].join("\n");
    default:
      return null;
  }
}

export function parseCli(args: readonly string[]): ParsedCli {
  let dir: string | null = null;
  let json = false;
  let wantHelp = false;
  let sub: string | null = null;
  let listenRaw = DEFAULT_LISTEN;
  let repository: string | null = null;
  let positionalOnly = false;

  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (!positionalOnly && arg === "--") {
      positionalOnly = true;
      continue;
    }
    if (!positionalOnly && arg === "--json") {
      json = true;
      continue;
    }
    if (!positionalOnly && (arg === "-h" || arg === "--help")) {
      wantHelp = true;
      continue;
    }
    if (!positionalOnly && arg === "-C") {
      if (i + 1 >= args.length) {
        throw new KitError("usage", "-C 后面要跟一个目录");
      }
      dir = args[++i]!;
      continue;
    }
    if (!positionalOnly && arg.startsWith("-C") && arg.length > 2) {
      dir = arg.startsWith("-C=") ? arg.slice(3) : arg.slice(2);
      continue;
    }
    if (!positionalOnly && sub === "serve" && arg === "--listen") {
      if (i + 1 >= args.length) {
        throw new KitError("usage", "--listen 后面要跟一个地址");
      }
      listenRaw = args[++i]!;
      continue;
    }
    if (!positionalOnly && sub === "serve" && arg.startsWith("--listen=")) {
      listenRaw = arg.slice("--listen=".length);
      continue;
    }
    if (!positionalOnly && arg.startsWith("-")) {
      throw new KitError("usage", `不认识的参数：${arg}`);
    }
    if (sub === null) {
      sub = arg;
      continue;
    }
    if (sub === "help") {
      const h = subcommandHelp(arg);
      if (h) return { dir, json, help: h, cmd: null };
      throw new KitError("usage", `不认识的子命令：${arg}`);
    }
    if (repository === null) {
      repository = arg;
      continue;
    }
    throw new KitError("usage", `多余的参数：${arg}`);
  }

  if (wantHelp || sub === "help") {
    const h = sub && sub !== "help" ? subcommandHelp(sub) : mainHelp();
    return { dir, json, help: h ?? mainHelp(), cmd: null };
  }
  if (sub === null) {
    throw new KitError("usage", mainHelp());
  }
  if (sub !== "serve" && sub !== "work") {
    throw new KitError("usage", `不认识的子命令：${sub}`);
  }
  if (repository === null) {
    throw new KitError("usage", `缺少必填参数 <REPOSITORY>`);
  }
  if (sub === "serve") {
    const listen = parseListenAddr(listenRaw);
    if (!listen) {
      throw new KitError("usage", `无效的监听地址：${listenRaw}`);
    }
    return {
      dir,
      json,
      help: null,
      cmd: { kind: "serve", repository, listen },
    };
  }
  return { dir, json, help: null, cmd: { kind: "work", repository } };
}

export function summary(view: JsonObject): string {
  const lines: string[] = [];
  const machines = Array.isArray(view["machines"]) ? view["machines"] : [];
  const sessions = Array.isArray(view["sessions"]) ? view["sessions"] : [];
  for (const machine of machines) {
    if (!isJsonObject(machine)) continue;
    const id = machine["machine"];
    const name = typeof machine["name"] === "string"
      ? machine["name"]
      : (typeof id === "string" ? id : "");
    lines.push(name);
    for (const session of sessions) {
      if (!isJsonObject(session) || session["machine"] !== id) continue;
      const title = typeof session["title"] === "string"
        ? session["title"]
        : (typeof session["session"] === "string" ? session["session"] : "");
      const count = Array.isArray(session["turns"])
        ? session["turns"].length
        : 0;
      const changes = Array.isArray(session["changes"])
        ? session["changes"].length
        : 0;
      lines.push(`  ${title}  ${count} 次请求，${changes} 个改动`);
    }
  }
  const errors = Array.isArray(view["errors"]) ? view["errors"] : [];
  for (const err of errors) {
    if (!isJsonObject(err)) continue;
    const m = JSON.stringify(err["machine"] ?? null);
    const msg = JSON.stringify(err["message"] ?? null);
    lines.push(`${m}：${msg}`);
  }
  if (lines.length === 0) return "还没有工作记录";
  return lines.join("\n");
}

async function dispatchAsync(cli: ParsedCli): Promise<void> {
  if (cli.help !== null) {
    writeLine(cli.help);
    return;
  }
  const cmd = cli.cmd!;
  const start = cli.dir !== null ? path.resolve(cli.dir) : Deno.cwd();
  const repoPath = path.resolve(start, cmd.repository);

  if (cmd.kind === "serve") {
    // 裸仓库没有中心，服务出的错记在仓库自己下面。
    logAbout(repoPath, null);
    logFallback(path.join(repoPath, BARE_LOG_DIR));
    const site = Site.open(repoPath);
    await serveSiteAsync(site, cmd.listen, cli.json);
    return;
  }
  const site = Site.open(repoPath);
  const view = await site.workAsync();
  if (cli.json) {
    writeJsonLine(view);
  } else {
    writeLine(summary(view));
  }
}

export async function runMain(): Promise<void> {
  const args = Deno.args;
  logBegin(PROGRAM, args);
  handleVersion(PROGRAM, args);

  let wantsJson = args.includes("--json");
  try {
    const cli = parseCli(args);
    wantsJson = cli.json;
    await dispatchAsync(cli);
  } catch (err) {
    const kitErr = toKitError(err, "io");
    logFailed(kitErr);
    if (wantsJson) {
      writeJsonLine(kitErr.toJson());
    } else {
      writeStderr(`${PROGRAM}：${kitErr.message}`);
    }
    Deno.exit(1);
  }
}

if (import.meta.main) {
  await runMain();
}
