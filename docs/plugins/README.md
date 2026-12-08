# 写一个 aigit 插件

这份说明给写插件的人看。为什么这样设计见 `docs/core/plugins.md`；这里只讲怎么写。

## 插件是什么

一个叫 `aigit-<名字>` 的程序，放在 PATH 里的某个目录下。用什么语言写都行。名字是一个普通的词：字母、数字和 `-`、`_`、`.`，以字母或数字开头。

它和 aigit 之间有四种来往，哪一种都不用改 aigit：

| 来往 | 怎么接上 | aigit 怎么叫它 |
|---|---|---|
| 落地前被问放不放行 | `aigit plugin add <名字> --pre-land` | `aigit-<名字> pre-land`，标准输入是候选的 JSON |
| 有事件时被告诉 | `aigit plugin add <名字> --on-event` | `aigit-<名字> on-event`，标准输入一行一个事件 |
| 当命令用 | 不用登记 | 有人运行 `aigit <名字> 参数…`，参数原样转给它 |
| 自己去查、去做 | 不用登记 | 它自己运行 aigit 的命令，加 `--json` |

一个插件可以只用其中一种，也可以几种都用：aigit 叫它的时候第一个参数说明是哪一种，程序按第一个参数分开处理就行。

最小的例子，三种都接上了（`aigit-log`）：

```sh
#!/bin/sh
case "$1" in
pre-land) cat >> /tmp/aigit-log.txt; exit 0 ;;   # 放行
on-event) cat >> /tmp/aigit-log.txt ;;           # 退出码 0：接住了
*) echo "aigit-log 被当成命令运行，参数：$*" ;;
esac
```

```sh
git config --add aigit.preLand log
git config --add aigit.onEvent log
aigit log hello        # 输出：aigit-log 被当成命令运行，参数：hello
```

## 各篇

| 篇 | 讲什么 |
|---|---|
| `pre-land.md` | 落地前被问：`pre-land` |
| `on-event.md` | 有事件时被告诉：`on-event`，事件表和规则 |
| `status.md` | 写给 `status` 看的话、看插件的情况 |
| `commands.md` | 当命令用、自己去查和做 |
| `conventions.md` | 插件的约定 |
| `environment.md` | 环境和 Windows |
| `example-tell.md` | 一个完整的例子：`aigit-tell` |
