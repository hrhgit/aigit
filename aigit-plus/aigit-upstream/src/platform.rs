//! 平台能力统一复用 `aigit-plugin-kit::platform`（主机名、shell 命令与进程起停）。

pub use aigit_plugin_kit::platform::{
    hostname, is_process_alive as is_alive, shell_command, spawn_detached,
    terminate_pid as kill_pid,
};
