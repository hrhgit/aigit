//! aigit-mergedriver：git 的合并驱动。解掉“两边在同一处各插了几行”的假冲突，
//! 配了懂语法的外部工具时先交给它。
//!
//! 和 aigit 只经 git 的配置（`merge.default`、`merge.<驱动>.driver`）来往，
//! 不依赖内核的代码。设计见 `docs/plus/mergedriver.md`。

pub mod driver;
pub mod git;
pub mod hunks;
pub mod install;
pub mod record;
pub mod status;
pub mod tool;

pub use aigit_plugin_kit::{Error, Result, err, now};

/// 插件的名字，也是 git 里驱动的名字（`merge.aigit-mergedriver.*`）和配置的前缀。
pub const NAME: &str = "aigit-mergedriver";
