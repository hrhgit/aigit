---
status: fixed
area: aigit-notice
seen: 2027-01-02 ruihuas-MacBook-Air.local 9a581a01
---

# 撤回提醒在作者处理后仍再次出现在文件读取结果中

**现象：** TestNotices/claude/撤回后作者先回来 在作者已收到一次撤回提醒后，后续 Read f 的 PostToolUse 又返回相同的 [notice] 撤回来源说明。新增送话采样前的主干 b721220932 上也复现。

**重现：** 在 Mac 上运行 aigit run -- go test -count=1 -run 'TestNotices/claude/撤回后作者先回来' ./aigit-plus/aigit-agent。

**影响：** aigit-agent 全量 Go 回归失败，且作者在后续读文件时重复看到已处理的撤回提醒。

**已知原因：** 在 docs/plan-agent/messages.md 送达和撤回提醒的现行约定下，分别用当前改动与未包含该改动的主干提交重跑同一用例，结果一致。需后续排查 aigit-notice 的会话去重状态。

**处理：** 主干 2027-01-02 提交 f6b8ca230afe8d75d8eef35e627c2a5a965af3d3 增加来源提示的去重处理，合入后重跑 TestNotices/claude/撤回后作者先回来 通过
