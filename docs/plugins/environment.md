# 环境和 Windows

## 环境

| | 落地前被问 | 有事件时被告诉 | 被问情况 | 替 aigit 写文件 | 当命令用 |
|---|---|---|---|---|---|
| 第一个参数 | `pre-land` | `on-event` | `status`，再加 `--json` | 没有（是 `sh -c` 跑的一行命令） | 用户给的 |
| 标准输入 | 候选的 JSON | 一行一个事件 | 空的 | 要写什么的 JSON | 用户的 |
| 运行的目录 | 数据目录 | git 公共目录 | 运行 `aigit status` 的工作目录 | 要写的工作目录 | 用户所在的目录 |
| `AIGIT_EXE` | 有 | 有 | 有 | 有 | 有 |
| `AIGIT_DIR`（数据目录，只读提示，固定为 `<git-common-dir>/aigit`） | 有 | 有 | 有 | 有 | 没有 |
| `GIT_DIR` | 有 | 没有 | 没有 | 没有 | 用户的（带 `-C` 时清空） |
| `GIT_WORK_TREE`、`GIT_INDEX_FILE`、`GIT_COMMON_DIR`、`GIT_OBJECT_DIRECTORY`、`GIT_ALTERNATE_OBJECT_DIRECTORIES`、`GIT_PREFIX` | 没有 | 没有 | 没有 | 没有 | 用户的（带 `-C` 时清空） |
| `AIGIT_HOOK` | `pre-land` | 没有 | 没有 | 没有 | 用户的 |
| `AIGIT_IN_PLUGIN_STATUS` | 没有 | 没有 | `1` | 没有 | 用户的 |
| `AIGIT_LOCKS` | 有（调用方正拿着的排他锁） | 有（调用方正拿着的排他锁） | 无锁时不设 | 有（调用方正拿着的排他锁） | 用户的 |
| 时间限制 | `aigit.hookTimeout`，默认 3600 秒 | `aigit.eventTimeout`，默认 60 秒 | `aigit.pluginStatusTimeout`，默认 10 秒 | `aigit.followTimeout`，默认 120 秒 | 没有 |
| aigit 在等你吗 | 在等 | 不等 | 在等 | 在等 | 在等 |

各回调实际持有哪几把锁、嵌套调用遇到同锁如何立刻报 `nested`，统一见 `../core/main-branch.md` 的“锁顺序”。

前四列的环境在一处定（`crates/aigit/src/plugin/exec.rs` 的 `Called`），调用者环境里指路的 git 变量一律去掉。中心的数据目录固定为 `<git-common-dir>/aigit`；`AIGIT_DIR` 只作为命令行传给外部程序的只读提示，不是覆盖数据目录位置的输入开关，插件始终从 git 公共目录算出 `<git-common-dir>/aigit`。当命令用（`aigit [-C <目录>] <名字>`）时，不带 `AIGIT_DIR`；显式带 `-C` 切目录时一并清掉指路的 git 变量，免得调用者的 `GIT_DIR` 把插件带回别的仓库。`AIGIT_IN_PLUGIN_STATUS` 只给被问情况的程序：它再运行 `aigit status` 时不再问插件，免得绕圈；被告诉事件、落地前被问的检查程序拿不到它，所以它们后来的 `aigit status` 照常问插件。临时文件（标准输入输出）放在数据目录的 `tmp/` 下，跑到一半被杀留下的，由下一个拿同一把锁的（排队的后台程序、投递事件的后台程序）清掉，`aigit status` 清掉一小时以前的。

### 统一清理清单（内核、命令行与 `aigit-plugin-kit` 共用）

内核、命令行和插件按同一份清单清理环境（内核与 `aigit-plugin-kit` 各自有单测对照本节核对）：

- **指路的 git 变量（7 个）**：`GIT_DIR`、`GIT_WORK_TREE`、`GIT_INDEX_FILE`、`GIT_COMMON_DIR`、`GIT_OBJECT_DIRECTORY`、`GIT_ALTERNATE_OBJECT_DIRECTORIES`、`GIT_PREFIX`。内核、命令行和插件跑 `git`、跑切目录的 `aigit`、拉起后台进程时都清掉这 7 个，且跑 `git` 时统一设 `GIT_NO_REPLACE_OBJECTS=1` 和 `GIT_TERMINAL_PROMPT=0`（避免 `git replace` 污染缓存、避免后台卡在密码提示）。
- **外部程序与隔离上下文变量（5 个）**：`AIGIT_DIR`、`AIGIT_HOOK`、`AIGIT_NESTED`、`AIGIT_IN_PLUGIN_STATUS`、`AIGIT_LOCKS`。脱离当前调用活在后台的程序（如守护进程、测试 worker）启动前统一清掉这 5 个和上面 7 个；同步子命令 `aigit` 只清 `AIGIT_DIR` 与上面 7 个（保留 `AIGIT_LOCKS`、`AIGIT_HOOK`、`AIGIT_IN_PLUGIN_STATUS`，让命令行与内核在锁层立刻拦下自锁调用与 `status` 递归）。

找程序：先看用户指定的位置 `aigit.<名字>.program`，再看自动登记 `aigit.<名字>.registered`，均无记录时按顺序找 `aigit.pluginPath`（存在的绝对目录），最后才找调用者的 `PATH`；除了替 aigit 写文件的那一列都一样（见 `docs/core/plugins.md`）。替 aigit 写文件的是配置里的一行命令，由 sh 照它自己的规则找程序（`follow.md`）。

数据目录里也可以直接放程序：`hooks/pre-land`、`hooks/on-event` 和 `hooks/status`。它们和登记的插件一样被问、被告诉，排在插件前面，但没有第一个参数。这是给只在一个仓库里用的小脚本准备的；要给别人用的东西做成插件。

## Windows

程序可以是 `aigit-<名字>.exe`、`.cmd`、`.bat`，或者没有扩展名的脚本。没有扩展名的脚本用 git 自带的 sh 运行，所以它得是 sh 脚本。用 Python 这类语言写的插件，在 Windows 上旁边放一个 `.cmd` 把参数转过去：

```bat
@python "%~dp0aigit-tell" %*
```
