---
status: fixed
area: aigit-plus/aigit-agent-next
seen: 2027-01-01 ruihuas-MacBook-Air.local bff583f6
---

# 脚本插件接口未接齐，主干上的新底座服务暂时编译失败

**现象：** 在 bff583f66 编译 serve，serve/links.go:132 提示 c.link.Call undefined，另有 Link.Tell、Op.Inside、Service.scripts 等未定义。message、store 两个包在同一提交测试通过。

**重现：** 在根目录运行 aigit test exec -- go test ./aigit-plus/aigit-agent-next/serve -run TestLateTrace -count=1。

**影响：** 阻塞新底座服务与主程序的集成测试。用 7400ca4cf 的父提交 80fb3a332 加本轮消息相关改动在隔离目录重跑，TestLateTrace、TestRetryAfterDoubt 和 TestQuotedMarkIsNotAReceipt 已通过。

**已知原因：** 7400ca4cf 引入 serve/links.go 等脚本接入代码，主干尚缺该文件引用的配套定义。对应新底座第 4 步任务 5ec3689e。

**处理：** 新底座汇合后 serve、script 与主程序整包测试通过。
