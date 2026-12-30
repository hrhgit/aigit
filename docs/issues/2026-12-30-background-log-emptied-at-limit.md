---
status: fixed
area: aigit
seen: 2026-12-30 claude-code-dev eba9c491
---

# plugin.log 和 queue.log 超过 1 MiB 时整份清空

**现象：** aigit-core 的 platform_util::spawn_detached 在日志超过 1 MiB 时用 File::create 清空，最近的记录也一起丢了。插件共用库的 trim_log_if_large 会留后一半。

**重现：** 把 plugin.log 写到 1 MiB 以上，再运行一条会送事件的命令。

**影响：** 清空后短时间内查不到之前的投递失败。每天约几百行，很久才碰到一次。

**已知原因：** 两边各写了一套截断。改 aigit-core 属于动内核，接日志时没有顺手改。

**修复：** 后台程序启动前把满 1 MiB 的日志换成 .log.1，再打开新文件。aigit logs 同时读取上一份和当前文件。
