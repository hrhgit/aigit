# 数据怎么存

提交、树和引用用 Git 保存，中心另用 Native store 保存索引、缓存、队列与事件。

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

每次落地在主干上加一个提交。只有 aigit 在落地时，历史是一条直线；`main` 分支上用 git 做的提交也会到主干上，两边都有新提交时主干上还有一个把它们接起来的合并提交。落地提交的说明是排入落地时给的 `message`，没给就用版本提交的标题（标题为空时用 `aigit: <前 8 位改动号>`）。一次落地带进来的这个目录自己的提交（这个版本有、主干和这个改动上次还算数的落地都没有、排除 `Aigit-Catch-Up` 并入提交）多于一个时，第一行照旧，正文按提交先后列出每个提交的标题（`- <标题>`）；只有一个或没有时不变。末尾写着它来自哪个版本、三段名字和标签：

```
Aigit-Change: 3f9a…
Aigit-Version: <版本的提交号>
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: codex/…
Aigit-Label: task=login
```

撤回一次落地也是主干上新加的一个提交（没给 `message` 时标题是“撤回：”加被撤回的那次落地提交自己的标题行；那一行为空时改用前 8 位改动号或落地提交前 12 位），末尾写 `Aigit-Revert: <那次落地的提交>` 及发起方的 `Aigit-Machine`、`Aigit-Agent`；退回到某个提交的撤回提交末尾写 `Aigit-Rollback: <目标提交>`、`Aigit-Rollback-Upto: <upto>`、这段里每次生效落地的 `Aigit-Revert: <落地提交>`，以及发起方的 `Aigit-Machine`、`Aigit-Agent`（见 `merge.md`）。

落地记录以落地提交为键，记录改动、版本、到达的第一父步和批内先后。一次合并带入的提交在同一步求值。仍生效的落地没有撤回记录，失效的落地记着撤回提交、步号和批内先后。两次落同一版分记两笔。位置索引按提交号记录主干可达提交的步号和第一父线标志，供合并基线、退回及主干核对使用。

每个第一父步比较观察前后的生效落地。已知版本按落地提交发 `landed` 和 `reverted`。以 `landed` 关闭的改动失去任意生效落地就重开，含待认落地。待认版本随后发布时，仍生效的每笔补发 `landed`。

水位 `trunk_main`、`trunk_step` 和事实在同一事务写。水位和 `last_main` 一致、步号有效时，主干前进就从水位和当时已知的版本接着算后续步；水位缺失、步号失效或主干改写，都从 git 主干全量重算。初始化从已有主干历史建索引，不补发历史事件。可信水位上的侧边合并只重排涉及的步。`changes` 的 `landings` 按主干顺序，详见 `../plugins/kernel-interface/reads.md`。

内核请求用位置索引找第一父分叉点。

2026-12-10 在 WSL 上用当时的 SQLite release 程序测量。主干从 100 步加到 10,000 步，第一父线上落后一步的普通基线合并耗时从 4.10 到 4.41 ms，纯 git 从 13.13 到 12.77 ms。纯 git 拒绝孤儿提交从 12.45 到 12.58 ms。200 个改动、每个有一笔落地，`changes` 加 `landings` 从 6.08 到 6.08 ms，纯 git 从 8.55 到 9.07 ms。两种读法都按最多 400 个改动一批查表。

**aigit 不看 `git replace`。** 它启动的每个 git 都带着 `GIT_NO_REPLACE_OBJECTS=1`，编在程序里的 git 库也关掉了替换。**标签**是一组“键=值”，内核只存、只展示，不解释，键不能空。标签、标题和落地说明都按写的原样记，不改写；内核只认提交说明最后一段里的 `Aigit-` 行。

## 数据目录 `.git/aigit/`

| 路径 | 归谁 | 存什么 |
|---|---|---|
| `state.db` | 内核 | AIGITDB2 日志与索引 |
| `state.db.lock` | 内核 | 保护换代期间的文件名，原地保留 |
| `state.db.<随机号>.compact` | 内核 | 回收期间的临时副本，换名成功后成为正式库 |
| `cli/state.db`（及 `-wal`/`-shm`） | 命令行 | 命令行记号 SQLite 库（见下节） |
| `queue.lock`、`refresh.lock` | 内核 | 队列写/主干推进锁、冲突重算锁 |
| `runner.lock`、`runner-selection.lock`、`runner-locks/<entry>.lock`、`branch.lock`、`event-locks/<编码>.event.lock` | 命令行 | 检查派发选择、条目检查、`main` 分支对齐和每个订阅者各自的投递锁。自动跟随按工作目录使用各自的 `aigit-work.lock` |
| `queue.log`、`plugin.log` | 命令行 | 排队的后台程序（含 `git maintenance`）与投递事件的后台程序日志，一行一条 JSON（超 1 MB 从头写），用 `aigit logs` 看 |
| `mainhook.json`（及 `.tmp`） | 命令行 | 主检出提交重放和自动跟随的写入记录。分支目录在自己的 git 目录用同格式的 `aigit-apply.json` |
| `tmp/` | 命令行 | 外调程序标准输入/输出/错误暂存（`hook-*`/`event-<编码>-<pid>`/`status-*`/`follow-*` 各带 `.in`/`.out`/`.err`，事件临时文件按订阅者隔离） |
| `hooks/pre-land`、`hooks/on-event`、`hooks/status` | 仓库 | 三个数据目录 hook 程序（不在工作目录里，改动碰不到） |
| `<插件名>/`（含 `<插件名>/status-snapshot.json`） | 各插件 | 各插件状态目录与[状态快照](../plugins/status.md#状态快照) |

## 内核 Native store（`.git/aigit/state.db`）

主记录和次级索引按字节排序，共用一棵 B+ 树。键的首字节标明索引，后面编码改动号、提交号或序号等查询条件。一次事务同时更新记录与索引，读取时固定已发布的根快照。见 [自研存储引擎](native-store.md)。

| 记录 | 查询所用的键 |
|---|---|
| 元数据 | 机器号、主干水位、合并规则标记等元数据名 |
| 改动与版本 | 改动号、开着的改动、目录号、版本提交与 `head` |
| 主干历史 | 提交号与步号，落地也可按改动号、版本号、撤回步查 |
| 事件 | 全局事件序号与改动号，另有跳过 `main_advanced` 的索引 |
| 队列与结论 | 条目号、仍在排的条目、改动、候选、撤回目标与退回范围，结论按提交和检查程序保存 |
| 冲突与缓存 | 冲突按两个改动查，合并与差异缓存按输入树查，并用时间索引裁剪 |

帧写完才发布，交出新事件号前先同步日志和已确认的字节位置。断电后保留连续通过校验的帧，尾部回退时给出原长度和保留长度。已确认范围损坏报 `db` 并保留原件。成功打开后照常按 Git 主干和目录现状恢复，见[合并与落地的恢复说明](merge.md)。

打开中心或运行 `aigit init` 时，若已存在的 `state.db` 格式不受支持，返回 `format` 并保留原文件。上次初始化留下的零字节文件可由 `aigit init` 继续建立。

## 命令行 SQLite（`.git/aigit/cli/state.db`）

命令行在键值表 `state(key TEXT PRIMARY KEY, value TEXT NOT NULL)` 中记录分支、投递和检查状态。SQLite 使用 WAL 模式，日志满 512 页时由写进程触发检查点。记录缺失时按下表处理。

| 键 | 记什么 | 没有或为空串时当什么 |
|---|---|---|
| `branch_seen:<分支>` | `<分支>` 上次和主干对齐时的提交 | 当成没对过，照分支和主干谁是谁的祖先重新判 |
| `branch_note` | `main` 分支和主干对不上时的状态 JSON | 当成没有警报；下次对齐若仍对不上再记一遍 |
| `event_seen:<插件>` | 已经交给 `<插件>` 的最后一条事件序号 | 当成刚登记的插件，从当前最新事件序号算起（不补历史） |
| `event_failed:<插件>` | `<插件>` 上次投递失败与退避重试状态 JSON | 当成没有失败，立刻照常尝试投递 |
| `hook_health:<程序>` | `pre-land` 检查程序的环境故障中心警报 JSON（`hooks/pre-land` 用 `hook_health:pre-land`；旧空名 `hook_health:` 视作没有） | 当成没有故障，下次问该检查程序时若仍坏会重新发现 |

清除 `branch_note`、`event_failed:<插件>`、`hook_health:<程序>` 时一律删行，不再写空字符串 `""`；`aigit plugin remove` 卸掉对应点（且仓库外不再配置）时同步删除 `event_seen:<插件>`、`event_failed:<插件>` 与 `hook_health:<程序>` 行。

目录跟随另用两张表，内容从 Git 和已接入的目录重新核对。`follow_target` 保存中心当前观察到的主干和轮次。`follow_dir` 按 `dir_id` 记录管理目录、已检查的轮次 `checked`、待处理的定向请求 `poke` 和暂缓原因。已检查可能表示受阻，是否真正追平仍要核对目录基线。确认时须匹配目标代数、轮次、目录身份及先前的 `checked` 和 `poke`。迟到的结果不能确认下一轮或清掉后来请求。表丢失时按现状重建，不能用调度记录裁定未完成的写盘操作。

## 配置与插件查找

**配置与插件查找。** 配置全部存在 git 配置里（共 22 项 `aigit.*`，均有默认值，完整清单及内核/命令行读取归属见 `../plugins/kernel-interface/README.md`）：内核读 `aigit.main`、`aigit.name`、`aigit.email`、`aigit.machineName`、`aigit.preLand` 5 项；命令行读 `aigit.hookTimeout`、`aigit.reaskAfter`、`aigit.queueAlarm`、`aigit.onEvent`、`aigit.eventTimeout`、`aigit.eventRetry`、`aigit.status`、`aigit.pluginStatusTimeout`、`aigit.pluginPath`、`aigit.<名字>.program`、`aigit.<名字>.registered`、`aigit.<名字>.events`、`aigit.follow`、`aigit.followCommand`、`aigit.followTimeout`、`aigit.mainHook`、`aigit.mainHookChained` 17 项。**hook** 是数据目录里的 `.git/aigit/hooks/{pre-land,on-event,status}`；**插件**是叫 `aigit-<名字>` 的程序，由命令行按 `aigit.<名字>.program` → `aigit.<名字>.registered` → `aigit.pluginPath` → `PATH` 四级查找，见 `plugins.md`。
