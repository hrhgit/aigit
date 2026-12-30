// 统一的版本信息与顶层 `--version` / `-V`（可带 `--json` 与 `-C`）处理。

import type { JsonObject } from "./error.ts";
import { writeJsonLine, writeLine } from "./out.ts";

export interface BuildInfo {
  name: string;
  version: string;
  commit: string;
  dirty: boolean;
}

let currentBuild: BuildInfo = {
  name: "",
  version: "unknown",
  commit: "unknown",
  dirty: false,
};

/** 打包和源码热装在编译入口里注入版本、提交号和脏标志。 */
export function setBuildInfo(info: BuildInfo): void {
  currentBuild = { ...info };
}

export function getBuildInfo(defaultName: string): BuildInfo {
  return {
    name: currentBuild.name || defaultName,
    version: currentBuild.version || "unknown",
    commit: currentBuild.commit || "unknown",
    dirty: currentBuild.dirty,
  };
}

/** 给人看的格式：`<程序名> <版本> (<提交号前 8 位>[, dirty])`。 */
export function formatVersionText(info: BuildInfo): string {
  return info.dirty
    ? `${info.name} ${info.version} (${info.commit}, dirty)`
    : `${info.name} ${info.version} (${info.commit})`;
}

/** 给程序看的 JSON：`{"ok": true, "name", "version", "commit", "dirty"}`。 */
export function versionJson(info: BuildInfo): JsonObject {
  return {
    ok: true,
    name: info.name,
    version: info.version,
    commit: info.commit,
    dirty: info.dirty,
  };
}

/**
 * 命令行参数是否只是顶层 `--version` / `-V`（可带 `--json` 与 `-C <目录>`）。
 * 返回 `true` 表示输出 JSON，`false` 表示输出文本，`null` 表示不是查版本。
 */
export function parseVersionArgs(args: readonly string[]): boolean | null {
  let wantsVersion = false;
  let wantsJson = false;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i]!;
    if (arg === "--version" || arg === "-V") {
      wantsVersion = true;
    } else if (arg === "--json") {
      wantsJson = true;
    } else if (arg === "-C") {
      if (i + 1 >= args.length) return null;
      i++;
    } else if (arg.startsWith("-C") && arg.length > 2) {
      // `-C<dir>` / `-C=<dir>`
    } else {
      return null;
    }
  }
  return wantsVersion ? wantsJson : null;
}

/** 若是顶层查版本，直接输出并退出 0；否则返回 false 继续执行。 */
export function handleVersion(name: string, args: readonly string[]): boolean {
  const asJson = parseVersionArgs(args);
  if (asJson === null) return false;
  const info = getBuildInfo(name);
  if (asJson) {
    writeJsonLine(versionJson(info));
  } else {
    writeLine(formatVersionText(info));
  }
  Deno.exit(0);
}
