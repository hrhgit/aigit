---
status: open
area: aigit-agent
seen: 2026-12-30 claude-code-dev f5042c43
---

# 在别的工作目录跑 exec 时，缩小后的结果仍按命令文字算

**现象：** 用 aigit -C ../乙 test exec -- cargo test --workspace，或先 cd 到乙再跑，范围被自动缩小后，实际跑了什么写在乙的 git 私有目录里。aigit-agent 只读会话所在目录的回执，所以仍按命令文字，把它当成全部跑过。

**重现：** 两个已接入的目录，在甲开会话，让乙里的全仓测试缩小并通过，看甲的 landing.check_failed 里同一条命令先前的失败是否被解除。

**影响：** 只影响同一条命令文字的记录：先前失败、后来缩小后通过，会当成已修好。直接在自己目录里跑的不受影响。

**已知原因：** landing/narrowed.rs 按会话所在目录找 aigit-test-exec.json。要让它按命令实际所在的目录去读。
