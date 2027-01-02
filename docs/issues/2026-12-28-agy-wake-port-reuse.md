---
status: fixed
area: aigit-agent
seen: 2026-12-28 windows-wsl f1af7df9
---

# 叫醒 agy 的两个测试偶尔一起失败：端口被另一个用例接着用了

**现象：** agy_connect_failure_keeps_idle_and_retries_after_fresh_log 和 agy_explicit_refusal_allows_retry_to_chunked_200_without_fallback 同一轮一起失败。前者本该连不上，却收到回答，后者的备用端口收到了一次不该有的请求。

**重现：** 全仓测试分三组同时跑时出现一次。单独重跑 agy_wake 没有再现。

**影响：** 全仓测试会偶尔变红，重跑能过。

**已知原因：** 前者先开服务再关掉，拿它的端口当“连不上”的端口。系统可能马上把这个端口分给同时在跑的另一个用例。

**处理：** 四家 TestRefusedThenTaken 在仍持有监听端口的替身上明确拒收后重试，移除把释放端口当成必定连不上的测试。
