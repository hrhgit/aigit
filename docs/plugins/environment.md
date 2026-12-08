# 环境和 Windows

## 环境

| | 落地前被问 | 有事件时被告诉 | 被问情况 | 替 aigit 写文件 | 当命令用 |
|---|---|---|---|---|---|
| 第一个参数 | `pre-land` | `on-event` | `status`，再加 `--json` | 没有（是 `sh -c` 跑的一行命令） | 用户给的 |
| 标准输入 | 候选的 JSON | 一行一个事件 | 空的 | 要写什么的 JSON | 用户的 |
| 运行的目录 | 数据目录 | git 公共目录 | 运行 `aigit status` 的工作目录 | 要写的工作目录 | 用户所在的目录 |
| `AIGIT_EXE` | 有 | 有 | 有 | 有 | 有 |
| `AIGIT_DIR`（数据目录） | 有 | 有 | 有 | 有 | 没有 |
| `GIT_DIR` | 有 | 没有 | 没有 | 没有 | 用户的 |
| `GIT_WORK_TREE`、`GIT_INDEX_FILE`、`GIT_COMMON_DIR`、`GIT_OBJECT_DIRECTORY`、`GIT_ALTERNATE_OBJECT_DIRECTORIES`、`GIT_PREFIX` | 没有 | 没有 | 没有 | 没有 | 用户的 |
| `AIGIT_HOOK` | `pre-land` | 没有 | 没有 | 没有 | 用户的 |
| `AIGIT_IN_PLUGIN_STATUS` | 没有 | 没有 | `1` | 没有 | 用户的 |
| 时间限制 | `aigit.hookTimeout`，默认 3600 秒 | `aigit.eventTimeout`，默认 60 秒 | `aigit.pluginStatusTimeout`，默认 2 秒 | `aigit.followTimeout`，默认 120 秒 | 没有 |
| aigit 在等你吗 | 在等，拿着队列的锁 | 不等 | 在等，不拿锁 | 在等，拿着这个目录的锁 | 在等，不拿锁 |

前四列的环境在一处定（`crates/aigit-core/src/hook.rs` 的 `Called`），调用者环境里指路的 git 变量一律去掉，所以插件在哪个仓库跑只由 `AIGIT_DIR` 和运行的目录说。`AIGIT_IN_PLUGIN_STATUS` 只给被问情况的程序：它再运行 `aigit status` 时不再问插件，免得绕圈；被告诉事件、落地前被问的程序拿不到它，所以它们后来的 `aigit status` 照常问插件。临时文件（标准输入输出）放在数据目录的 `tmp/` 下，跑到一半被杀留下的，由下一个拿同一把锁的（处理队列的、送事件的）清掉，`aigit status` 清掉一小时以前的。

找程序：登记时记下的位置（`aigit.<名字>.program`），没记过才在 PATH 上找；除了替 aigit 写文件的那一列都一样（见 `docs/core/plugins.md`）。替 aigit 写文件的是配置里的一行命令，由 sh 照它自己的规则找程序（`follow.md`）。

数据目录里也可以直接放程序：`hooks/pre-land`、`hooks/on-event` 和 `hooks/status`。它们和登记的插件一样被问、被告诉，排在插件前面，但没有第一个参数。这是给只在一个仓库里用的小脚本准备的；要给别人用的东西做成插件。

## Windows

程序可以是 `aigit-<名字>.exe`、`.cmd`、`.bat`，或者没有扩展名的脚本。没有扩展名的脚本用 git 自带的 sh 运行，所以它得是 sh 脚本。用 Python 这类语言写的插件，在 Windows 上旁边放一个 `.cmd` 把参数转过去：

```bat
@python "%~dp0aigit-tell" %*
```
