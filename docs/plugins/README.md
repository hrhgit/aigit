# 写一个 aigit 插件

这份说明给写插件的人看。为什么这样设计见 `docs/core/plugins.md`；这里只讲怎么写。

## 插件是什么

一个叫 `aigit-<名字>` 的程序，放在 PATH 里的某个目录下。用什么语言写都行。名字是一个普通的词：字母、数字和 `-`、`_`、`.`，以字母或数字开头。

它和 aigit 之间有这几种来往，哪一种都不用改 aigit：

| 来往 | 怎么接上 | aigit 怎么叫它 |
|---|---|---|
| 落地前被问放不放行 | `aigit plugin add <名字> --pre-land` | `aigit-<名字> pre-land`，标准输入是候选的 JSON |
| 有事件时被告诉 | `aigit plugin add <名字> --on-event` | `aigit-<名字> on-event`，标准输入一行一个事件 |
| `aigit status` 问情况 | `aigit plugin add <名字> --status` | `aigit-<名字> status --json`，输出一个 JSON 对象 |
| 当命令用 | 不用登记 | 有人运行 `aigit <名字> 参数…`，参数原样转给它 |
| 替 aigit 往一个目录里写主干的新内容 | `git config --worktree aigit.followCommand <命令>` | 自动跟主干时运行这行命令，标准输入是要写什么的 JSON（`follow.md`） |
| 自己去查、去做 | 不用登记 | 它自己运行 aigit 的命令，加 `--json` |

一个插件可以只用其中一种，也可以几种都用：aigit 叫它的时候第一个参数说明是哪一种，程序按第一个参数分开处理就行。

最小的例子，接上了前三种（`aigit-log`）：

```sh
#!/bin/sh
case "$1" in
pre-land) cat >> /tmp/aigit-log.txt; exit 0 ;;   # 放行
on-event) cat >> /tmp/aigit-log.txt ;;           # 退出码 0：接住了
*) echo "aigit-log 被当成命令运行，参数：$*" ;;
esac
```

```sh
aigit plugin add log --pre-land --on-event   # 写 aigit.preLand、aigit.onEvent，记下程序在哪
aigit log hello        # 输出：aigit-log 被当成命令运行，参数：hello
```

登记时 aigit 记下程序的完整路径（`aigit.log.program`），以后谁来叫都用这一个，不看各自的 PATH；换了位置就再 `aigit plugin add` 一次。它没写 `status`，所以不登记 `--status`，`aigit status` 也就不问它。

## 各篇

| 篇 | 讲什么 |
|---|---|
| `pre-land.md` | 落地前被问：`pre-land` |
| `on-event.md` | 有事件时被告诉：`on-event`，事件表和规则 |
| `status.md` | 写给 `status` 看的话、看插件的情况 |
| `follow.md` | 替 aigit 往工作目录里写主干的新内容：`aigit.followCommand` |
| `commands.md` | 当命令用、自己去查和做 |
| `kernel-interface.md` | 内核接口清单：全部请求 `op` 与 `aigit.*` 配置项 |
| `conventions.md` | 插件的约定 |
| `environment.md` | 环境和 Windows |
| `example-tell.md` | 一个完整的例子：`aigit-tell` |
