# 写一个 aigit 插件

这份说明给写插件的人看。为什么这样设计见 `docs/core/plugins.md`；这里只讲怎么写。

有后台工作的插件见[后台底座](daemon.md)。

## 插件是什么

一个叫 `aigit-<名字>` 的程序，放在 `aigit.pluginPath` 配置的目录或 `PATH` 里的某个目录下。用什么语言写都行。名字是一个普通的词：字母、数字和 `-`、`_`、`.`，以字母或数字开头。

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

插件也可以[声明自己的扩展接口](../plan-local/extensions.md)。例如接入新宿主时，按 [`aigit-agent` 的宿主协议](../plus/agent/host-wire.md)提供事件和执行结果即可。协作规则由 `aigit-agent` 统一维护，适配器无需加入内核或链接 Rust 库。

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

登记时 aigit 记下程序的完整路径（`aigit.log.registered`），以后谁来叫都用这一个，不看各自的 PATH；换了位置就再 `aigit plugin add` 一次。它没写 `status`，所以不登记 `--status`，`aigit status` 也就不问它。

## 怎么找到插件程序

命令行找任何插件程序（`pre-land`、`on-event`、`status`、外部命令 `aigit <名字>`）走同一套规则，按下面顺序：

1. 用户指定的 `aigit.<名字>.program` 优先，其次用自动登记的 `aigit.<名字>.registered`。命中后只认该路径，程序不在就报错。装卸不改用户路径。
2. 底座的稳定入口目录 ~/.local/aigit/bin（可通过 AIGIT_INSTALL_ROOT 指定底座根目录）。
3. 多值配置 `aigit.pluginPath` 里列出的绝对目录，按配置顺序查找（`git config --add aigit.pluginPath <目录>`）。相对路径或找不到的目录会忽略这一条，并在 `aigit status` 的插件部分提示一次，不报错停下。
4. 调用者环境里的 `PATH`（只认写全了的绝对目录）。

插件放在不在调用者 `PATH` 的目录里时，把它加进 `aigit.pluginPath` 即可：不论是谁踢起的排队的后台程序、后台服务还是普通命令，都能找到同一个程序。找不到程序时报错也会提示加上 `aigit.pluginPath`。用 Rust 写的插件需要自己探测插件程序时，直接调 `aigit-plugin-kit` 里的 `aigit::find_plugin` / `aigit::PluginLocator`。

## 各篇

| 篇 | 讲什么 |
|---|---|
| `pre-land.md` | 落地前被问：`pre-land` |
| `on-event.md` | 有事件时被告诉：`on-event`，订阅与投递规则 |
| `status.md` | 写给 `status` 看的话、看插件的情况 |
| [`logs.md`](logs.md) | 日志：用 `aigit logs` 看，插件里怎么记，格式 |
| [`go.md`](go.md) | 用 Go 写：新的小插件默认用它，骨架、规矩、编译和打包 |
| [`ts.md`](ts.md) | 用 TypeScript 写：网页类插件用它，选型依据、规矩、编译和打包 |
| `follow.md` | 替 aigit 往工作目录里写主干的新内容：`aigit.followCommand` |
| `commands.md` | 当命令用、自己去查和做 |
| `base.md` | 统一插件管理底座（`crates/aigit`）：清单与安装包合一、依赖、全仓升级与热切换 |
| `packages.md` | 用 `aigit plugins` 安装、升级与退回独立插件包 |
| `kernel-interface/README.md` | 内核接口清单：总览与配置（读请求、写请求、事件、错码在同目录下各一篇） |
| `data-compatibility.md` | 跨版本数据兼容草案：共同规则与插件自定内容的边界 |
| `multi-machine.md` | 多机使用的本机接口、侧边落地与本机目录归属。跨机交接见 [多机插件接口](../multi/protocol.md) |
| `conventions.md` | 插件的约定 |
| `environment.md` | 环境和 Windows |
| `example-tell.md` | 一个完整的例子：`aigit-tell` |
| `examples/aigit-tell` | 一个能用的小插件源码 |
