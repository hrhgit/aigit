// `aigit-web`：网页总览的命令行。

import {
  enabledSetting,
  formatPointKeys,
  formatRegistrationFromJson,
  settingsAnswer,
  settingsText,
} from "@aigit/web-kit/kit/aigit.ts";
import {
  type JsonObject,
  type JsonValue,
  KitError,
} from "@aigit/web-kit/kit/error.ts";
import { Git } from "@aigit/web-kit/kit/git.ts";
import { logBegin, logFailed } from "@aigit/web-kit/kit/log.ts";
import {
  writeJsonLine,
  writeLine,
  writeStderr,
} from "@aigit/web-kit/kit/out.ts";
import { handleVersion } from "@aigit/web-kit/kit/version.ts";
import { NAME, REGISTER_POINTS } from "./constants.ts";
import {
  install,
  serveAsync,
  startAsync,
  statusAsync,
  stopAsync,
  tickAsync,
  uninstallAsync,
} from "./server.ts";

const PROGRAM = "aigit-web";

type Cmd =
  | { kind: "install" }
  | { kind: "uninstall" }
  | { kind: "settings" }
  | { kind: "start" }
  | { kind: "stop" }
  | { kind: "status" }
  | { kind: "_tick" }
  | { kind: "_serve"; nonce: string };

interface ParsedCli {
  dir: string | null;
  json: boolean;
  help: string | null;
  cmd: Cmd | null;
}

function mainHelp(): string {
  const keys = formatPointKeys(REGISTER_POINTS);
  return [
    "网页总览：整个仓库的情况摆在一页上，有变化马上推给页面",
    "",
    "Usage: aigit-web [OPTIONS] <COMMAND>",
    "",
    "Commands:",
    `  install    登记到 ${keys}（不自动起服务）`,
    `  uninstall  停掉服务（如果在跑）并从 ${keys} 撤掉登记`,
    "  settings   列出可以设置的项（供 `aigit settings` 调用）",
    "  start      在后台起服务（每个仓库一个）",
    "  stop       停掉服务",
    "  status     服务在不在跑、地址、连着几个页面",
    "  help       Print this message or the help of the given subcommand(s)",
    "",
    "Options:",
    "  -C <DIR>   在指定目录里跑",
    "      --json 以 JSON 输出",
    "  -h, --help Print help",
    "  -V, --version Print version",
  ].join("\n");
}

function subcommandHelp(sub: string): string | null {
  const keys = formatPointKeys(REGISTER_POINTS);
  switch (sub) {
    case "install":
      return `登记到 ${keys}（不自动起服务）\n\nUsage: aigit-web install [OPTIONS]`;
    case "uninstall":
      return `停掉服务（如果在跑）并从 ${keys} 撤掉登记\n\nUsage: aigit-web uninstall [OPTIONS]`;
    case "settings":
      return "列出可以设置的项（供 `aigit settings` 调用）\n\nUsage: aigit-web settings [OPTIONS]";
    case "start":
      return "在后台起服务（每个仓库一个）\n\nUsage: aigit-web start [OPTIONS]";
    case "stop":
      return "停掉服务\n\nUsage: aigit-web stop [OPTIONS]";
    case "status":
      return "服务在不在跑、地址、连着几个页面\n\nUsage: aigit-web status [OPTIONS]";
    default:
      return null;
  }
}

function parseCli(args: readonly string[]): ParsedCli {
  let dir: string | null = null;
  let json = false;
  let wantHelp = false;
  let sub: string | null = null;
  let nonce = "";

  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--json") {
      json = true;
    } else if (arg === "-h" || arg === "--help") {
      wantHelp = true;
    } else if (arg === "-C") {
      if (i + 1 >= args.length) {
        throw new KitError("usage", "-C 后面要跟一个目录");
      }
      dir = args[++i]!;
    } else if (arg.startsWith("-C") && arg.length > 2) {
      dir = arg.startsWith("-C=") ? arg.slice(3) : arg.slice(2);
    } else if (sub === "_serve" && arg === "--nonce") {
      if (i + 1 >= args.length) {
        throw new KitError("usage", "--nonce 后面要跟一个值");
      }
      nonce = args[++i]!;
    } else if (sub === "_serve" && arg.startsWith("--nonce=")) {
      nonce = arg.slice("--nonce=".length);
    } else if (sub === null && !arg.startsWith("-")) {
      sub = arg;
    } else if (sub === "help" && !arg.startsWith("-")) {
      const h = subcommandHelp(arg);
      if (h) return { dir, json, help: h, cmd: null };
      throw new KitError("usage", `不认识的子命令：${arg}`);
    } else {
      throw new KitError("usage", `不认识的参数：${arg}`);
    }
  }

  if (wantHelp || sub === "help") {
    const h = sub && sub !== "help" ? subcommandHelp(sub) : mainHelp();
    return { dir, json, help: h ?? mainHelp(), cmd: null };
  }
  if (sub === null) {
    throw new KitError("usage", mainHelp());
  }

  let cmd: Cmd;
  switch (sub) {
    case "install":
      cmd = { kind: "install" };
      break;
    case "uninstall":
      cmd = { kind: "uninstall" };
      break;
    case "settings":
      cmd = { kind: "settings" };
      break;
    case "start":
      cmd = { kind: "start" };
      break;
    case "stop":
      cmd = { kind: "stop" };
      break;
    case "status":
      cmd = { kind: "status" };
      break;
    case "_tick":
      cmd = { kind: "_tick" };
      break;
    case "_serve":
      cmd = { kind: "_serve", nonce };
      break;
    default:
      throw new KitError("usage", `不认识的子命令：${sub}`);
  }
  return { dir, json, help: null, cmd };
}

function strOf(v: JsonValue | undefined): string {
  return typeof v === "string" ? v : "";
}

function statusText(r: JsonObject): string {
  const lines: string[] = [];
  if (r["running"] === true && r["starting"] === true) {
    lines.push(`aigit-web：正在启动（进程 ${String(r["pid"])}）`);
  } else if (r["running"] === true) {
    lines.push(
      `aigit-web：在跑，${strOf(r["url"])}（进程 ${String(r["pid"])}）`,
    );
    if (r["clients"] !== null && r["clients"] !== undefined) {
      lines.push(
        `  连着 ${String(r["clients"])} 个页面，推到第 ${
          String(r["seq"])
        } 个事件`,
      );
    }
  } else {
    lines.push("aigit-web：没在跑（aigit web start 起一个）");
  }
  if (r["installed"] !== true) {
    const reg = formatRegistrationFromJson(r["registration"] ?? null);
    if (reg) lines.push(`  登记：${reg}`);
  }
  if (Array.isArray(r["alarms"])) {
    for (const a of r["alarms"]) {
      if (a && typeof a === "object" && !Array.isArray(a)) {
        lines.push(`  [警报] ${strOf((a as JsonObject)["text"])}`);
      }
    }
  }
  return lines.join("\n");
}

function say(asJson: boolean, value: JsonObject, text: string): void {
  if (asJson) {
    writeJsonLine(value);
  } else {
    writeLine(text);
  }
}

async function dispatchAsync(cli: ParsedCli): Promise<void> {
  if (cli.help !== null) {
    writeLine(cli.help);
    return;
  }
  const cmd = cli.cmd!;
  if (cmd.kind === "settings") {
    const all = [
      enabledSetting(NAME, true, "网页总览，用 aigit web start 打开"),
    ];
    say(cli.json, settingsAnswer(all), settingsText(all));
    return;
  }

  const startDir = cli.dir ?? Deno.cwd();
  const git = Git.discover(startDir, false);
  const keys = formatPointKeys(REGISTER_POINTS);

  switch (cmd.kind) {
    case "install": {
      const r = install(git, startDir);
      const text = r["changed"] === true
        ? `aigit-web：已登记到 ${keys}（需要看网页总览时运行 aigit web start）`
        : `aigit-web：已经登记在 ${keys}`;
      say(cli.json, r, text);
      return;
    }
    case "uninstall": {
      const r = await uninstallAsync(git);
      const text = r["stopped"] === true
        ? `aigit-web：已停掉服务并从 ${keys} 撤掉登记`
        : r["changed"] === true
        ? `aigit-web：已从 ${keys} 撤掉登记`
        : `aigit-web：本来就没有登记在 ${keys}`;
      say(cli.json, r, text);
      return;
    }
    case "start": {
      const r = await startAsync(git, startDir);
      const text = r["started"] === true
        ? `aigit-web：起来了，打开 ${strOf(r["url"])}`
        : `aigit-web：已经在跑，打开 ${strOf(r["url"])}`;
      say(cli.json, r, text);
      return;
    }
    case "stop": {
      const r = await stopAsync(git);
      const text = r["stopped"] === true
        ? "aigit-web：停了"
        : "aigit-web：本来就没在跑";
      say(cli.json, r, text);
      return;
    }
    case "status": {
      const r = await statusAsync(git);
      say(cli.json, r, statusText(r));
      return;
    }
    case "_tick":
      await tickAsync(git, startDir);
      return;
    case "_serve":
      await serveAsync(git, startDir, cmd.nonce);
      return;
  }
}

export async function runMain(): Promise<void> {
  const args = Deno.args;
  logBegin(PROGRAM, args);
  handleVersion(PROGRAM, args);

  let wantsJson = args.includes("--json");
  try {
    const cli = parseCli(args);
    // 后台跑的命令出错只写到标准错误，没人读它的标准输出。
    wantsJson = cli.json && cli.cmd?.kind !== "_serve";
    await dispatchAsync(cli);
  } catch (err) {
    const kitErr = err instanceof KitError
      ? err
      : new KitError("io", err instanceof Error ? err.message : String(err));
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
