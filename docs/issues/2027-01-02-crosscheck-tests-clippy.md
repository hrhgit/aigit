---
status: open
area: aigit-crosscheck
seen: 2027-01-02 ruihuas-MacBook-Air.local 75fa2985
---

# 交叉检查的旧测试触发三处 Clippy 严格检查错误

**现象：** tests/common/mod.rs:342 触发 collapsible_if，tests/reliability_and_tell.rs:197、tests/status.rs:248 触发 needless_borrow。三处在 75fa2985ce 的原测试代码中。

**重现：** aigit run -- cargo clippy -p aigit-crosscheck --all-targets --no-deps -- -D warnings

**影响：** 阻塞带测试目标的严格检查。库和命令行可单独检查。
