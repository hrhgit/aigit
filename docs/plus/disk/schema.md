# `aigit-disk`：状态文件与固定 JSON 字段

所有给程序用的命令加 `--json` 输出固定 JSON（字段只加不改）。出错时统一经 `aigit-plugin-kit::Global::fail` 输出 `{"ok": false, "error": "<码>", "message": "…", "data": null}`。

## `<缓存>` 对象（`du`、`clean`、`clean -n` 共用）

```json
{
  "path": "/abs/target",
  "bytes": 0,
  "files": 0,
  "why": "tag",
  "pattern": "node_modules",
  "owner": "test",
  "written": 1796915000,
  "verdict": "clean",
  "reason": null,
  "pids": []
}
```

- `why`：`"tag"`（顶上有 `CACHEDIR.TAG`）、`"config"`（匹配 `aigit-disk.cache`）或 `"declared"`（匹配 `.aigit/files/cache`）。
- `pattern`：只在 `why == "config"` 时出现，给命中的配置写法。
- `owner` 在中心数据目录中给第一层目录名，共享编译结果给 `aigit-build-cache`。
- 共享编译结果有 `hits`（这一份的命中次数）。已测过的另有 `cost_ns`（生成这一份的工具实际用时，纳秒）。
- `written`：块内所有文件与目录（含根）修改时间的最大值（Unix 秒）。
- `verdict`：`"clean"` 或 `"keep"`。
- `reason` 固定词表：
  - `null`：可清（`verdict == "clean"`）；
  - `"recent"`：在 `aigit-disk.idle` 之内写过；
  - `"space_ok"`：空间够用，先留着；
  - `"held"`：所在工作目录被 `aigit hold` 占着；
  - `"worktree_busy"` 表示动手时工作目录锁正忙；
  - `"build_busy"` 表示编译结果的条目锁或组锁正忙；
  - `"link"`：缓存根是软链接，不动；
  - `"mount"`：块内挂着别的文件系统，不动；
  - `"worktree"`：块内包含本仓库的工作目录（等于缓存根或在其下方），不动；
  - `"locked"`：缓存所在工作目录被 Git 锁定；
  - `"changed"`：块在量完后有变化或无法复核；
  - `"private"`：块里有私密文件，`private_example` 给出一个相对工作目录的路径；
  - `"declaration_error"`：该工作目录的文件分类声明无法核对。
- `pids`：不再查进程，固定为空数组。

## 项目占用

`du`、`clean` 和 `status` 的 `project` 给出整仓占用 `bytes`、上限 `limit`、超额 `over` 和可用额度 `remaining`，单位为字节。`du` 现量。设了 `maxProjectSize` 时，`clean` 报清理后的估算，`-n` 报模拟值，`status` 用上次清理记录与当前配置计算。未统计或未设置上限的字段为 `null`，两者都没有时整个 `project` 为 `null`。设置了 `maxProjectSize` 时，`status` 还给出 `project.build_remaining`（共享编译可预留字节数）。刚启用、额度记录损坏或与当前设置不符时该值为 `null`。已发出的预留会减少这个数。

## `aigit disk du --json`

```json
{
  "ok": true,
  "dirs": [
    {
      "dir": "/abs",
      "branch": "aigit/x",
      "change": null,
      "held": false,
      "clean": true,
      "in_trunk": true,
      "tracked": {"bytes": 0, "files": 0},
      "caches": [],
      "generated": {"bytes": 0, "files": 0, "entries": [{"path": "/abs/.claude/settings.json", "bytes": 0, "files": 1, "pattern": ".claude/settings.json"}]},
      "ignored": {"bytes": 0, "files": 0, "top": [{"path": "/abs/.env", "bytes": 0}]},
      "untracked": {"bytes": 0, "files": 0}
    }
  ],
  "center": {"dir": "/abs/.git/aigit", "bytes": 0, "caches": []},
  "build": {"dir": "/abs/.git/aigit-build-cache/v1", "bytes": 0, "caches": []},
  "filesystems": [{"path": "/abs", "total": 0, "free": 0, "tight": false}],
  "totals": {"tracked": 0, "caches": 0, "generated": 0, "ignored": 0, "untracked": 0, "cleanable": 0},
  "skipped_procs": null,
  "notes": []
}
```

- `build.caches` 为按项识别的共享编译结果，`build.bytes` 是这些项的合计。该目录其余文件计入整仓。
- `dirs[].change` 来自 `aigit dirs --json`（没接进 aigit 是 `null`）；`clean` 是 `git --no-optional-locks status --porcelain` 为空；`in_trunk` 与 `prune` 共用“内容是否全在主干里”判定（含“并入主干”合并提交与主干后来再改的场景）。
- `dirs[].generated` 单列匹配 `aigit.generated` 或本工作目录绑定清单 `aigit-generated.json` 的被忽略条目（不含已认成缓存的部分）；`dirs[].ignored.top` 给最大的 5 项其它被忽略条目（不含缓存与生成物）。
- `skipped_procs`：不再查进程，固定为 `null`。`prune --json` 里的同名字段也一样。
- `notes`：给人看的提示，例如 WSL 且未设 `aigit-disk.maxSize` 时提醒设置。

## Mac 日常计量记录

`du` 和设置整仓上限后的 `clean`（含预演）在 `project.scan` 返回本轮计量信息。自动清理和手动实删有报告时，`disk/sweep.log` 同行写 `scan`。旧记录读不了、版本不支持或文件是链接时保留原件，改做完整计量，报告 `published=false`、`reused=0` 和 `error` 错误码。没有旧文件时正常建账。

| 字段 | 含义 |
| --- | --- |
| `generation`、`published` | 已写入的代数（从 1 开始），只读时为借用的代数或 0。本轮是否替换了记录 |
| `read`、`files_read` | 计入合计的固定目录层及直属非目录项数，含采用的预读。缓存与已合计的中心样本另计 |
| `prefetched`、`discarded`、`discarded_files` | 采用的预读层数，未采用的预读层数及其非目录项数。统计成功列举量时将丢弃量分别加回 |
| `verified`、`reused`、`corrected` | 参加核对的旧行数，核实后沿用和按当轮实测纠正的行数，后两者相加等于前者。`reused` 仍读了文件，与对账命令的免读口径不同 |
| `events`、`partial`、`rescan` | 收到的路径事件数、未等到历史结束标记的根数、整片重读的原因列表。程序只取已经送达的通知，列表为空也不保证所有变化都已送达 |

`disk/usage.json` 存本机路径、目录明细、各根的历史位置和代数。仅在清理锁内用权限 `0600` 的同目录临时文件一次替换，可重新计算。删除前的独立复核和 `status` 不读取这份文件。

## Mac 跨轮计量对账

`aigit disk compare [--rebuild] --json` 返回下表。两遍都量完但有差异时仍返回整份报告，退出码为 1。锁忙（`busy`）、版本不支持（`compare_format`）、读取变化的线程意外退出（`compare_failed`）或无法读取等执行错误用通常的错误对象。

| 字段 | 含义 |
| --- | --- |
| `ok`、`difference` | 一致时为 `true`、`null`。不一致时为 `false` 和首个差异。其 `kind` 为 `directory`、`plan`、`cache`、`cache_count` 或 `usage`，前三种附 `path`。目录差异另附两边的目录摘要（缺项为 `null`）和 `reported`，后者表示变化记录或范围缺口要求重查该处 |
| `generation`、`book_bytes`、`full_first` | 已发布的代数、本轮写入文件的长度和本轮是否先完整计量。未写时保留旧代数，长度和 `save` 为 `null` |
| `full`、`incremental` | 各有写账前项目 `bytes`、中心文件 `center_bytes`（未单列时为 `null`）、模拟清理后项目 `projected_bytes`、按判断顺序排列的 `plan`。每项是上面的缓存对象，另有 `exclusive` 表示该块单独计入的文件和目录字节，硬链接另算 |
| 两边的读取量 | `read`、`reused` 是固定内容列举和沿用的目录层数，`shared` 是读到含硬链接的层数。`files_read`、`files_saved` 为对应的非目录项数。另行发现和计量的缓存与中心合并样本不计入这组数 |
| 两边的变化依据 | `events` 是路径事件数，`alias_ids` 是不同的硬链接文件编号数。`rescan` 每项列 `root` 和整片重读的 `reason`。包括初次建账或强制重建 `cold`、根或历史变动 `root_or_history_changed`、`missing_root`、`unknown_mount`、`no_history`、`incomplete_history`、`stream_gap`、`ambiguous_path` 和 `hardlink` |
| 耗时 | 每项含经过的 `wall_us` 与处理器时间 `cpu_us`，单位为微秒。整遍计入本进程和已退出的子进程。两边各有 `cost` 及 `phases` 下的发现与缓存计量 `discovery`、变化查询 `journal`、整仓合计 `accounting` 和模拟清理 `planning`。顶层 `incremental_total` 加上读账 `load` 和实际写账 `save`，不含完整对照、两边比对和输出 |

先取得工作目录清单，然后同时发现缓存和查询变化。`discovery` 含取清单和子进程的时间。两个并行步骤分别记各自线程的 CPU，用时有重合，不能把各阶段耗时相加。整遍 `cost` 已含等两边完成的时间。

只有 `compare` 读写 `disk/compare.json`。私有记录含本机绝对路径、目录明细和各根的历史位置。持 `disk/compare.lock` 后读账，同目录临时文件改名替换。可重建，不承诺断电后仍有最新一代。

## `aigit disk clean [-n] [--now] [<工作目录>…] --json`

正常跑完：

```json
{
  "ok": true,
  "dry_run": false,
  "cleaned": [{"path": "/abs/target", "bytes": 0}],
  "kept": [],
  "failed": [{"path": "/abs/bad", "error": "…"}],
  "freed": 0,
  "tight": false,
  "exhausted": false
}
```

声明错误以工作目录为路径列在 `failed` 中，缓存保留。配置或仓库身份在处理中变化时，已处理项随 `busy: true` 一起返回。锁被另一圈拿着时（退出码 0）：

```json
{"ok": true, "busy": true}
```

常见错误码：`config`（配置非法）、`no_dir`（指定的工作目录不在本仓库里）。

## `aigit disk prune [-n] [--expire <时间>] [<目录>…] --json`

正常跑完（锁忙时与 `clean` 一样返回 `{"ok": true, "busy": true}`）：

```json
{
  "ok": true,
  "dry_run": false,
  "expire": "7d",
  "dirs": [
    {
      "dir": "/abs/wt-old",
      "branch": "aigit/wt-old",
      "pruned": true,
      "verdict": "prune",
      "reason": null,
      "message": "已删除（分支 aigit/wt-old 已保留，要找回可运行 git worktree add <目录> aigit/wt-old）",
      "freed": 16384,
      "written": 1796000000
    }
  ],
  "freed": 16384,
  "notes": []
}
```

- `dirs[]` 每个工作目录一条：`verdict` 为 `"prune"` / `"keep"` / `"failed"`；`pruned` 仅在真实删除成功时为 `true`（`-n` 预演为 `false`）；`message` 为给人看的一句话说明；按需附带 `written`、`ignored`、`unproven`、`change`；`unproven` 是 `ignored` 里缺少安全依据的生成物，每项 `{"path","why"}`，`why` 为 `"unrecorded"` / `"changed"` / `"not_file"`（见 `rules.md` 的“生成物的依据”）。
- `dirs[].reason` 固定词表：`null`（已删或 `-n` 可删）、`"main"`、`"locked"`、`"worktree"`（含嵌套工作目录或 `.git` 指向不符）、`"open_change"`、`"held"`、`"worktree_busy"`、`"cwd"`（当前命令就在里面）、`"dirty"`（含暂存未提交、进行中 git 操作及 `--skip-worktree`/`--assume-unchanged` 本地改写）、`"not_in_trunk"`、`"link"`（含工作目录根或缓存根为软链接）、`"mount"`、`"other_ignored"`、`"private"`（示例在 `ignored`）、`"changed"`（无法核对缓存内的文件）、`"declaration_error"`、`"generated_unproven"`（挡住的全是缺依据的生成物，含 `-n` 遇上次中断未恢复暂存）、`"recent"`、`"remove_failed"`。`notes` 另在中断恢复有无法安全放回的暂存文件时给出 `disk/preserved/` 下的找回路径。
- 常见错误码：`usage`（`--expire` 非法）、`config`（配置非法）、`no_dir`（指定目录不是本仓库工作目录）。

## `aigit disk status --json`

```json
{
  "ok": true,
  "installed": true,
  "registration": {"complete": true, "any": true, "present": ["aigit.onEvent", "aigit.status"], "missing": [], "fix": "aigit disk install"},
  "auto": {"on": true, "why": null},
  "last": {"time": 1796915000, "cleaned": 1, "freed": 16384},
  "caches": {"count": 2, "bytes": 32768},
  "free": [{"path": "/abs", "total": 0, "free": 0, "tight": false}],
  "alarms": [
    {"kind": "low_space", "text": "…", "since": 1796915000, "triggers": ["max_size"]},
    {"kind": "clean_failed", "dir": "/abs/wt", "text": "…", "since": 1796914000}
  ],
  "held": []
}
```

- 还没跑过一圈时 `last` 与 `caches` 为 `null`；`free` 退回查询仓库公共目录所在文件系统。
- `alarms[].text` 不带插件名（`aigit status` 转述时自动冠上 `aigit-disk：`）。`clean_failed` 对应缓存位于工作目录时带 `dir`，位于中心数据目录或整圈失败的那条不带 `dir`。
- `low_space.triggers` 列出仍触发警报的条件，`min_free` 表示磁盘可用空间低于线，`max_size` 表示缓存合计超额，`max_project_size` 表示项目总占用超额。正文按条件给出当前磁盘余量、缓存超额与上一圈占用观察的相对时间。
- `held` 固定为空数组 `[]`。

## 状态文件 `<数据目录>/disk/state.json`

用 `write_atomic` 原子写入，只存算不出来的事实（警报不落盘，由 `status` 现算）：

- `version`：格式号（当前 `1`）；
- `last`：上一圈开始时间 `time`、清掉块数 `cleaned`、释放字节 `freed`、结束时是否无可清仍紧 `exhausted`、剩余最大最多 5 块 `top_kept`（`path`、`bytes`、`reason`，给 `low_space` 警报正文用）；
- `project_bytes`（可选）记录上次清理后估算的整仓占用；
- `build_evictions` 记录这轮清掉的编译结果，键为路径，值表示上一轮是否也清过此项；
- `caches`：剩余缓存合计（`count`、`bytes`）；
- `filesystems`：缓存及仓库涉及的各文件系统代表路径列表（`[{"path": "…"}]`），供 `on-event` 与 `status` 现问剩余空间；
- `failures`：按路径记录的连续删除失败计数（`count`、`error`、`since`、可选 `dir`），连着 3 圈失败出 `clean_failed`，删成或不再算缓存时清除；
- `round_failure`（可选，正常跑完时不写出）：自动整圈连续失败记录（`count`、`error`、`since`、`time`），连着 3 圈失败出不带 `dir` 的 `clean_failed`，下一圈跑成后清除。

共享编译的余额在同目录 `build-budget.json`，含 `version`（1）、本机项目上限 `limit` 和可预留字节数 `remaining`。可选的 `request` 给出未能保存的相对路径 `entry`、所需 `bytes`、是否再次申请 `repeated` 和是否已留到下一轮 `carried`。详见[写入预留](rules.md#整仓预算和写入预留)。

## 清理日志与事件标记

`disk/sweep.log` 每次实跑 `clean` 或 `sweep` 追加一行 JSON。字段有 `time`（Unix 秒）、`trigger`（`clean`、`clean_now`、`sweep`、`event` 或 `pending`）、`status`、`cleaned`、`freed`（字节）、`kept`（按原因计数）、`failed`、`errors`（最多五条样例）和 `elapsed_ms`。后台进程的诊断输出仍写在同一文件。沿用公共日志截断，超过 1 MiB 时按整行保留末尾至多 512 KiB。

`disk/pending` 是合并后的待扫标记，在持锁的自动清理开始取样前删除。它不记录事件内容。
