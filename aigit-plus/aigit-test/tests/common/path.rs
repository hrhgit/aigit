//! The `PATH` every program a test starts sees: the test's own program
//! directories first, then the inherited `PATH` without any directory that
//! holds an aigit program (`aigit` or `aigit-*`). An aigit installed on the
//! machine running the tests is never found, so the programs a test uses are
//! the ones just built, and one the test leaves out is not there at all.
//! Keep the copies in `crates/aigit/tests/common/path.rs`,
//! `aigit-plus/aigit-agent/tests/common/path.rs` and
//! `aigit-plus/aigit-test/tests/common/path.rs` the same.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub fn test_path(own: impl IntoIterator<Item = PathBuf>) -> OsString {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&inherited)
        .filter(|dir| !holds_aigit(dir))
        .collect();
    // git and sh are what every test needs from the system; say so plainly
    // instead of failing somewhere later.
    for tool in ["git", "sh"] {
        assert!(
            kept.iter().any(|dir| has_program(dir, tool)),
            "{tool} is only on PATH next to an installed aigit program; \
             the tests leave those directories out of PATH"
        );
    }
    std::env::join_paths(own.into_iter().chain(kept)).unwrap()
}

fn holds_aigit(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        let suffix = std::env::consts::EXE_SUFFIX;
        let stem = match name.strip_suffix(suffix) {
            Some(stem) if !suffix.is_empty() => stem,
            _ => &name,
        };
        (stem == "aigit" || stem.starts_with("aigit-")) && e.path().is_file()
    })
}

fn has_program(dir: &Path, name: &str) -> bool {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
        .is_file()
}
