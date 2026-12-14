//! 真实进程屏障回归：验证不同宿主/写者并发更新同一 `<common_dir>/info/exclude` 时
//! 通过 `<canon_common_dir>/aigit-info-exclude.lock` 避免丢失更新、覆盖或误删：
//! 1. `aigit-agent host setup` 并行调用 `claude`（Rust，`aigit-setup::exclude`）与 `demo`（Python）；
//! 2. 跨工作树（主工作树与 linked worktree）的反向并发写入；
//! 3. 安装/更新与移除组合（双向）以及同块并发重算；
//! 4. 锁忙超时与符号链接锁必须显式报错，绝不静默跳过；只读预演/检查不创建锁且不被写锁阻塞。

mod common;
#[path = "exclude_concurrency/harness.rs"]
mod harness;
#[path = "exclude_concurrency/lock_errors.rs"]
mod lock_errors;
#[path = "exclude_concurrency/parallel_hosts.rs"]
mod parallel_hosts;
#[path = "exclude_concurrency/update_remove.rs"]
mod update_remove;
