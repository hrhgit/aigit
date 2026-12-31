---
status: open
area: aigit-agent
seen: 2026-12-29 ruihuas-MacBook-Air.local 17938109
seen: 2026-12-29 claude-code-dev e524d67b
seen: 2026-12-31 ruihuas-MacBook-Air.local bb81e2b1
---

# 首次普通 Edit 的 PreToolUse 会启动 Git

**现象：** 改动前 17938109 和多会话版均在 core_speed.rs:88 失败，ordinary PreToolUse Edit must not start git。

**重现：** cargo test -p aigit-agent --test all core_speed::ordinary_pre_tool_use_short_circuits_with_zero_git

**影响：** 首次编辑要多等 Git 进程。
