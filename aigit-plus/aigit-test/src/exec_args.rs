use aigit_test::{Result, compare, owned};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(super) struct ExecArgs {
    /// 读写本次对照的基线文件，照常运行测试
    #[arg(long, value_name = "文件")]
    compare: Option<PathBuf>,
    /// 纳入已有块的 paths、全局文件和自动依赖
    #[arg(long, requires = "compare", value_name = "块名")]
    compare_block: Option<String>,
    /// 纳入这份文件的实际内容，含测试程序、辅助程序和数据文件，可重复
    #[arg(long, requires = "compare", value_name = "文件")]
    compare_input: Vec<PathBuf>,
    /// 核对本次生成的 JUnit 报告，启动前该路径须不存在
    #[arg(long, requires = "compare", value_name = "文件")]
    compare_report: Option<PathBuf>,
    #[arg(last = true, required = true, value_name = "命令及参数")]
    pub(super) command: Vec<OsString>,
}

impl ExecArgs {
    pub(super) fn run(&self, start: &Path, json: bool) -> Result<i32> {
        let comparison = self.compare.as_deref().map(|baseline| compare::Options {
            baseline,
            block: self.compare_block.as_deref(),
            inputs: &self.compare_input,
            report: self.compare_report.as_deref(),
        });
        owned::exec(start, &self.command, json, comparison)
    }
}
