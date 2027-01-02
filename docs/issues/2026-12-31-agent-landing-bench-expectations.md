---
status: fixed
area: aigit-agent
seen: 2026-12-31 ruihuas-MacBook-Air.local bb81e2b1
---

# 落地基准仍要求自己的后台任务和子 agent 身份阻止入队

**现象：** Mac 上按请求逐行记录后两遍均 11/13 通过。block_bg_hold 有 1 个后台占位时已入队 1 次并落到目标版本，释放时 0 次，脚本要求依次 0、1。block_helper_role 的子 agent 提交时入队 1 次、结束时 0 次，队列共 1 条，脚本要求全为 0。四个落地机会都各入队 1 次且版本正确。

**重现：** 构建 aigit、aigit-agent、aigit-agent-claude 后运行 python3 aigit-plus/aigit-agent/bench/landing_opportunities.py --bin-dir target/debug --git-mode lib --reps 1 --warmup 0，查 sample_detail、enqueue_requests_per_run。

**影响：** 两条旧预期使整组落地基准返回失败。

**已知原因：** docs/plus/agent/landing.md 规定主、子 agent 适用同一套规则，回合结束时自己的后台任务还开着也落地。基准和说明还在检查旧规则。

**处理：** 旧脚本随旧底座移除。TestQueueDecision、TestChildrenAndTasks 和 TestRunnerKeepsItsHoldAcrossLanding 分别核对入队、子任务、占位与落地。
