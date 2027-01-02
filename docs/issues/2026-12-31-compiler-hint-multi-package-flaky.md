---
status: fixed
area: aigit-agent
seen: 2026-12-31 claude-code-dev fdc071fd
---

# 负载高时 compiler_hint 的多包用例偶尔收不到主干编译提示

**现象：** compiler_hint::every_failing_package_must_be_disjoint 在 compiler_hint.rs:160 期望提示出现 1 次，实际 0 次，回复是空的。整批跑失败一次，单独复跑通过。

**重现：** 2 核机器、同时有别的编译时整批跑 cargo test -p aigit-agent --test all，不是每次都有

**影响：** 整批测试偶尔多一条失败，单独复跑可排除

**已知原因：** 没查

**处理：** 修复 Codex 未提供命令退出码时从 Cargo 结构化 build-finished 结果确认失败。真实 Cargo 回归覆盖 app 和 peer 同时失败仅提示一次，以及修改 peer 后不再提示。
