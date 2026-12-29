---
status: open
area: aigit-agent
seen: 2026-12-29 ruihuas-MacBook-Air.local 17938109
---

# 改了 .cargo/config 后仍可能收到主干编译提示

**现象：** 改前 17938109 和多会话版在 compiler_hint.rs:143 都收到“不是你改出来的，主干检查会处理”。

**重现：** cargo test -p aigit-agent --test all compiler_hint::changed_build_configuration_prevents_hint

**影响：** 可能把本地编译环境造成的错误误认为主干错误。
