# 数据怎么存

尽量用 git 自己的东西存，SQLite 只存 git 存不了的。

## git 对象与引用

**版本是一个普通的 git 提交。** 它的树是工作目录当时的完整内容，唯一的父提交是基线。标题是提交说明的第一行。名字的主人一段是提交的作者；机器、agent 两段和改动号、标签写在提交说明末尾（名字见 `names.md`）：

```
修登录超时

Aigit-Change: 3f9a…
Aigit-Previous: 81c0…
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: codex/…
Aigit-Label: task=login
```

所以用任何 git 工具看一个版本，看到的就是这个改动相对主干的全部差别。工作目录发的版本还写着 `Aigit-Previous`：这个目录上一次发的是哪一版（第一版没有这一行）。中心丢了版本时，靠它往回找这个目录发过、中心还有的那一版，见 `merge.md` 的“中断后怎么恢复与断电之后”。

中心使用 `refs/aigit/` 下四类保留引用（工作目录名字第一段不能与这四个重名，验收 #38）：

| 引用 | 存什么 |
|---|---|
| `refs/aigit/main` | 主干（不是分支，git 命令里可写 `aigit/main`） |
| `refs/aigit/v/<改动号>/<提交号>` | 改动发布的版本提交 |
| `refs/aigit/cand/<条目号>` | 排着的条目的当前候选提交（落地或结束时删） |
| `refs/aigit/abandoned/<备份提交>` | `aigit abandon` 放弃前留下的备份提交（工作目录这一边自己的引用，内核不读不写） |

**主干是中心自己的一个引用：`refs/aigit/main`。** 它不是分支，git 没法把它当分支检出，所以没有哪个目录的文件挂在它上面：推进主干只移动这一个引用，不用管任何目录里的文件。git 不给它记 reflog（仓库设了 `core.logAllRefUpdates=always` 时除外）；它到过哪些提交，落地记录里有。aigit 按确切的名字读它：同名的标签、`main~1` 这样的写法不会被当成主干；它要是个符号引用，命令拒绝（错误码 `bad_ref`）。

**`main` 分支是主干给 git 用的另一份。** 落地之后它跟上主干，在它上面用 git 做的提交进主干，见 `main-branch.md`。

建中心时主干从 `main` 分支现在的提交开始。`aigit init` 默认用运行它的那个目录所在的分支；HEAD 不在分支上，要用 `--main <分支>` 说明（否则报 `no_branch`）；说的分支不存在，不凭空建（`no_branch`），只有全新的空仓库才替它建第一个空提交；仓库里已经有一个叫 `aigit/main` 的分支时拒绝（`name`），它和主干在 git 里的简写重名。中心建好之后再跑 `init` 不换起点，`--main` 说了另一个分支就拒绝（`exists`）。

中心里没有主干引用时（旧版本建的，或者被人删了），第一条核对主干的命令照同样的办法建；只在没有时才建，两个程序同时建，后一个不会把主干挪回分支那里。引用和 `main` 分支都没有、或者 git 没建成，命令报 `no_main`（引用锁忙时 `data.detail` 带 git 原话，引用和分支均缺失时 `data` 为 `null`）。

## 主干提交说明行与落地事实

每次落地在主干上加一个提交。只有 aigit 在落地时，历史是一条直线；`main` 分支上用 git 做的提交也会到主干上，两边都有新提交时主干上还有一个把它们接起来的合并提交。落地提交的说明是排入落地时给的 `message`，没给就用版本提交的标题（`versions.title`；也空时回退 `aigit: <前 8 位改动号>`）。一次落地带进来的这个目录自己的提交（这个版本有、主干和这个改动上次还算数的落地都没有、排除 `Aigit-Catch-Up` 并入提交）多于一个时，第一行照旧，正文按提交先后列出每个提交的标题（`- <标题>`）；只有一个或没有时不变。末尾写着它来自哪个版本、三段名字和标签：

```
Aigit-Change: 3f9a…
Aigit-Version: <版本的提交号>
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: codex/…
Aigit-Label: task=login
```

撤回一次落地也是主干上新加的一个提交（没给 `message` 时标题是“撤回：”加被撤回的那次落地提交自己的标题行；那一行为空时改用前 8 位改动号或落地提交前 12 位），末尾写 `Aigit-Revert: <那次落地的提交>` 及发起方的 `Aigit-Machine`、`Aigit-Agent`；退回到某个提交的撤回提交末尾写 `Aigit-Rollback: <目标提交>`、`Aigit-Rollback-Upto: <upto>`、这段里每次生效落地的 `Aigit-Revert: <落地提交>`，以及发起方的 `Aigit-Machine`、`Aigit-Agent`（见 `merge.md`）。

`trunk_landings` 以落地提交为主键，记录改动、版本、到达的第一父步和批内先后。一次合并带入的提交在同一步求值。`reverted_by` 为空表示仍然生效，其余行记着撤回提交、步号和批内先后。两次落同一版分记两笔。`trunk_positions` 按 SHA 索引所有可达提交的步号和第一父线标志，供合并基线、退回及主干核对使用。

每个第一父步比较观察前后的生效落地。已知版本按落地提交发 `landed` 和 `reverted`。以 `landed` 关闭的改动失去任意生效落地就重开，含待认落地。待认版本随后发布时，仍生效的每笔补发 `landed`。

水位 `trunk_main`、`trunk_step` 和事实在同一事务写。水位和 `last_main` 一致、步号有效时，主干前进就从水位和当时已知的版本接着算后续步；水位缺失、步号失效或主干改写，都从 git 主干全量重算。新建中心包含主干已有历史，初次建表不发历史事件。可信水位上的侧边合并只重排涉及的步。`changes` 的 `landings` 按主干顺序，详见 `../plugins/kernel-interface/reads.md`。

内核请求用位置索引找第一父分叉点。

2026-12-10 在 WSL 上用 release 程序测量。主干从 100 步加到 10,000 步，第一父线上落后一步的普通基线合并耗时从 4.10 到 4.41 ms，纯 git 从 13.13 到 12.77 ms。纯 git 拒绝孤儿提交从 12.45 到 12.58 ms。200 个改动、每个有一笔落地，`changes` 加 `landings` 从 6.08 到 6.08 ms，纯 git 从 8.55 到 9.07 ms。两种读法都按最多 400 个改动一批查表。

发版、落地每次写多少 WAL 帧只在格式 2 时量过，当时还有行数计数器和旧表投影；格式 3 去掉了这两样，还没有重量。

**aigit 不看 `git replace`。** 它启动的每个 git 都带着 `GIT_NO_REPLACE_OBJECTS=1`，编在程序里的 git 库也关掉了替换。**标签**是一组“键=值”，内核只存、只展示，不解释，键不能空。标签、标题和落地说明都按写的原样记，不改写；内核只认提交说明最后一段里的 `Aigit-` 行。

## 数据目录 `.git/aigit/`

| 路径 | 归谁 | 存什么 |
|---|---|---|
| `state.db`（及 `-wal`/`-shm`） | 内核 | 内核 SQLite 库（12 张表，见下节） |
| `cli/state.db`（及 `-wal`/`-shm`） | 命令行 | 命令行记号 SQLite 库（见下节） |
| `queue.lock`、`refresh.lock` | 内核 | 队列写/主干推进锁、冲突重算锁 |
| `runner.lock`、`spread.lock`、`branch.lock`、`event.lock`、`event-locks/<编码>.event.lock` | 命令行 | 排队后台程序、铺主干、`main` 分支对齐的排他锁；事件投递由新版 `plugin run` 对 `event.lock` 持共享锁（与旧版 `plugin run` 和格式升级持排他锁互斥），各订阅者（含 `hooks/on-event`）在 `event-locks/<编码>.event.lock` 下各自排他 |
| `queue.log`、`plugin.log` | 命令行 | 排队的后台程序（含 `git maintenance`）与投递事件的后台程序日志（超 1 MB 从头写） |
| `mainhook.json`（及 `.tmp`） | 命令行 | 主检出提交重放和自动跟随的写入记录。分支目录在自己的 git 目录用同格式的 `aigit-apply.json` |
| `tmp/` | 命令行 | 外调程序标准输入/输出/错误暂存（`hook-*`/`event-<编码>-<pid>`/`status-*`/`follow-*` 各带 `.in`/`.out`/`.err`，事件临时文件按订阅者隔离） |
| `hooks/pre-land`、`hooks/on-event`、`hooks/status` | 仓库 | 三个数据目录 hook 程序（不在工作目录里，改动碰不到） |
| `<插件名>/`（含 `<插件名>/status.json`） | 各插件 | 各插件状态目录与 `aigit status` 原子状态文件 |
| `state.db.format1`、`state.db.format2`（及 `.tmp`） | 过渡升级 | 从格式 1 或 2 升级前的在线留底（满足删除条件后连同升级代码一起删） |

## 内核 SQLite（`.git/aigit/state.db`）

共 12 张表（另 `versions` 含 `UNIQUE(change_id, seq)`）：

| 表 | 存什么 | 显式索引 |
|---|---|---|
| `meta` | 内核自己的水位和配置键：`format`、`machine`、`last_main`、`trunk_main`、`trunk_step`、`merge_rules`、`events_durable` | 无 |
| `changes` | 改动索引，并入工作目录列（`time`、`machine`、`path`、`dir_id`、`git_dir`、`attached`，改动关了仍保留） | `changes_state(state)`、`origins_attached(machine, dir_id) WHERE attached=1`、`changes_dir(dir_id, created, id)`（按目录列改动，含已关的） |
| `versions` | 版本索引（`UNIQUE(change_id, seq)`） | `versions_head(head, change_id) WHERE head IS NOT NULL` |
| `trunk_positions` | 主干可达提交的位置 | 主键 `sha`、`trunk_positions_step(step)` |
| `trunk_landings` | 主干够得着的每笔落地与其撤回提交、步号和先后 | 主键 `main_commit`、`trunk_landings_change`、`trunk_landings_step`、部分索引 `trunk_landings_rev_step` |
| `events` | 全局递增序号事件流 | `events_change_kind(change_id, seq, kind)`、`events_non_main(seq, kind) WHERE kind<>'main_advanced'`、`events_change_non_main(change_id, seq, kind) WHERE kind<>'main_advanced'` |
| `conflicts` | 当前冲突 | `conflicts_b(b)` |
| `stale` | “冲突要重算”记号 | 无 |
| `queue` | 队列（合入落地、撤回和退回，只存未结束或四种结局） | `queue_active(id) WHERE outcome IS NULL`、`queue_change(change_id, id)`、`queue_candidate(candidate) WHERE candidate IS NOT NULL`、`queue_reverts(reverts) WHERE reverts IS NOT NULL`、`queue_rollback(target, upto) WHERE target IS NOT NULL` |
| `verdicts` | 检查结论，主键 `(by, commit_sha)`，存 `decision`/`message`/`paths`/`auto`/`infra`/`time` | `verdicts_commit(commit_sha)` |
| `merges` | 三方合并缓存，主键含合并规则指纹 | `merges_time(time)` |
| `diffs` | 树差异缓存 | `diffs_time(time)` |

排除 `main_advanced` 时，`op: "events"` 按改动读用 `UNION ALL` 走部分索引 `events_change_non_main`（`op: "changes"` 按 `ids` 读直接走该索引或分块 `IN`），全局排除走 `events_non_main`；不排除时走 `events_change_kind`。`merges` 与 `diffs` 缓存丢了可重算，超过 2 天或 5 万条时在冲突重算写完后用短事务裁剪：每表先删最多 2000 条过期行，再按删完过期行后的超量数删最多 2000 条最旧行（单表一次最多删 4000 行；`merges` 命中距上次记时间超一小时刷新 `time`，`diffs` 按写入时间）。

## 命令行 SQLite（`.git/aigit/cli/state.db`）

只有一张键值表 `state(key TEXT PRIMARY KEY, value TEXT NOT NULL)`，存命令行自己的记号。删掉或断电丢了最后几次写，命令行都能接着干，不靠它做事实依据：

| 键 | 记什么 | 没有或为空串时当什么 |
|---|---|---|
| `branch_seen:<分支>` | `<分支>` 上次和主干对齐时的提交 | 当成没对过，照分支和主干谁是谁的祖先重新判 |
| `branch_note` | `main` 分支和主干对不上时的状态 JSON | 当成没有警报；下次对齐若仍对不上再记一遍 |
| `event_seen:<插件>` | 已经交给 `<插件>` 的最后一条事件序号 | 当成刚登记的插件，从当前最新事件序号算起（不补历史） |
| `event_failed:<插件>` | `<插件>` 上次投递失败与退避重试状态 JSON | 当成没有失败，立刻照常尝试投递 |
| `spread_seen` | 最近一次已铺到空闲工作目录的主干提交 | 当成没铺过，按当前主干重铺一遍 |
| `hook_health:<程序>` | `pre-land` 检查程序的环境故障中心警报 JSON（`hooks/pre-land` 用 `hook_health:pre-land`；旧空名 `hook_health:` 视作没有） | 当成没有故障，下次问该检查程序时若仍坏会重新发现 |

清除 `branch_note`、`event_failed:<插件>`、`hook_health:<程序>` 时一律删行，不再写空字符串 `""`；`aigit plugin remove` 卸掉对应点（且仓库外不再配置）时同步删除 `event_seen:<插件>`、`event_failed:<插件>` 与 `hook_health:<程序>` 行。

## 格式号、WAL 与配置

**格式号与兼容。** 数据目录的格式号记在 `meta["format"]` 里，现在是 `"3"`（2026-12-10 定的：去掉了给格式 2 旧程序投影的 `landings`、`reverted` 两张表、行数计数器和 `trunk_guard`，格式 2 的程序打不开格式 3 的中心；以后再有旧程序不能读的改动才提）。打开中心和 `aigit init`（不带 `--upgrade`）遇到已有的 `state.db` 时，先在不改日志方式的前提下核对格式号，不是 `"3"` 或缺少 `meta` 表就拒绝（错误码 `format`，`Store::open_with` 与 `Store::init` 统一报 `format`，`init` 仍对无任何表的空库放行重建；真正损坏的非 SQLite 文件仍报 `db`）：是 `"1"` 或 `"2"` 时提示用 `aigit init --upgrade` 升级（预演加 `--dry-run`）。升级的过渡代码放在 `crates/aigit-core/src/store/upgrade/` 与 `crates/aigit/src/upgrade/`，两种起点共用最后一段（建新表、按 git 主干全量重算落地事实、落地时间从旧 `landings` 表带过来、写格式号）。重算对着旧表给读者看过的样子补发差出来的 `landed`/`reverted` 事件（可能重开改动），冲突全标成要重算，`events_durable` 跟着推进；提交后删掉它结算了的队列条目的候选引用。从格式 1 起拿全锁确认队列无排着的条目、在线留底到 `state.db.format1`、抄命令行记号进 `cli/state.db`、单事务改内核库并逐笔核对主干；从格式 2 起拿全锁、留底到 `state.db.format2`、单事务删格式 2 自己的 `rows_*` 触发器和挂在删掉的表上的触发器（别的留着）、删 `rows_*`/`trunk_guard` 记号、去掉 `queue.intent`、删旧表后在库里记的 `last_main` 上重算（格式 2 的事实本来每次打开都从 git 重算，旧表不是依据），主干在那之后又挪过的不拒绝，升级收尾时照普通核对跟上去（和别的命令一样，可能顺带落下排队里的条目），`last_main` 已被 git 清掉的从主干引用重算；两种都撤旧 `reference-transaction` 钩子并清废弃配置。`--dry-run` 在内存里的库副本上真跑一遍升级再扔掉，真升级会失败的地方它也失败，且在动留底、钩子和配置之前。删除条件：`/srv/aigit` 换上格式 3、之后出过一个稳定包，连同测试和样本一起删。以后确需加兼容旧格式的过渡代码时，集中放在对应包的 `compat.rs` 里并在注释里写明删除条件。

**WAL 与表结构号。** 库用 WAL 模式打开，最后一个关库的进程不并日志、不删日志；日志攒到 64 页时由写的进程并进去。`init` 把 `SCHEMA` 的结构号记入 `PRAGMA user_version`。打开中心时若结构号不同，就检查所需的表和索引，按需补齐；补建了缺的 `trunk_landings`/`trunk_positions` 时同时清掉 `trunk_main`/`trunk_step` 水位，下次从 git 全量重算。只读请求保留库中原有的 `user_version`。

**配置与插件查找。** 配置全部存在 git 配置里（共 22 项 `aigit.*`，均有默认值，完整清单及内核/命令行读取归属见 `../plugins/kernel-interface/README.md`）：内核读 `aigit.main`、`aigit.name`、`aigit.email`、`aigit.machineName`、`aigit.preLand` 5 项；命令行读 `aigit.hookTimeout`、`aigit.reaskAfter`、`aigit.queueAlarm`、`aigit.onEvent`、`aigit.eventTimeout`、`aigit.eventRetry`、`aigit.status`、`aigit.pluginStatusTimeout`、`aigit.pluginPath`、`aigit.<名字>.program`、`aigit.<名字>.registered`、`aigit.<名字>.events`、`aigit.follow`、`aigit.followCommand`、`aigit.followTimeout`、`aigit.mainHook`、`aigit.mainHookChained` 17 项。**hook** 是数据目录里的 `.git/aigit/hooks/{pre-land,on-event,status}`；**插件**是叫 `aigit-<名字>` 的程序，由命令行按 `aigit.<名字>.program` → `aigit.<名字>.registered` → `aigit.pluginPath` → `PATH` 四级查找，见 `plugins.md`。
