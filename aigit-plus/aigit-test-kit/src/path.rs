//! 每次继承当前 PATH。每个测试线程只对发生变化的目录重新枚举程序名。

use aigit_plugin_kit::platform::{FileStamp, file_stamp};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

/// 测试专用的 `PATH`：把测试自己的程序目录放最前面，后面接继承的 `PATH`，
/// 但过滤掉任何包含已安装 `aigit` 或 `aigit-*` 程序的目录，防止宿主机上的旧版本混入测试。
pub fn test_path(own: impl IntoIterator<Item = PathBuf>) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    thread_local! {
        static SEARCH: RefCell<SearchPath> = RefCell::default();
    }
    let kept = SEARCH.with_borrow_mut(|search| search.filtered(&inherited));
    for tool in ["git", "sh"] {
        assert!(
            kept.iter().any(|dir| has_program(dir, tool)),
            "{tool} 只出现在含已装 aigit 程序的 PATH 目录里；测试会过滤掉这些目录"
        );
    }
    std::env::join_paths(own.into_iter().chain(kept)).unwrap()
}

#[derive(Default)]
struct SearchPath {
    candidates: HashMap<PathBuf, (FileStamp, Vec<PathBuf>)>,
    #[cfg(test)]
    scans: usize,
}

impl SearchPath {
    fn filtered(&mut self, inherited: &OsStr) -> Vec<PathBuf> {
        std::env::split_paths(inherited)
            .filter(|dir| !self.holds_aigit(dir))
            .collect()
    }

    fn holds_aigit(&mut self, dir: &Path) -> bool {
        let stamp = file_stamp(dir).filter(|s| s.modified != 0);
        if let Some((cached, names)) = self.candidates.get(dir)
            && stamp == Some(*cached)
        {
            // 符号链接的目标能在目录外增删，每次都核实候选名是否指向文件。
            return names.iter().any(|path| path.is_file());
        }

        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        #[cfg(test)]
        {
            self.scans += 1;
        }
        let mut complete = true;
        let mut names = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let stem = name
                .strip_suffix(std::env::consts::EXE_SUFFIX)
                .unwrap_or(&name);
            if stem == "aigit" || stem.starts_with("aigit-") {
                names.push(entry.path());
            }
        }
        let found = names.iter().any(|path| path.is_file());
        // 有些文件系统的修改时间只精确到两秒。同一刻度内新增程序可能看不出变化，
        // 目录刚变过时直接用这次扫描结果，下次再扫。
        if complete
            && let Some(stamp) = stamp
            && fs::metadata(dir)
                .and_then(|meta| meta.modified())
                .is_ok_and(|time| time.elapsed().is_ok_and(|age| age.as_secs() >= 2))
        {
            self.candidates.insert(dir.to_owned(), (stamp, names));
        }
        found
    }
}

fn has_program(dir: &Path, name: &str) -> bool {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
        .is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_order_and_installed_programs_follow_the_current_directories() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(first.join("aigitish"), "").unwrap();
        let mut search = SearchPath::default();
        let path = std::env::join_paths([first.as_path(), second.as_path()]).unwrap();
        assert_eq!(search.filtered(&path), [first.as_path(), second.as_path()]);
        let reordered =
            std::env::join_paths([second.as_path(), first.as_path(), second.as_path()]).unwrap();
        assert_eq!(
            search.filtered(&reordered),
            [second.as_path(), first.as_path(), second.as_path()]
        );
        let installed = first.join(format!("AiGit-test{}", std::env::consts::EXE_SUFFIX));
        fs::write(&installed, "").unwrap();
        assert_eq!(search.filtered(&path), [second.as_path()]);
        fs::remove_file(installed).unwrap();
        assert_eq!(search.filtered(&path), [first.as_path(), second.as_path()]);

        fs::rename(&second, root.path().join("old")).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(second.join("aigit"), "").unwrap();
        assert_eq!(search.filtered(&path), [first.as_path()]);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_target_can_change_outside_the_cached_directory() {
        use std::time::{Duration, UNIX_EPOCH};

        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let target = root.path().join("target");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(&target, bin.join("aigit")).unwrap();
        fs::File::open(&bin)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(123456))
            .unwrap();
        let mut search = SearchPath::default();
        assert!(!search.holds_aigit(&bin));
        fs::write(&target, "").unwrap();
        assert!(search.holds_aigit(&bin));
        fs::remove_file(target).unwrap();
        assert!(!search.holds_aigit(&bin));
        assert_eq!(search.scans, 1);
        fs::write(bin.join("aigit-new"), "").unwrap();
        assert!(search.holds_aigit(&bin));
        assert_eq!(search.scans, 2);
    }
}
