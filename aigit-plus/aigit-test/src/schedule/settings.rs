//! The queue limit is a user setting shared by all repositories on the machine.

use aigit_plugin_kit::{Error, Result, git, platform};
use std::path::Path;

const KEY: &str = "aigit-test.maxConcurrent";

#[derive(Default)]
pub(super) struct Limit {
    stamp: Option<platform::FileStamp>,
    value: usize,
}

impl Limit {
    pub(super) fn read(&mut self, home: &Path) -> Result<usize> {
        let path = home.join("config");
        let stamp = platform::file_stamp(&path);
        if stamp != self.stamp {
            self.value = if path.try_exists()? {
                let output = git::output(
                    git::command(home)
                        .args(["config", "--file"])
                        .arg(&path)
                        .args(["--get", KEY]),
                    None,
                )?;
                if output.code == 1 {
                    0
                } else {
                    output
                        .checked(|| format!("读取 {KEY}"))?
                        .text()
                        .parse()
                        .map_err(|_| Error::new("config", format!("{KEY} 必须是非负整数")))?
                }
            } else {
                0
            };
            self.stamp = stamp;
        }
        Ok(self.value)
    }
}

pub(super) fn set(home: &Path, limit: usize) -> Result<()> {
    std::fs::create_dir_all(home)?;
    git::output(
        git::command(home)
            .args(["config", "--file"])
            .arg(home.join("config"))
            .args([KEY, &limit.to_string()]),
        None,
    )?
    .checked(|| format!("设置 {KEY}"))?;
    Ok(())
}
