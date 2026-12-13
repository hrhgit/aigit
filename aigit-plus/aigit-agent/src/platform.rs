//! 平台相关调用全部集中在 `aigit_plugin_kit::platform`；这里只做薄转发，
//! 避免重复维护两份 OS 专有实现。

pub use aigit_plugin_kit::platform::{
    ProcessGroupChild, home_dir, is_process_alive, local_socket_connectable, send_local_socket,
    system_git_config,
};

#[cfg(test)]
pub(crate) use aigit_plugin_kit::platform::{
    bind_test_local_socket, grandchild_sleep_command, kill_pid, sleep_command,
};
