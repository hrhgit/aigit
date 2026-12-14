//! 平台相关调用全部集中在 `aigit_plugin_kit::platform`；这里只做薄转发，
//! 避免重复维护两份 OS 专有实现。

pub use aigit_plugin_kit::platform::{
    ProcessGroupChild, home_dir, is_process_alive, system_git_config,
};
