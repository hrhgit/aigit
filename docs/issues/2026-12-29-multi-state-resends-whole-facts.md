---
status: open
area: aigit-multi
seen: 2026-12-29 claude-code-dev bdb4b45c
---

# 多机现状单每次更新都整份重发 fact-message，一次约 340 KB，慢网下要等十几秒

**现象：** Mac 的现状单更新两次，本机要取的包分别是 342874 和 343633 字节，变的只有 fact-card、fact-message、manifest.json。fact-message 原文约 849 KB，每次都整份重传。本机推送自己的现状单也是同样写法，整份约 316 KB。

**重现：** 记下 refs/aigit/remote 下某台机器现状单的旧提交，等它更新后运行 git pack-objects --revs --stdout --thin，输入新提交和 ^旧提交，看输出字节数。给同一棵树临时造一个以旧提交为父的提交再量，只有 898 字节（测了一次）。

**影响：** 服务器到本机实测约 20 到 55 KB/s，单是这一份就要 6 到 17 秒，派工确认、消息和落地都跟着慢。ssh 连接复用和变化通知解决不了这部分。

**已知原因：** aigit-multi-kit/src/manifest.rs 写现状单的提交没有父提交，git 找不到上一版作参照，不会只传差异；fact-message 又是一个大 JSON，改一点就是新的整份对象。直接串父提交会让历史一直变长，要另想清理办法；也可以把大事实拆成小对象，或由通知连接只传变化。
