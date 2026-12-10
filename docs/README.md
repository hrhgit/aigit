# aigit 的文档

先读 `core/README.md`：目标、内核只做四件事、名词、本机和多机。再按要做的事读下面对应的篇。

设计文档都放在这里，分层和代码对应：`crates/` 对 `core/`，`aigit-plus/<插件>` 对 `plus/<插件>`。怎么装、怎么卸的说明跟着插件包放，不在这里。

排进计划、正在做的事，记在 `plan.md`；它要去的样子写在 `plan-interface.md`（接口）和 `plan-queue.md`（排队）。想过、值得做、但还没排进计划的事，记在 `ideas.md`。稳定版的版本号、打包、安装与退回流程见 `release.md`。

## 内核：`core/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 目标、内核只做四件事、名词、本机和多机 |
| `storage.md` | 数据怎么存 |
| `names.md` | 名字：主人、机器、agent 三段，存在哪、在哪里看到 |
| `merge.md` | 合并只有一条规则；收版本、发现冲突、排队和落地、落地前问 hook |
| `merge-check.md` | 冲突检测怎么算：批量交给 git、结构快路径的条件、合并规则和缓存键、旧版 git |
| `workdir.md` | 工作目录这一边：改动什么时候开始和结束、并入主干、跟上主干 |
| `main-branch.md` | `main` 分支和主干自动对齐 |
| `plugins.md` | 内核给插件开的接口，为什么这样开 |
| `kernel-line.md` | 命令行和内核之间的线：命令行直接用内核库的清单 |
| `commands.md` | 命令 |
| `platforms.md` | 能在各种系统上用 |
| `performance/` | 速度；`README.md` 是初测和索引，各次实测按主题各一篇 |
| `acceptance.md` | 必须处理的情况（验收测试，测试里按编号引用） |
| `testing.md` | 测试分级、运行方式和编写约定 |
| `not-doing.md` | 现在不做的 |

## 插件接口：`plugins/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 插件是什么、来往总表、最小例子和各篇索引 |
| `pre-land.md` | 落地前被问：`pre-land` |
| `on-event.md` | 有事件时被告诉：`on-event`，事件表和规则 |
| `status.md` | 写给 `status` 看的话、看插件的情况 |
| `follow.md` | 替 aigit 往工作目录里写主干的新内容：`aigit.followCommand` |
| `commands.md` | 当命令用、自己去查和做 |
| `kernel-interface.md` | 内核接口清单：全部请求 `op` 与 `aigit.*` 配置项 |
| `conventions.md` | 插件的约定 |
| `environment.md` | 环境和 Windows |
| `example-tell.md` | 一个完整的例子：`aigit-tell` |
| `examples/aigit-tell` | 一个能用的小插件 |

## aigit-plus：`plus/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 一圈怎么转、警报、不做的、先后 |
| `agent/README.md` | `aigit-agent`：接各家 agent，总览、名词对照与各篇地图 |
| `agent/hooks.md` | 接进宿主、hook 时刻表、热路径开销、`aigit agent tell` 与读记录 |
| `agent/landing.md` | 落地边界、验证过的版本、按内核现状算落地结果、冲突与主干并入 |
| `agent/holds.md` | 目录占位（`hold`）与回合结束统一决策表 |
| `agent/state.md` | 状态文件、侧车、单条读路径、损坏重建、锁、配置和 `status` |
| `agent/subagents.md` | 子 agent 唯一登记表 `session.agents`、遗忘淘汰与单遍目录定位 |
| `agent/delivery.md` | 统一送话队列、`Note::finished()`、主干并入与动态警报 |
| `agent/premise.md` | 话看的是哪一版：`--version`、`--main` 和 `--checking`，前提变了先等说话的插件确认 |
| `agent/wake.md` | 叫醒闲着的会话：规则、口令与局限 |
| `agent/hosts/` | 四家宿主唯一对照表（`README.md`）与各家适配细节 |
| `test.md` | `aigit-test`：落地之后测试 |
| `bigfile.md` | `aigit-bigfile`：大文件和热点文件，给规范、提醒、列热点、出拆分任务 |
| `crosscheck.md` | `aigit-crosscheck`：提前发现不碰同一个文件的冲突 |
| `graph.md` | `aigit-graph`：代码里谁引用谁，几个插件共用（库和命令已做，已接进 `aigit-crosscheck` 和 `aigit-test`） |
| `mergedriver.md` | `aigit-mergedriver`：合并驱动，解掉两边在同一处各插几行的假冲突 |
| `readfs.md` | `aigit-readfs`：透明的读文件记录层，把目录照穿着挂出来、记下碰过哪些文件（写时复制工作目录的第一步） |
| `cow/` | `aigit-readfs cow`：写时复制的工作目录。`README.md` 讲分层、开目录与构建实测；`follow.md` 讲 `cow connect`/`unmount`/`prune`、下层锁协议与在线跟主干；`lifecycle.md` 讲统一收场、挂载点认领、层身份核对、配置读法与安全校验 |
| `upstream/README.md` | `aigit-upstream`：几台机器、几个人共用一个主干（第一版已做） |
| `upstream/impl.md` | `aigit-upstream` 这一版怎么做的：线上说什么、一次同步做什么、命令和配置、量到的数 |
| `upstream/gaps.md` | Lean 模型找出的多机同步缺口怎么定的：信箱只跑一次、请求号过期、取消、结果和事件位置存在哪、本机不落地、主干被退回 |
| `web.md` | `aigit-web`：网页总览，多机同步的前端（第一版只看、第二版能动手，都已做） |
