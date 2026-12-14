# 共用上下文试验

2026-12-13 · 第一阶段只提供稳定的中心级事实存储和命令边界，暂不把内容自动插入每一次宿主回话。

本文描述开发版现有的 `aigit agent context`。后续将共享读写独立为顶层插件，供人、脚本和调度程序直接使用。`aigit-agent` 可以按需向宿主交付信息。独立入口和自动调度尚未实现，见[分工、交接与试验记录](../../plan-local/agent-scheduling.md)。

## 为什么单独放一层

当前状态文件里的 `session.seen`、`writers`、`last_files` 和 `inbox.notes` 都属于一个工作目录和一个会话。它们适合判断哪个 agent 读过文件、谁该收到提醒以及回执是否仍然有效。

协作时还需要一类事实。它不属于某个工作目录，也不应因为某个会话结束就消失。例如当前正在处理的整体目标、已经确认的限制、某个跨目录任务的编号和暂时不能改变的决策。

这类事实放在中心的 `<data>/agent/shared-context.json`，由同一个中心的所有工作目录读取。它不进入内核，不改变 Git 主干，也不替代文件和版本上的事实。

## 第一阶段命令

```text
aigit -C <工作目录> agent context
aigit -C <工作目录> agent context --show
aigit -C <工作目录> agent context --key <键> --text <内容> [--expect <序号>]
aigit -C <工作目录> agent context --key <键> --clear [--expect <序号>]
```

不带参数等同于 `--show`。读结果中 `scope` 为 `center`，顶层 `seq` 是整个中心上下文的最新序号。每项有自己的 `seq`、`updated`（Unix 秒）、`text` 和可选的 `author`。写入和清除返回操作的键与序号。

`--expect` 比较所改键的序号。`0` 表示要求该键当前不存在。省略时直接设置或清除。条件不符时退出码非零，JSON 的 `error` 为 `stale`，`data` 给出 `key`、`expected` 和 `actual`。先重读再决定是否重新提交。其他键更新不影响本键的判断。

例如两个任务分别在 A 和 B 工作，空中心第一次写入的序号为 1。

```sh
aigit -C A agent context --key plan --text '只改调用方' --expect 0
aigit -C B agent context --show
aigit -C B agent context --key result.parser --text '解析已通过' --expect 0
aigit -C A agent context --key plan --text '可以联测' --expect 1
# B 还拿着上次读到的 plan 序号。下面这次清除会返回 stale，保留新决定。
aigit -C B agent context --key plan --clear --expect 1
```

条件通过后，重复设置相同内容保留原作者和序号。清除不存在的键返回 `cleared=false`、`seq=null`。两者都不改文件。删除后重建同名键会得到新序号。

键最多 128 字节，内容最多 16 KiB，最多存 64 个键。满时新增返回 `full`，仍可更新和清除已有键。无法解析、格式号不支持或序号无效时返回 `corrupt`，原件保留。人工决策未必能从 Git 重建，重要结论应另写入项目文档。

读者直接读取原子替换的快照。写者在 `shared-context.lock` 内复查旧值、分配序号和替换同一份文件。它只串行化这一个文件的写入，锁内不启动外部程序。一次更新仍要重写整份文件，适合少量决策和交接提示。高频进度沿用已有事件和版本查询。

作者从 `AIGIT_AGENT` 读取，缺失时不填。这个字段只是诊断信息，不是身份认证。

## 目前刻意没有做的事

- 不自动把全部共享内容塞进每个 hook 的 `Context` 回复。
- 不让共享上下文直接改变落地、占位、冲突或送话判断。
- 不把自然语言内容解释成命令或安全规则。
- 不为跨中心同步增加内核接口。

自动注入需要先解决上下文过期、大小预算、不同宿主的回复时机和“模型没有读到但系统已经标记已交付”的回执问题。第一阶段先让多个 agent 可以显式读写同一份事实，观察真实使用方式后再决定注入入口。

## 建议的下一步

1. 给 `SessionStart` 增加按需读取选项，只交最近变更的键。
2. 按 agent 保存已读序号，内容变化后在下一次可带上下文的边界交付。
3. 用摘要和来源标记控制大小，超过预算只给出可继续查询的序号。
4. 共享事实只作为提示，真正执行前仍需读取 aigit 和 Git 的当前状态。

