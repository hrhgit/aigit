// 从裸仓库的引用整理工作记录。跨请求只在内存里留读过的对象和上一次结果。
// 与 `aigit-pro/aigit-site/src/lib.rs` 对齐。

import {
  type JsonObject,
  type JsonValue,
  KitError,
  nowSecs,
} from "@aigit/web-kit/kit/error.ts";
import { canonicalPath, Git, gitOutText } from "@aigit/web-kit/kit/git.ts";
import { buildWork, measureAsync } from "@aigit/web-kit/work/mod.ts";
import { History } from "./history.ts";
import { remoteMainRef, SITE_REF_ROOTS } from "./refs.ts";
import { Sheets } from "./sheets.ts";
import { RefWatch } from "./watch.ts";

function sameRefs(
  a: ReadonlyMap<string, string>,
  b: ReadonlyMap<string, string>,
): boolean {
  if (a.size !== b.size) return false;
  for (const [k, v] of a) {
    if (b.get(k) !== v) return false;
  }
  return true;
}

export class Site {
  readonly repo: Git;
  private watch: RefWatch = new RefWatch();
  private refs: Map<string, string> = new Map();
  private readonly sheets: Sheets = new Sheets();
  private readonly history: History = new History();
  private readonly distance: Map<string, JsonValue> = new Map();
  private view: JsonObject | null = null;
  rev = 0;

  private constructor(repo: Git) {
    this.repo = repo;
  }

  static open(repoPath: string): Site {
    const repo = Git.discover(repoPath, false);
    const canonInput = canonicalPath(repoPath);
    const canonCommon = canonicalPath(repo.commonDir);
    if (
      canonInput === null ||
      canonCommon === null ||
      canonInput !== canonCommon ||
      gitOutText(repo.checked(["rev-parse", "--is-bare-repository"])) !== "true"
    ) {
      throw new KitError("repository", "请指定裸 Git 仓库的目录");
    }
    return new Site(repo);
  }

  /** 只有页面连接或有人取总表时才调用。文件戳变了才问 Git，引用值变了才整理。 */
  async workAsync(): Promise<JsonObject> {
    if (this.view === null) {
      this.watch = new RefWatch(this.repo.commonDir, SITE_REF_ROOTS);
    }
    if (this.view === null || this.watch.changed()) {
      const current = await this.repo.listRefsManyAsync(SITE_REF_ROOTS);
      this.watch.addParents(this.repo.commonDir, current.keys());
      if (!sameRefs(current, this.refs) || this.view === null) {
        this.refs = current;
        this.view = await this.buildAsync();
        this.rev += 1;
      }
    }
    return this.view;
  }

  private async buildAsync(): Promise<JsonObject> {
    const now = nowSecs();
    const since = now - 14 * 86400;
    const machines = await this.sheets.readAsync(this.repo, this.refs);
    const branch = machines.active[0]?.branch ?? "main";
    const shared = this.refs.get(remoteMainRef(branch)) ?? null;
    const changes = await this.history.readAsync(
      this.repo,
      shared,
      since,
      machines,
    );
    await measureAsync(this.repo, machines.rows, shared, this.distance);
    return buildWork({
      now,
      since,
      repo: this.repo.commonDir,
      decisions: [],
      errors: machines.errors,
      localMachine: null,
      turns: null,
      cards: machines.cards,
      titles: null,
      reported: machines.reported,
      machines: machines.rows,
      machineNames: new Map(),
      shared,
      changes,
      commits: this.history.commits,
      unshared: [],
      distance: this.distance,
    });
  }
}
