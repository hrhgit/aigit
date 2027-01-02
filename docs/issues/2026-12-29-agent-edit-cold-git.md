---
status: wontfix
area: aigit-agent
seen: 2026-12-29 ruihuas-MacBook-Air.local 17938109
seen: 2026-12-29 claude-code-dev e524d67b
seen: 2026-12-31 ruihuas-MacBook-Air.local bb81e2b1
seen: 2027-01-02 ruihuas-MacBook-Air.local 7e6a90b4
---

# 首次普通 Edit 的 PreToolUse 会启动 Git

**现象：** 改动前 17938109 和多会话版均在 core_speed.rs:88 失败，ordinary PreToolUse Edit must not start git。

**重现：** cargo test -p aigit-agent --test all core_speed::ordinary_pre_tool_use_short_circuits_with_zero_git

**影响：** 首次编辑要多等 Git 进程。

**2027-01-02 复测与取舍：** 首次 Edit 的 PreToolUse 冷启动约 102 ms，读取一次 Git 配置和一次主干规则；服务已启动后约 10 ms，启动 0 个 Git。负责人确认接受这次性的启动耗时。测试现在要求冷启动恰好读取一次配置和一次规则，之后编辑不启动 Git。按已接受的行为结案。

**处理：** 负责人确认接受约 100 毫秒的一次性冷启动读取。保留测试对冷启动各一次读取、热启动零次 Git 的要求。
