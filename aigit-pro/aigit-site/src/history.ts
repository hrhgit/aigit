// 共有主干只走第一父。版本的提交时间决定落地挂在哪次请求下。
// 与 `aigit-pro/aigit-site/src/history.rs` 对齐。

import { isJsonObject } from "@aigit/web-kit/kit/decode.ts";
import { cmpStr, isOid, type JsonValue } from "@aigit/web-kit/kit/error.ts";
import {
  type Git,
  gitOutRecords,
  gitOutText,
  trailers,
} from "@aigit/web-kit/kit/git.ts";
import {
  type Change,
  Changes,
  Commits,
  makeChange,
} from "@aigit/web-kit/work/mod.ts";
import type { Manifest } from "./manifest.ts";
import type { Machines } from "./sheets.ts";

const BATCH = 200;

interface CommitMeta {
  time: number;
  machine: string | null;
  agent: string | null;
  change: string | null;
  version: string | null;
}

function lastNonEmptyTrailer(body: string, key: string): string | null {
  const list = trailers(body, key);
  const last = list.length > 0 ? list[list.length - 1]! : "";
  return last.length > 0 ? last : null;
}

function parseCommitRecord(record: string): [string, CommitMeta] | null {
  const p1 = record.indexOf("\x1f");
  if (p1 < 0) return null;
  const p2 = record.indexOf("\x1f", p1 + 1);
  if (p2 < 0) return null;
  const id = record.slice(0, p1);
  const timeStr = record.slice(p1 + 1, p2);
  if (!/^-?\d+$/.test(timeStr)) return null;
  const time = Number(timeStr);
  if (!Number.isSafeInteger(time)) return null;
  const body = record.slice(p2 + 1);

  const rawMachine = lastNonEmptyTrailer(body, "Aigit-Machine");
  const machine = rawMachine !== null
    ? (rawMachine.trim().split(/\s+/)[0] || null)
    : null;
  const agent = lastNonEmptyTrailer(body, "Aigit-Agent");
  const change = lastNonEmptyTrailer(body, "Aigit-Change");
  const rawVersion = lastNonEmptyTrailer(body, "Aigit-Version");
  const version = rawVersion !== null && isOid(rawVersion) ? rawVersion : null;
  return [id, { time, machine, agent, change, version }];
}

function openTitle(info: JsonValue): string {
  if (!isJsonObject(info)) return "";
  const rawFiles = Array.isArray(info["files"]) ? info["files"] : [];
  const shown: string[] = [];
  for (let i = 0; i < rawFiles.length && i < 2; i++) {
    const f = rawFiles[i];
    if (typeof f === "string") shown.push(f);
  }
  let text = shown.join("、");
  const total = info["files_total"];
  if (typeof total === "number" && Number.isInteger(total) && total > 2) {
    text += ` 等 ${total} 个文件`;
  }
  return text;
}

export class History {
  private head: string | null = null;
  private line: string[] = [];
  private readonly metadata: Map<string, CommitMeta> = new Map();
  readonly commits: Commits = new Commits();

  private async loadAsync(repo: Git, ids: Iterable<string>): Promise<void> {
    const missingSet = new Set<string>();
    for (const id of ids) {
      if (!this.metadata.has(id)) missingSet.add(id);
    }
    const missing = [...missingSet].sort(cmpStr);
    for (let i = 0; i < missing.length; i += BATCH) {
      const batch = missing.slice(i, i + BATCH);
      const out = await repo.checkedAsync([
        "log",
        "--no-walk=unsorted",
        "--ignore-missing",
        "-z",
        "--format=%H%x1f%ct%x1f%B",
        ...batch,
      ]);
      for (const record of gitOutRecords(out)) {
        const parsed = parseCommitRecord(record);
        if (parsed) {
          this.metadata.set(parsed[0], parsed[1]);
        }
      }
    }
  }

  async readAsync(
    repo: Git,
    shared: string | null,
    since: number,
    machines: Machines,
  ): Promise<Changes> {
    if (this.head !== shared) {
      if (shared !== null) {
        const out = await repo.checkedAsync([
          "rev-list",
          "--first-parent",
          `--since=@${since}`,
          shared,
        ]);
        const text = gitOutText(out);
        this.line = text.length === 0 ? [] : text.split(/\r?\n/).reverse();
      } else {
        this.line = [];
      }
      await this.loadAsync(repo, this.line);
      this.head = shared;
    }
    this.line = this.line.filter((id) => {
      const meta = this.metadata.get(id);
      return meta !== undefined && meta.time >= since;
    });

    const open: string[] = [];
    for (const m of machines.active) {
      for (const cid of Object.keys(m.changes).sort(cmpStr)) {
        const latest = m.changes[cid]?.latest;
        if (latest) open.push(latest);
      }
    }
    const versions: string[] = [];
    for (const id of this.line) {
      const v = this.metadata.get(id)?.version;
      if (v) versions.push(v);
    }
    for (const v of open) {
      if (isOid(v)) versions.push(v);
    }
    await this.loadAsync(repo, versions);

    const cardCommits: string[] = [];
    for (const c of machines.cards) {
      if (isJsonObject(c) && Array.isArray(c["landed"])) {
        for (const item of c["landed"]) {
          if (typeof item === "string") cardCommits.push(item);
        }
      }
    }
    const wantedCommits: string[] = [
      ...this.line,
      ...open.filter((id) => this.metadata.has(id)),
      ...cardCommits,
    ];
    await this.commits.loadAsync(repo, wantedCommits);

    const changes = new Changes();
    for (const id of this.line) {
      this.recordLanding(changes, id, machines.forgotten);
    }
    for (const machine of machines.active) {
      this.recordOpen(changes, machine, machines.errors);
    }
    return changes;
  }

  private recordLanding(
    changes: Changes,
    id: string,
    forgotten: ReadonlySet<string>,
  ): void {
    const commit = this.metadata.get(id);
    if (!commit) return;
    const version = commit.version !== null
      ? (this.metadata.get(commit.version) ?? null)
      : null;
    const made = version !== null ? version.time : commit.time;
    let agent = commit.agent ?? version?.agent ?? null;
    let machine = commit.machine ?? version?.machine ?? null;
    // 旧落地仍在主干，别让共用整理把注销的机器补回名单。
    if (machine !== null && forgotten.has(machine)) {
      agent = null;
      machine = null;
    }
    const key = commit.change ?? id;
    let change: Change | undefined = changes.all.get(key);
    if (!change) {
      change = makeChange(made, false);
      const info = this.commits.get(id);
      if (isJsonObject(info) && typeof info["subject"] === "string") {
        change.title = info["subject"];
      }
      changes.all.set(key, change);
    }
    change.machine = machine ?? "";
    change.agent = agent;
    change.last = commit.time;
    if (commit.version !== null) {
      change.versions.set(commit.version, made);
    }
    change.landings.push({
      commit: id,
      time: commit.time,
      made,
      agent,
    });
  }

  private recordOpen(
    changes: Changes,
    machine: Manifest,
    errors: JsonValue[],
  ): void {
    for (const id of Object.keys(machine.changes).sort(cmpStr)) {
      const entry = machine.changes[id]!;
      const oid = entry.latest;
      const version = oid !== null ? (this.metadata.get(oid) ?? null) : null;
      let change = changes.all.get(id);
      if (!change) {
        change = makeChange(0, true);
        changes.all.set(id, change);
      }
      change.open = true;
      change.machine = machine.machine;
      if (oid !== null && version !== null) {
        change.title = openTitle(this.commits.get(oid));
        change.agent = version.agent;
        if (change.landings.length === 0) {
          change.start = version.time;
        }
        change.last = version.time;
        change.versions.set(oid, version.time);
      } else {
        errors.push({
          machine: machine.machine,
          what: machine.machine,
          message: `改动 ${id} 缺少版本提交`,
        });
      }
    }
  }
}
