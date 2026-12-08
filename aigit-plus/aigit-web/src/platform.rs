//! 后台起服务与强制杀进程：直接复用 `aigit-plugin-kit::platform`（含 Windows 句柄继承清理）。

pub use aigit_plugin_kit::platform::{is_process_alive, kill_pid, spawn_detached};
