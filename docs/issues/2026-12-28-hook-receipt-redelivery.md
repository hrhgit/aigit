---
status: fixed
area: aigit-agent
seen: 2026-12-28 windows-wsl 6f456f94
---

# 宿主已收到 hook 待办时，回执前中断可能重复转交

**现象：** 宿主已经取得原生 hook 回复里的待办，适配器在确认 written 前退出时，下一次可带话的 hook 仍可能转交同一条待办。这是 host-wire v1 文档列出的边界。本次消息回执核对没有复现真实宿主收到两次。

**重现：** 先让 PostToolUse 输出带编号的待办，再在原生输出已写出、待办回执尚未结算的间隙终止适配器。待进行中的回执失效，触发下一个能带话的 hook，并在同一会话记录查编号出现次数。

**影响：** 跨机消息已由 aigit-message 交给本地待办时，即使收件机没有再次投递，本地 hook 仍可能重复转交。

**已知原因：** aigit-agent 的 delivery/receipt.rs 在回执缺失、进程退出或租期到期后允许待办再次交付，尚未据宿主的持久会话记录结算。

**处理：** 回执不明时查会话记录，待核实期间不重复交付。TestNoticesSurvive、TestNoticesLateAck、TestRetryAfterDoubt 已通过。
