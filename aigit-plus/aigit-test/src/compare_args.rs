//! The options of `aigit test compare`.

use aigit_test::{Result, compare};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub(super) struct CompareArgs {
    /// 读写本次对照的基线文件
    #[arg(long, value_name = "文件")]
    baseline: PathBuf,
    /// 纳入已有块的 paths、全局文件和自动依赖
    #[arg(long, value_name = "块名")]
    block: Option<String>,
    /// 纳入这份文件的实际内容，含测试程序、辅助程序和数据文件，可重复
    #[arg(long, value_name = "文件")]
    input: Vec<PathBuf>,
    /// 核对本次生成的 JUnit 报告，启动前该路径须不存在
    #[arg(long, value_name = "文件")]
    report: Option<PathBuf>,
    #[arg(last = true, required = true, value_name = "命令及参数")]
    command: Vec<OsString>,
}

impl CompareArgs {
    pub(super) fn run(&self, start: &Path, json: bool) -> Result<i32> {
        let options = compare::Options {
            baseline: &self.baseline,
            block: self.block.as_deref(),
            inputs: &self.input,
            report: self.report.as_deref(),
        };
        compare::run(start, &self.command, json, options)
    }
}
