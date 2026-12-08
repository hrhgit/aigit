# 环境和 Windows

## 环境

| | 落地前被问 | 有事件时被告诉 | 被问情况 | 当命令用 |
|---|---|---|---|---|
| 第一个参数 | `pre-land` | `on-event` | `status`，再加 `--json` | 用户给的 |
| 标准输入 | 候选的 JSON | 一行一个事件 | 空的 | 用户的 |
| 运行的目录 | 数据目录 | git 公共目录 | 运行 `aigit status` 的工作目录 | 用户所在的目录 |
| `AIGIT_EXE` | 有 | 有 | 有 | 有 |
| `AIGIT_DIR`（数据目录） | 有 | 有 | 有 | 没有 |
| `GIT_DIR` | 有 | 没有 | 没有 | 用户的 |
| `AIGIT_HOOK` | `pre-land` | 没有 | 没有 | 用户的 |
| 时间限制 | `aigit.hookTimeout`，默认 3600 秒 | `aigit.eventTimeout`，默认 60 秒 | `aigit.pluginStatusTimeout`，默认 2 秒 | 没有 |
| aigit 在等你吗 | 在等，拿着队列的锁 | 不等 | 在等，不拿锁 | 在等，不拿锁 |

找程序：登记时记下的位置（`aigit.<名字>.program`），没记过才在 PATH 上找；四列都一样（见 `docs/core/plugins.md`）。

数据目录里也可以直接放程序：`hooks/pre-land`、`hooks/on-event` 和 `hooks/status`。它们和登记的插件一样被问、被告诉，排在插件前面，但没有第一个参数。这是给只在一个仓库里用的小脚本准备的；要给别人用的东西做成插件。

## Windows

程序可以是 `aigit-<名字>.exe`、`.cmd`、`.bat`，或者没有扩展名的脚本。没有扩展名的脚本用 git 自带的 sh 运行，所以它得是 sh 脚本。用 Python 这类语言写的插件，在 Windows 上旁边放一个 `.cmd` 把参数转过去：

```bat
@python "%~dp0aigit-tell" %*
```
