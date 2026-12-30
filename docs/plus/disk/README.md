# `aigit-disk`：把工作目录里能还的空间还回去

> 已实现：`install`/`uninstall`、`du`、`clean`（手动与自动）、`prune`（手动回收整个工作目录）、`status` 与两条警报；`dedup` 尚未实现且不留空壳命令。不改内核，只用现有 git 与 aigit 接口。

并行越多，工作目录越多。git 的工作目录之间只共用 `.git`：检出的文件、装的依赖、构建输出各存各的，也没有谁知道哪个目录已经没人用了。这个插件只管一件事：**把工作目录里不丢东西就能还回去的空间还回去，并让占用看得见。** 不丢东西的还法有三种：能重新生成的，没人用时删掉（`clean`，已做）；整个目录的内容都已经在主干里的，删掉整个目录（`prune`，已做）；内容相同的，只存一份（`dedup`，未做）。

只需回收测试留下的进程和临时文件时，使用 [`aigit test exec -- cargo test`](../test.md) 等测试命令即可，无需启用自动磁盘清理。

## 各篇

| 篇 | 讲什么 |
|---|---|
| `README.md` | 总览、命令与配置表、现状与决定记录 |
| `rules.md` | 清什么、缓存使用判断、一圈循环、脱开后台跑、删法、删整个工作目录（`prune`）、问不出进程的系统、未实现项、规则在猜的地方、不做的 |
| `schema.md` | 状态文件 `state.json`、`du`/`clean`/`prune`/`status` 的固定 JSON 字段、警报与 `reason` 词表 |
| `perf.md` | 开发机初测、20 工作目录 / 20 万文件重度实测、门槛判断进程数与耗时、要测的情况 |

## git 缺的，aigit 有的

| git 缺的 | aigit 手里有的 |
|---|---|
| 不知道一个目录什么时候没人用了，清理靠人（`git worktree remove`、`prune`） | 每个目录有没有改动在做（`aigit dirs`），有没有工具正在里面跑（`aigit hold`） |
| 把被忽略的文件一律当成能丢的：`git worktree remove` 连目录里的 `.env` 一起删，不问（2.56 上试过）；`git clean -X` 也是 | 被忽略的文件不在任何版本里，弄没了找不回来，aigit 不悄悄动它（`../../core/workdir.md` 并入时的检查） |
| 工作目录之间不共用内容 | 知道全部工作目录在哪，可以横着比 |

git 的邮件列表上提过给忽略规则加一种“忽略但要留着”的写法（<https://lore.kernel.org/git/xmqqsf3nl2b3.fsf@gitster.g/>），本机的 git 2.56 里没有。它进了正式版以后，“清什么”就照它：被忽略、又没标成要留着的，才算能丢。

## 看：`aigit disk du`

每个工作目录（`git worktree list` 里的全部，含主检出；跳过裸仓库与盘上已消失的目录）分五块报大小：检出的文件、缓存、生成物（来自本工作目录绑定清单 `aigit-generated.json` 或匹配 `aigit.generated`）、其它被忽略的、没人管的（没跟踪也没忽略）。同时报这个目录有没有改动在做、有没有被 `hold` 占着、工作区干不干净、内容是不是全在主干里（与 `prune` 共用同一判定，允许“并入主干”合并提交）；每块缓存凭什么认它是缓存、最后一次被写是什么时候、现在清不清得了、清不了是为什么（被占着，或者是哪个进程）。再加中心的数据目录（`<git 公共目录>/aigit`，别的插件的缓存也在里面）和各个文件系统的剩余空间。`du`、`clean -n`、自动的一圈共用同一套找、量、判断逻辑。

派活的一方可以拿它找“内容全在主干里、没人在用”的目录接着用，不新建：构建输出认路径，换一个目录不能用，同一个目录接着用就一直有效，省盘，也省一次冷构建。插件只给事实；派给谁不归它管（派活在 aigit 外面）。

中心里的共用缓存平时保留，空间紧或执行 `clean --now` 时才回收。插件用 `CACHEDIR.TAG` 的第二行 `# aigit-disk: shared` 标记这类缓存，详见[清理规则](rules.md#清什么)。

工作目录可用 [文件分类声明](../files.md) 登记额外的缓存目录和私密文件。块内有声明为私密的文件时整块保留；带缓存标记的目录里没声明的手写文件仍会随之删除，直接跑 `cargo clean` 也会删除构建目录里的手写文件。

## 命令、`status` 和配置

| 命令 | 做什么 |
|---|---|
| `aigit disk install` / `uninstall` | 登记、撤掉 `aigit.onEvent` 和 `aigit.status`、`aigit.daemon.disk`（经 `aigit plugin add disk --on-event --events version --events landed --events closed --events dir_connected --status`），别的不改 |
| `aigit disk du [-v\|--verbose] [--json]` | 现在量一遍各工作目录、缓存与中心数据目录，见“看”（进程表部分缺项时，默认文本不出声，`-v`/`--verbose` 与 `--json` 会给出数量；整表无法读取时会说明） |
| `aigit disk clean [-n] [--now] [<工作目录>…] [--json]` | 现在清一圈，规则和自动的一样。`-n`（`--dry-run`）不拿锁、不清空 `trash/`、不动手、不写状态，按“假如清掉了”往下算线；`--now` 不等 `idle`，此刻没人在用的都清；给 `<工作目录>…` 时只动这些目录里的缓存，别的照量、照报 |
| `aigit disk prune [-n] [--expire <时间>] [-v\|--verbose] [<目录>…] [--json]` | 只手动：回收满足 6 条安全条件的整个工作目录（先清缓存再 `git worktree remove`，不加 `--force`，分支留着并提示可用 `git worktree add` 找回）。`-n` 只列会删哪些、为什么留哪些，不拿锁不动手；`--expire` 收 `now` 或 `7d`/`24h` 等，不给读 `aigit-disk.pruneExpire` |
| `aigit disk status [--json]` | 严格只读：不扫目录、不建目录、不建锁、不写文件，读上一圈记下的数并现算警报与剩余空间 |

`aigit-disk sweep` 是内部命令（`--help` 中隐藏），由 `on-event` 在通过门槛后脱开拉起执行一圈自动清理，跑完即退出。

| 警报 `kind` | 什么时候 | 什么时候撤 |
|---|---|---|
| `low_space` | 上一圈结束时仍紧且无可清（`exhausted`），并且此刻现算依然空间紧。正文给出剩多少、线是多少、最大的几块各是什么、为什么没动；`since` 用上一圈开始时间 | 此刻空间回到线以内（现算自动撤） |
| `clean_failed` | 同一块缓存连着 3 圈删不掉（比如没有权限，在工作目录里的带 `dir`），或自动整圈连着 3 圈失败（不带 `dir`） | 删掉了或不再算缓存；整圈失败的在下一圈跑成后撤 |

| 配置 | 默认 | 管什么 |
|---|---|---|
| `aigit-disk.auto` | `true` | 有事件时自动清；`false` 时只在手动运行 `clean` 时清 |
| `aigit-disk.cache` | 没有 | 另外当成缓存的被忽略目录，可以写多条，写法和 `.gitignore` 的一行一样（比如 `node_modules`） |
| `aigit-disk.idle` | `0`（秒） | 写入时间宽限；默认不等写入变旧，按进程实际占用判断。进程表不可用时，普通 `clean` 要求显式设为正数 |
| `aigit-disk.interval` | `600`（秒） | 整数秒，普通事件两圈之间至少隔多久；`closed` 和 `landed` 不等，失败后仍按此间隔重试 |
| `aigit-disk.minFree` | `2%` | 剩余空间的线，支持百分数（如 `2%`）或大小（`k`/`m`/`g`，1024 进制，如 `20g`） |
| `aigit-disk.maxSize` | 不设 | 缓存合计的线，大小写法同上 |
| `aigit-disk.pruneExpire` | `7d` | 目录多久没人碰才能整个删，支持 `now` 或 `s`/`m`/`h`/`d`/`w` 时长 |
| `aigit.generated` | 没有 | 插件公共约定（见 `../../plugins/conventions.md`）：用户或其它工具声明的被忽略、可重生成路径，可写多条；`du` 合并本目录绑定清单 `aigit-generated.json` 单列成“生成物”，`prune` 删整个目录时按清单和证据根核实后才跟着删（见 `rules.md` 的“生成物的依据”），平时 `clean` 不动 |

配置写错时一律返回错误码 `config` 并指出键名和非法值，不悄悄退回默认值。

## 要内核知道的

没有。用到的都是现成的：`git worktree list --porcelain -z`，`git ls-files --others --ignored --exclude-standard --directory -z`，`aigit dirs --json`，`aigit -C <目录> hold --list --json`，事件订阅，`status` 的警报出口，外部命令。插件数据放在 `<数据目录>/disk/`：`state.json`、`lock`、`trash/`、`prune-stage/`、`preserved/`、`sweep.log`（其中 `prune-stage/` 存回收中途的生成物暂存，`preserved/` 存无法安全放回原处的持久保留副本，均不随 `trash/` 清空）。

以后要是想在新目录建好时给它备好依赖（从别的目录复制一份，文件系统支持时不占空间），才会碰到缺口：事件是留下它的那条命令结束以后才送的，赶不上 agent 自己开始装依赖，两边会同时写一个目录。那需要“目录建好时当场叫到”的一个时机，是给命令行加接口的事，到时候过 `AGENTS.md` 的三问；现在不提。

## 先后与决定记录

1. 第一版（已完成）：`install`/`uninstall`、`du`、`clean`（自动和手动）、`status` 和两条警报。哪个系统、哪种文件系统上都有用。
2. `prune`（已完成）：`aigit disk prune` 回收做完的整个工作目录，并引入 `aigit.generated` 公共约定（`aigit-setup` 写、`aigit-disk` 读），`du` 与 `prune` 共用内容全在主干的判断。
3. 未做：`dedup`（先做 Linux 上能交给内核的，再做 macOS）；新目录建好时备好依赖（要先有接口）；工作目录外面的缓存。

负责人 2026-12-10 定了直接做，以下结论沿用：

1. 名字：插件 `aigit-disk`，命令 `aigit disk`。定了。
2. 默认清什么：只认自己带标记的和配置里写的；代价是 Node 项目要配一行才清 `node_modules`，`python -m venv` 的 `.venv` 也要配。另一个选法是照 git，被忽略的都算能丢，没有选。
3. 自动清默认开：不等缓存变旧，剩余空间线为 2%，普通事件每 10 分钟最多扫描一圈；收到 `closed` 或 `landed` 后立即检查，通过门槛但遇到忙锁时留下待扫标记。
4. 进不进默认安装（`aigit setup` 一起装上）：留着。第一版不动 `aigit-setup`，要用就自己运行 `aigit disk install`；用过一阵再定。
5. 排进了 `../../plan.md` 的“五步之外在做的”。
