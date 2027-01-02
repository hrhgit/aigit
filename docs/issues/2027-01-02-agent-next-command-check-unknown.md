---
status: fixed
area: aigit-agent-next
seen: 2027-01-02 ruihuas-MacBook-Air.local 2831b2cd
---

# Codex 和 agy 无法按失败的检查阻止落地

**现象：** 2027-01-02 卡 65d1b955 在 Mac 临时仓库实跑 make check，命令退出 1，Codex 和 agy 都报 outcome=unknown、没有 ok，未发检查失败通知。dsh 同一场景报 ok=false 并通知。替身回放中 Codex 和 agy 都把改动落上了。

**重现：** aigit run --full '检查结果' -- go test -count=1 -v -run 'TestNotices/(codex|agy)/检查没过' ./aigit-plus/aigit-agent-next。真实会话用 AIGIT_LIVE=codex 或 agy，改跑 TestLiveNotices/检查没过。

**影响：** 检查失败可能仍进主干。落地前的检查明确拒绝时四家都能阻止并通知。

**已知原因：** Codex Bash 的 tool_response 和 agy run_command 的 result 只有给模型看的文字，agy 的 error 仍为空。适配器保留未知，aigit-autoland 只有拿到明确结果才记检查结论。

**处理：** aigit-autoland 对可辨认的检查在结果未知时暂缓落地，aigit run 用本次实际执行范围和退出码认定。Mac 真实 Codex、agy 直接检查与排队检查各复测一次，核对通知和主干文件。
