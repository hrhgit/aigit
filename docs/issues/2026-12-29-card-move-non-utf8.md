---
status: fixed
area: aigit-card
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# 目录里有非 UTF-8 文本时换机失败，原任务停在暂停

**现象：** 写入字节 caf\xe9 的文件后换机，operations 答复 error=patch、invalid utf-8 sequence。原执行机的卡变成 paused/stopped，没有恢复。

**重现：** 临时仓库三机，乙开工后写一个 Latin-1 文本文件，丙运行 card move 到自己，来回同步后看乙的卡。每次都出现。

**影响：** 任务被停下又没有换过去，要人工 card continue。含 GBK、Latin-1 文件的仓库都会碰到。

**已知原因：** handoff::patch 用 String::from_utf8 装补丁。relay::apply 先暂停并存盘再交接，交接失败时不恢复。

**修复：** 改用 `aigit publish` 生成 git 版本对象和 `git read-tree -m -u` 写入，不再经过 UTF-8 补丁转换；同时移除了交接前无条件暂停存盘的做法（仅在真有派工锁时先停下，且未开草稿同步时在停下前直接拒绝）。
