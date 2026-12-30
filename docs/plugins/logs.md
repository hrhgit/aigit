# 插件日志

2026-12-30。各插件把报错、警告和关键决定记成同一种格式，用 `aigit logs` 合起来看。

日志只用来查问题。程序不能拿它做判断，事实仍以文件、git 和事件为准。

## 查看

```sh
aigit logs                          # 最近 50 条警告和错误
aigit logs agent --since 2h         # 只看 aigit-agent（含各宿主），最近两小时
aigit logs --level info             # 连正常的决定也列出来，比如这次为什么没落地
aigit logs --code wake_failed       # 只看一种错误码
aigit logs --grep <会话号或目录>     # 目录、会话或正文里含有这段文字
aigit logs agent --since 2h --on wsl # 查看 wsl 机器的结果
```

加 `--json` 输出 `{"ok":true,"rows":[…],"earlier":<没列出的条数>}`。查看本机日志只读。

## 查看别的机器

跨机日志默认打开：`aigit setup --remote` 会替各机打开，仓库统一管理设置时默认也开着。用 `aigit multi install` 单独接入的，两机各运行一次 `aigit logs --enable-remote`。统一管理的仓库关掉后要再打开，运行
`aigit settings on aigit-multi.fact.logs` 和 `aigit settings set aigit-multi.factRefresh.logs -- 86400`，等各机同步。

`--on` 和任务卡一样接受机器名、完整机器号、至少四位且唯一的机器号前缀，以及 `self`。
第一次运行时登记查询。两机同步后重试同一命令即可取结果。对方按插件、级别、时间、错误码、文字和条数筛选，只发查询结果。
跨机结果在文字和 JSON 的 `machine` 字段里标明来源。机器离线、长时间未同步、版本不支持或尚未回复时，命令给出对应原因。

## 记在哪

| 文件 | 内容 |
|---|---|
| `<数据目录>/log/<程序名>.jsonl` | 一个程序一份。超过 1 MiB 换成 `.jsonl.1`，留最近两份 |
| `<数据目录>/log/<程序名>.repeats.json` | 正在重复的话和次数 |
| `<数据目录>/plugin.log`、`queue.log` | aigit 后台送事件、处理队列的程序，同样一行一条 JSON。满 1 MiB 后下次启动换新文件，上一份保留为 `.log.1`，两份都可查询 |
| `<裸仓库>/aigit-log/` | 没有中心的服务端仓库，由 `aigit-server` 和 `aigit-site` 写 |
| `<用户状态目录>/aigit/daemon/log/` | `aigit-daemon` 不属于哪个仓库的错。`aigit logs` 不读这里 |

`<数据目录>` 是 `.git/aigit`。仓库没有数据目录时不记。

各插件原有的 `daemon.log`、`server.log`、`worker.log` 仍收后台进程的原始输出，测试输出也照旧按次保存。

## 一行里有什么

| 字段 | 意思 |
|---|---|
| `time_ms` | Unix 毫秒 |
| `level` | `error` 命令失败或崩溃，`warn` 出了问题但接着往下走，`info` 正常的决定 |
| `program` | 程序名，如 `aigit-agent-claude` |
| `code` | 错误码，没有就不写 |
| `text` | 说明 |
| `at` | 代码位置，`模块:行号` |
| `cmd` | 当时的子命令，最多两个词。其余参数可能是用户写的话，不记 |
| `dir`、`agent` | 工作目录，`<宿主>/<会话>` |
| `pid`、`ran_ms` | 进程号，启动后过了多少毫秒 |
| `count`、`last_ms` | 重复了几次，最后一次的时间 |

字段只加不改。

**重复只写一次。** 级别、错误码、说明、位置和目录都相同，就算同一句话。第一次照常写，之后只加次数。停了十分钟，再补一行总数。

**`plugin.log` 里的三种特别的行。** `subscriber_failed` 是订阅程序没接住事件，原因以前只留最近一次。`subscriber_stderr` 是它接住了但写了标准错误，插件自己有日志时 `aigit logs` 不重复列。`busy` 是起来后发现别的程序正在送。什么都没做的一轮不留行。

## 在插件里记

用 Go 写的插件，`kit.Start` 和 `App.Fail` 已经接好，见[用 Go 写插件](go.md)。用 Rust 写的插件，`main` 第一行的 `aigit_plugin_kit::version::handle` 已经接上日志。命令经 `Global::fail` 出错退出、程序崩溃，都会自动记。另外：

```rust
// 照旧写标准错误，同时记一条警告。知道错误码就带上。
aigit_plugin_kit::warn!(code = e.code, "aigit-demo：没能读取配置：{}", e.message);
// 只记，不出声：查“为什么没做”时要看的决定。
aigit_plugin_kit::note!("held", "目录被占着，这次没落地");
```

一个进程管几个仓库时用 `log::write_in` 指明目录。`log::about` 说明之后的日志是哪个目录、哪个会话的事。

写日志失败不影响正事，也不等落盘。正常的空转不要记。

设置列表试问没有 `settings` 子命令的插件时，退出错误不记，崩溃和警告照常记。
宿主提前关闭接收回复的管道、再次修改已经结束的任务卡，记为信息。

别的语言写的插件，往 `<数据目录>/log/<程序名>.jsonl` 追加同样格式的行即可，`time_ms`、`level`、`program`、`text` 必须有。一行一次写完。
