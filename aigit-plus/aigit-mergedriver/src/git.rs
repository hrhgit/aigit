//! 跑 git：找仓库、读写配置（共用的 `aigit_plugin_kit::git`），三方合并一个文件。

use crate::hunks::ConflictStyle;
use crate::{Result, err};
use aigit_plugin_kit::git::{command, output};
use std::path::{Path, PathBuf};

pub use aigit_plugin_kit::git::Git as Repo;

/// 插件自己记事的目录：数据目录下的 `mergedriver/`。
pub fn state_dir(repo: &Repo) -> PathBuf {
    repo.data_dir.join("mergedriver")
}

/// git 的版本，(主, 次)。
pub fn version(repo: &Repo) -> Result<(u32, u32)> {
    let text = repo.ok(&["version"])?;
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    Ok((nums.next().unwrap_or(0), nums.next().unwrap_or(0)))
}

/// 三方合并一个文件，冲突块照 `style` 与 `labels`（`[我方, 基础, 对方]`）留着，标记长 `marker`。
/// 不改任何文件，返回 `(退出码, 标准输出)`：退出码 0 表示无冲突，正数是冲突块的个数（最多 127）。
pub fn merge_file(
    cwd: &Path,
    ours: &Path,
    base: &Path,
    theirs: &Path,
    marker: usize,
    style: ConflictStyle,
    labels: [&str; 3],
) -> Result<(i32, Vec<u8>)> {
    let size = format!("--marker-size={marker}");
    let mut cmd = command(cwd);
    cmd.args(["merge-file", "-p"]);
    match style {
        ConflictStyle::Merge => {}
        ConflictStyle::Diff3 => {
            cmd.arg("--diff3");
        }
        ConflictStyle::Zdiff3 => {
            cmd.arg("--zdiff3");
        }
    }
    cmd.arg(&size)
        .args(["-L", labels[0], "-L", labels[1], "-L", labels[2]])
        .arg("--")
        .arg(ours)
        .arg(base)
        .arg(theirs);
    let out = output(&mut cmd, None)?;
    // 退出码：冲突块的个数（最多 127），负数（255 这类）是出错。
    if !(0..=127).contains(&out.code) {
        return err("git", format!("git merge-file 失败：{}", out.stderr.trim()));
    }
    Ok((out.code, out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn merge_file_preserves_custom_labels() {
        let root = std::env::temp_dir().join(format!(
            "aigit-mergedriver-git-labels-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (o, a, b) = (root.join("o"), root.join("a"), root.join("b"));
        fs::write(&o, "top\nold\nend\n").unwrap();
        fs::write(&a, "top\nours\nend\n").unwrap();
        fs::write(&b, "top\ntheirs\nend\n").unwrap();

        let (code, merged) = merge_file(
            &root,
            &a,
            &o,
            &b,
            7,
            ConflictStyle::Diff3,
            ["MY_OURS", "MY_BASE", "MY_THEIRS"],
        )
        .unwrap();
        assert_eq!(code, 1);
        let text = String::from_utf8(merged).unwrap();
        assert!(text.contains("<<<<<<< MY_OURS\n"), "{text}");
        assert!(text.contains("||||||| MY_BASE\n"), "{text}");
        assert!(text.contains(">>>>>>> MY_THEIRS\n"), "{text}");

        let _ = fs::remove_dir_all(&root);
    }
}
