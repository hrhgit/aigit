//! aigit-mergedriver：git 的合并驱动。解掉“两边在同一处各插了几行”的假冲突，
//! 配了懂语法的外部工具时先交给它。
//!
//! 和 aigit 只经 git 的配置（`merge.default`、`merge.<驱动>.driver`、`aigit.status`）来往，
//! 不依赖内核的代码。设计见 `docs/plus/mergedriver.md`。

pub mod driver;
pub mod git;
pub mod hunks;
pub mod install;
pub mod record;
pub mod status;
pub mod tool;

use aigit_plugin_kit::aigit::Point;
pub use aigit_plugin_kit::{Error, Result, err, now};

/// 插件程序名，也是 git 里驱动的名字（`merge.aigit-mergedriver.*`）和配置的前缀。
pub const NAME: &str = "aigit-mergedriver";

/// 在 aigit 插件系统里登记用的短名（`aigit plugin add mergedriver --status`）。
pub const PLUGIN_NAME: &str = "mergedriver";

/// `install` 登记、`uninstall` 撤掉的 aigit 钩子点清单。
pub const REGISTER_POINTS: &[Point] = &[Point::Status];
