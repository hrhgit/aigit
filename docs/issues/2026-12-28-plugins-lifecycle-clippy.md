---
status: fixed
area: aigit-plugins
seen: 2026-12-28 windows-wsl 53a0647b
---

# aigit-plugins 测试 lifecycle.rs 触发 clippy 告警导致全仓 clippy 失败

**现象：** aigit-plus/aigit-plugins/tests/lifecycle.rs:304:50 在 rustc 1.100.1 / clippy 0.1.100 下报 clippy::needless-borrows-for-generic-args（&fake_host_dir.join(format!("dsh{SUFFIX}"))）

**重现：** 运行 cargo clippy --all-targets -- -D warnings（稳定复现）

**影响：** 阻塞全仓 cargo clippy --all-targets -- -D warnings 验收；可临时加 --exclude aigit-plugins 验证其余包

**已知原因：** 提交 46127e974 写入的 &fake_host_dir.join(...) 多余借用
