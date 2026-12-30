// 跑 git：找仓库、读/写配置、快速解引用、批量查版本文件差异与日志切分。

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { isOid, KitError } from "./error.ts";
import { LOCATION_VARS, onPath } from "./exe.ts";

export const MAIN_REF = "refs/aigit/main";

const DISCOVERY_ENV_VARS = [
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_COMMON_DIR",
  "GIT_CONFIG_PARAMETERS",
  "GIT_CONFIG_COUNT",
];

const decoder = new TextDecoder();
const encoder = new TextEncoder();

export interface GitOut {
  code: number;
  stdout: Uint8Array;
  stderr: string;
}

export function gitOutText(out: GitOut): string {
  return decoder.decode(out.stdout).replace(/[\r\n\s]+$/, "");
}

export function gitOutRecords(out: GitOut): string[] {
  const result: string[] = [];
  let start = 0;
  for (let i = 0; i <= out.stdout.length; i++) {
    if (i === out.stdout.length || out.stdout[i] === 0) {
      if (i > start) {
        result.push(decoder.decode(out.stdout.subarray(start, i)));
      }
      start = i + 1;
    }
  }
  return result;
}

export function gitProgram(): string {
  if (Deno.build.os === "windows") {
    const launcher = onPath("git.exe");
    if (launcher) {
      const dir = path.dirname(launcher);
      if (path.basename(dir).toLowerCase() === "cmd") {
        const root = path.dirname(dir);
        for (const arch of ["mingw64", "clangarm64", "mingw32"]) {
          const real = path.join(root, arch, "bin", "git.exe");
          try {
            if (fs.statSync(real).isFile()) return real;
          } catch {
            // continue
          }
        }
      }
    }
  }
  return "git";
}

function cleanGitEnv(
  keepEnv: boolean,
  extra?: Record<string, string>,
): Record<string, string> {
  const env: Record<string, string> = { ...Deno.env.toObject() };
  if (!keepEnv) {
    for (const v of LOCATION_VARS) delete env[v];
    delete env["AIGIT_DIR"];
  }
  env["GIT_TERMINAL_PROMPT"] = "0";
  env["GIT_NO_REPLACE_OBJECTS"] = "1";
  if (extra) {
    for (const [k, v] of Object.entries(extra)) env[k] = v;
  }
  return env;
}

function normalizeGitPrintedPath(p: string): string {
  if (Deno.build.os !== "windows") return p;
  let stripped = p;
  if (stripped.startsWith("\\\\?\\UNC\\")) {
    stripped = `\\\\${stripped.slice("\\\\?\\UNC\\".length)}`;
  } else if (stripped.startsWith("\\\\?\\")) {
    stripped = stripped.slice("\\\\?\\".length);
  }
  return stripped.replaceAll("\\", "/");
}

function canonicalPath(p: string): string | null {
  try {
    return normalizeGitPrintedPath(Deno.realPathSync(p));
  } catch {
    return null;
  }
}

function runGitSync(
  cwd: string,
  args: readonly string[],
  keepEnv: boolean,
  input?: Uint8Array,
  extraEnv?: Record<string, string>,
): GitOut {
  const cmd = new Deno.Command(gitProgram(), {
    args: ["-c", "core.quotePath=false", ...args],
    cwd,
    env: cleanGitEnv(keepEnv, extraEnv),
    stdin: input ? "piped" : "null",
    stdout: "piped",
    stderr: "piped",
  });
  try {
    if (!input) {
      const out = cmd.outputSync();
      return {
        code: out.code,
        stdout: out.stdout,
        stderr: decoder.decode(out.stderr),
      };
    }
    const res = spawnSync(
      gitProgram(),
      ["-c", "core.quotePath=false", ...args],
      {
        cwd,
        env: cleanGitEnv(keepEnv, extraEnv),
        input,
        windowsHide: true,
      },
    );
    if (res.error) throw res.error;
    const stdout = res.stdout instanceof Uint8Array
      ? res.stdout
      : new Uint8Array(0);
    const stderr = res.stderr instanceof Uint8Array
      ? decoder.decode(res.stderr)
      : String(res.stderr ?? "");
    return {
      code: res.status ?? -1,
      stdout,
      stderr,
    };
  } catch (err) {
    throw new KitError(
      "git",
      `无法启动 git：${err instanceof Error ? err.message : String(err)}`,
    );
  }
}

async function runGitAsync(
  cwd: string,
  args: readonly string[],
  keepEnv: boolean,
  input?: Uint8Array,
  extraEnv?: Record<string, string>,
): Promise<GitOut> {
  const cmd = new Deno.Command(gitProgram(), {
    args: ["-c", "core.quotePath=false", ...args],
    cwd,
    env: cleanGitEnv(keepEnv, extraEnv),
    stdin: input ? "piped" : "null",
    stdout: "piped",
    stderr: "piped",
  });
  try {
    if (!input) {
      const out = await cmd.output();
      return {
        code: out.code,
        stdout: out.stdout,
        stderr: decoder.decode(out.stderr),
      };
    }
    const child = cmd.spawn();
    const writePromise = (async () => {
      const writer = child.stdin.getWriter();
      try {
        await writer.write(input);
      } catch {
        // 子进程提前关闭管道忽略
      } finally {
        try {
          await writer.close();
        } catch {
          // ignore
        }
      }
    })();
    const [out] = await Promise.all([child.output(), writePromise]);
    return {
      code: out.code,
      stdout: out.stdout,
      stderr: decoder.decode(out.stderr),
    };
  } catch (err) {
    throw new KitError(
      "git",
      `无法启动 git：${err instanceof Error ? err.message : String(err)}`,
    );
  }
}

export interface RepoDirs {
  worktree: string | null;
  gitDir: string;
  commonDir: string;
}

function isFile(p: string): boolean {
  try {
    return Deno.statSync(p).isFile;
  } catch {
    return false;
  }
}

function isDir(p: string): boolean {
  try {
    return Deno.statSync(p).isDirectory;
  } catch {
    return false;
  }
}

function isGitDirLayout(dir: string): boolean {
  return isFile(path.join(dir, "HEAD")) &&
    ((isDir(path.join(dir, "objects")) && isFile(path.join(dir, "config"))) ||
      isFile(path.join(dir, "commondir")));
}

function readCommonDir(gitdir: string): string | null {
  let raw = gitdir;
  const commonFile = path.join(gitdir, "commondir");
  try {
    const txt = Deno.readTextFileSync(commonFile).replace(/[\r\n]+$/, "");
    raw = path.resolve(gitdir, txt);
  } catch (err) {
    if (!(err instanceof Deno.errors.NotFound)) return null;
  }
  return canonicalPath(raw);
}

function configMentionsWorktree(cfgPath: string): boolean | null {
  try {
    const text = Deno.readTextFileSync(cfgPath);
    for (const line of text.split(/\r?\n/)) {
      const key = (line.split("=")[0] ?? "").trim().toLowerCase();
      if (key === "worktree") return true;
    }
    return false;
  } catch (err) {
    if (err instanceof Deno.errors.NotFound) return false;
    return null;
  }
}

function resolveWorktree(root: string, gitdir: string): RepoDirs | null {
  if (!isFile(path.join(gitdir, "HEAD"))) return null;
  const commonDir = readCommonDir(gitdir);
  if (!commonDir) return null;
  if (configMentionsWorktree(path.join(commonDir, "config")) !== false) {
    return null;
  }
  const wtCfg = path.join(gitdir, "config.worktree");
  if (isFile(wtCfg) && configMentionsWorktree(wtCfg) !== false) {
    return null;
  }
  const gitDir = canonicalPath(gitdir);
  if (!gitDir) return null;
  return { worktree: root, gitDir, commonDir };
}

function discoverFast(
  start: string,
): { kind: "found"; dirs: RepoDirs } | { kind: "not_repo" } | {
  kind: "ask_git";
} {
  if (
    Deno.env.get("GIT_DISCOVERY_ACROSS_FILESYSTEM") !== undefined ||
    Deno.env.get("GIT_CEILING_DIRECTORIES") !== undefined
  ) {
    return { kind: "ask_git" };
  }
  const canon = canonicalPath(start);
  if (!canon) return { kind: "ask_git" };
  let dir = isFile(canon) ? path.dirname(canon) : canon;
  while (true) {
    const dot = path.join(dir, ".git");
    try {
      const st = Deno.lstatSync(dot);
      if (st.isDirectory) {
        const found = resolveWorktree(dir, dot);
        return found ? { kind: "found", dirs: found } : { kind: "ask_git" };
      }
      if (st.isFile) {
        const txt = Deno.readTextFileSync(dot);
        if (!txt.startsWith("gitdir: ")) return { kind: "ask_git" };
        const raw = txt.slice("gitdir: ".length).replace(/[\r\n]+$/, "");
        const found = resolveWorktree(dir, path.resolve(dir, raw));
        return found ? { kind: "found", dirs: found } : { kind: "ask_git" };
      }
      return { kind: "ask_git" };
    } catch {
      if (isGitDirLayout(dir)) {
        const commonDir = readCommonDir(dir);
        const gitDir = canonicalPath(dir);
        if (commonDir && gitDir) {
          return {
            kind: "found",
            dirs: { worktree: null, gitDir, commonDir },
          };
        }
        return { kind: "ask_git" };
      }
    }
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  return { kind: "not_repo" };
}

export function discoverDirs(start: string, keepEnv = false): RepoDirs {
  const hasEnv = keepEnv &&
    DISCOVERY_ENV_VARS.some((k) => {
      const v = Deno.env.get(k);
      return v !== undefined && v !== "";
    });
  if (!hasEnv) {
    const fast = discoverFast(start);
    if (fast.kind === "found") return fast.dirs;
    if (fast.kind === "not_repo") {
      throw new KitError("not_a_repo", `${start} 不在 git 仓库里`);
    }
  }
  const out = runGitSync(
    start,
    [
      "rev-parse",
      "--path-format=absolute",
      "--show-toplevel",
      "--git-dir",
      "--git-common-dir",
    ],
    keepEnv,
  );
  if (out.code === 0) {
    const lines = gitOutText(out).split(/\r?\n/);
    if (lines.length >= 3 && lines[0] && lines[1] && lines[2]) {
      return {
        worktree: canonicalPath(lines[0]) ?? normalizeGitPrintedPath(lines[0]),
        gitDir: canonicalPath(lines[1]) ?? normalizeGitPrintedPath(lines[1]),
        commonDir: canonicalPath(lines[2]) ?? normalizeGitPrintedPath(lines[2]),
      };
    }
  }
  const bare = runGitSync(
    start,
    ["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir"],
    keepEnv,
  );
  if (bare.code !== 0) {
    throw new KitError(
      "not_a_repo",
      `${start} 不在 git 仓库里：${bare.stderr.trim()}`,
    );
  }
  const lines = gitOutText(bare).split(/\r?\n/);
  if (lines.length < 2 || !lines[0] || !lines[1]) {
    throw new KitError("not_a_repo", `${start} 不在 git 仓库里`);
  }
  return {
    worktree: null,
    gitDir: canonicalPath(lines[0]) ?? normalizeGitPrintedPath(lines[0]),
    commonDir: canonicalPath(lines[1]) ?? normalizeGitPrintedPath(lines[1]),
  };
}

export function lookupPackedRef(
  commonDir: string,
  name: string,
): string | null {
  try {
    const text = Deno.readTextFileSync(path.join(commonDir, "packed-refs"));
    for (const line of text.split(/\r?\n/)) {
      if (line.startsWith("#") || line.startsWith("^")) continue;
      const parts = line.trim().split(/\s+/);
      if (parts.length >= 2 && parts[1] === name && isOid(parts[0]!)) {
        return parts[0]!;
      }
    }
  } catch {
    // ignore
  }
  return null;
}

function resolveLooseOrPacked(
  gitDir: string,
  commonDir: string,
  name: string,
  depth: number,
): string | null {
  if (depth <= 0) return null;
  let raw: string | null = null;
  for (const base of [gitDir, commonDir]) {
    try {
      raw = Deno.readTextFileSync(path.join(base, name));
      break;
    } catch {
      // continue
    }
  }
  if (raw !== null) {
    const trimmed = raw.trim();
    if (trimmed.startsWith("ref:")) {
      return resolveLooseOrPacked(
        gitDir,
        commonDir,
        trimmed.slice(4).trim(),
        depth - 1,
      );
    }
    return isOid(trimmed) ? trimmed : null;
  }
  return lookupPackedRef(commonDir, name);
}

/** 与 `aigit_plugin_kit::git::split_log_records` 一致：按 `\x1e` 切分记录并跳过 git 添加的前导换行。 */
export function splitLogRecords(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.split("\x1e")) {
    const rec = raw.replace(/^\r?\n/, "");
    if (rec.length > 0) out.push(rec);
  }
  return out;
}

export class Git {
  readonly commonDir: string;
  readonly dataDir: string;
  readonly worktree: string | null;

  constructor(commonDir: string, worktree: string | null = null) {
    this.commonDir = commonDir;
    this.dataDir = path.join(commonDir, "aigit");
    this.worktree = worktree;
  }

  static discover(start: string, keepEnv = false): Git {
    const dirs = discoverDirs(start, keepEnv);
    return new Git(dirs.commonDir, dirs.worktree);
  }

  run(args: readonly string[], input?: Uint8Array): GitOut {
    return runGitSync(this.commonDir, args, false, input, {
      GIT_DIR: this.commonDir,
    });
  }

  runAsync(args: readonly string[], input?: Uint8Array): Promise<GitOut> {
    return runGitAsync(this.commonDir, args, false, input, {
      GIT_DIR: this.commonDir,
    });
  }

  checked(args: readonly string[]): GitOut {
    const out = this.run(args);
    if (out.code !== 0) {
      throw new KitError(
        "git",
        `git ${args.join(" ")} 失败：${out.stderr.trim()}`,
      );
    }
    return out;
  }

  async checkedAsync(
    args: readonly string[],
    input?: Uint8Array,
  ): Promise<GitOut> {
    const out = await this.runAsync(args, input);
    if (out.code !== 0) {
      throw new KitError(
        "git",
        `git ${args.join(" ")} 失败：${out.stderr.trim()}`,
      );
    }
    return out;
  }

  config(key: string): string | null {
    const out = this.run(["config", "--get", key]);
    if (out.code === 0) return gitOutText(out);
    if (out.code === 1) return null;
    throw new KitError(
      "config",
      `读取 git 配置 ${key} 失败：${out.stderr.trim()}`,
    );
  }

  configLocal(key: string): string | null {
    const out = this.run(["config", "--local", "--get", key]);
    if (out.code === 0) return gitOutText(out);
    if (out.code === 1) return null;
    throw new KitError(
      "config",
      `读取本地配置 ${key} 失败：${out.stderr.trim()}`,
    );
  }

  setLocalConfig(key: string, value: string): void {
    this.checked(["config", "--local", key, value]);
  }

  unsetLocalConfig(key: string): boolean {
    const out = this.run(["config", "--local", "--unset-all", key]);
    if (out.code === 0) return true;
    if (out.code === 5) return false;
    throw new KitError("config", `清理配置 ${key} 失败：${out.stderr.trim()}`);
  }

  configAll(key: string): string[] {
    const out = this.run(["config", "--null", "--get-all", key]);
    if (out.code === 0) return gitOutRecords(out);
    if (out.code === 1) return [];
    throw new KitError("config", `读取配置 ${key} 失败：${out.stderr.trim()}`);
  }

  configRegexpOpt(pattern: string): Array<[string, string | null]> {
    const out = this.run(["config", "--null", "--get-regexp", pattern]);
    if (out.code === 1) return [];
    if (out.code !== 0) {
      throw new KitError(
        "config",
        `读取配置 ${pattern} 失败：${out.stderr.trim()}`,
      );
    }
    const pairs: Array<[string, string | null]> = [];
    for (const rec of gitOutRecords(out)) {
      const nl = rec.indexOf("\n");
      if (nl < 0) {
        pairs.push([rec, null]);
      } else {
        pairs.push([rec.slice(0, nl), rec.slice(nl + 1)]);
      }
    }
    return pairs;
  }

  configRegexp(pattern: string): Array<[string, string]> {
    return this.configRegexpOpt(pattern).map(([k, v]) => [k, v ?? ""]);
  }

  resolveRefFast(name: string): string | null {
    if (isDir(path.join(this.commonDir, "reftable"))) {
      const out = this.run(["rev-parse", "--verify", "--quiet", name]);
      const id = gitOutText(out);
      return out.code === 0 && isOid(id) ? id : null;
    }
    return resolveLooseOrPacked(this.commonDir, this.commonDir, name, 8);
  }

  async commitAsync(name: string): Promise<string | null> {
    const out = await this.runAsync([
      "rev-parse",
      "--verify",
      "--quiet",
      `${name}^{commit}`,
    ]);
    const id = gitOutText(out);
    return out.code === 0 && id.length > 0 ? id : null;
  }

  mainCommitAsync(): Promise<string | null> {
    return this.commitAsync(MAIN_REF);
  }

  /** 一次读取多对 (commit, base) 的文件变化，与 Rust `Git::diff_names_batch` 输出完全一致。 */
  async diffNamesBatchAsync(
    versions: ReadonlyArray<[string, string]>,
    limit: number | null,
  ): Promise<Array<[string[], number]>> {
    if (versions.length === 0) return [];
    let inputStr = "";
    for (const [commit, base] of versions) {
      inputStr += `${commit} ${base}\n`;
    }
    const out = await this.checkedAsync(
      [
        "diff-tree",
        "--stdin",
        "--always",
        "--format=%x00%H",
        "--name-only",
        "--no-ext-diff",
        "--no-relative",
        "--no-renames",
        "-r",
        "-z",
      ],
      encoder.encode(inputStr),
    );
    const text = decoder.decode(out.stdout).replace(/^\0+/, "");
    const records = text.split("\0\0");
    const results: Array<[string[], number]> = [];
    for (let i = 0; i < versions.length; i++) {
      const [commit] = versions[i]!;
      const rawRec = records[i] ?? "";
      const fields = rawRec.endsWith("\0")
        ? rawRec.slice(0, -1).split("\0")
        : rawRec.split("\0");
      if (fields[0] !== commit) {
        throw new KitError("git", `版本 ${commit} 的文件差异缺失或顺序错误`);
      }
      const names: string[] = [];
      let total = 0;
      for (let j = 1; j < fields.length; j++) {
        let p = fields[j]!;
        if (limit === null || total < limit) {
          if (total === 0 && p.startsWith("\n")) {
            p = p.slice(1);
          }
          names.push(p);
        }
        total++;
      }
      results.push([names, total]);
    }
    return results;
  }
}
