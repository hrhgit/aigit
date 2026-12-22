# 查询文件修改记录

`aigit who <文件>` 汇总当前 aigit 中心里宿主 hook 观察到的文件写入。可加 `--json` 供程序读取，也可运行 `aigit agent who <文件>`。

每次 AfterTool hook 报告文件有变化时，aigit-agent 在中心的 `agent/who/` 下追加记录。记录包含路径、时间、宿主、会话号、子智能体号（宿主提供时）、工具名，以及能够确认时的前后版本和 Git blob 标识。多个工作目录的记录会一起查询。

这些记录说的是 hook 看到的工具调用身份。它们和某个版本提交上写的 agent 身份分开保存。版本前后内容标识只在插件能把这次变化对应到两个版本快照时填写，其他情况留空。

记录从装有新版 aigit-agent 并发生写入后开始。过去的写入不会伪造或从版本作者推断。没有 hook 观察到的手工编辑也不会出现在结果中。宿主没有提供会话号时，结果会留空。

示例：

```sh
aigit who src/lib.rs
aigit who src/lib.rs --json
```

文本结果按时间显示修改记录；JSON 结果含 `path` 和 `entries`。没有记录时返回空数组。
