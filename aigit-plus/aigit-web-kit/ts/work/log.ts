// 改动的经过和落地提交的标题、文件（与 `aigit-web-kit/src/work/log.rs` 一致）。

import type { JsonObject, JsonValue } from "../kit/error.ts";
import type { Git } from "../kit/git.ts";

const MAX_FILES = 200;
const BATCH = 200;
const decoder = new TextDecoder();

export interface Landing {
  commit: string;
  time: number;
  /** 落的那一版是什么时候记下的，用来对上是哪次请求做的。 */
  made: number;
  agent: string | null;
}

export interface Change {
  title: string;
  machine: string | null;
  agent: string | null;
  start: number;
  /** 最后一次有动静，冲突的来去不算。 */
  last: number;
  open: boolean;
  /** 正和主干冲突的文件。 */
  conflict: string[] | null;
  conflicts: number;
  rejected: number;
  /** 版本提交 -> 记下它的时间。 */
  versions: Map<string, number>;
  landings: Landing[];
}

export function makeChange(start: number, open = true): Change {
  return {
    title: "",
    machine: null,
    agent: null,
    start,
    last: start,
    open,
    conflict: null,
    conflicts: 0,
    rejected: 0,
    versions: new Map(),
    landings: [],
  };
}

export class Changes {
  readonly all: Map<string, Change> = new Map();

  /** 早就结束的不再留着；还开着的一直留着。 */
  forgetBefore(since: number): void {
    for (const [id, c] of this.all) {
      if (!c.open && c.last < since) {
        this.all.delete(id);
      }
    }
  }

  landedCommits(): string[] {
    const out: string[] = [];
    for (const c of this.all.values()) {
      for (const l of c.landings) {
        out.push(l.commit);
      }
    }
    return out;
  }
}

/** 落地提交 -> 标题和文件。提交不会变，读过就留着。 */
export class Commits {
  private readonly cache: Map<string, JsonObject> = new Map();

  /** 同一提交可能同时来自落地历史和多张卡。先去重，再留下本轮仍需要的缓存。 */
  missing(wanted: Iterable<string>): string[] {
    const needed = new Set<string>(wanted);
    for (const id of [...this.cache.keys()]) {
      if (!needed.delete(id)) {
        this.cache.delete(id);
      }
    }
    return [...needed];
  }

  async loadAsync(git: Git, wanted: Iterable<string>): Promise<void> {
    const miss = this.missing(wanted);
    for (let i = 0; i < miss.length; i += BATCH) {
      const batch = miss.slice(i, i + BATCH);
      const args = [
        "log",
        "--no-walk=unsorted",
        "--ignore-missing",
        "--diff-merges=first-parent",
        "--name-only",
        "-z",
        "--format=%x1e%H%x1f%s%x1f",
        ...batch,
      ];
      try {
        const out = await git.runAsync(args);
        if (out.code === 0) {
          this.parse(decoder.decode(out.stdout));
        }
      } catch {
        continue;
      }
    }
  }

  parse(text: string): void {
    const records = text.split("\x1e");
    for (let i = 1; i < records.length; i++) {
      const rec = records[i]!;
      const p1 = rec.indexOf("\x1f");
      if (p1 < 0) continue;
      const p2 = rec.indexOf("\x1f", p1 + 1);
      if (p2 < 0) continue;
      const commit = rec.slice(0, p1);
      const subject = rec.slice(p1 + 1, p2);
      const rest = rec.slice(p2 + 1);
      const files = rest
        .split("\0")
        .map((f) => f.replace(/^\n+/, ""))
        .filter((f) => f.length > 0);
      const shown = files.slice(0, MAX_FILES);
      this.cache.set(commit, {
        subject,
        files: shown,
        files_total: files.length,
      });
    }
  }

  get(commit: string): JsonValue {
    return this.cache.get(commit) ?? null;
  }

  /** 仅供测试预填缓存。 */
  setForTest(commit: string, value: JsonObject): void {
    this.cache.set(commit, value);
  }
}
