//! 管理 `<git-common-dir>/info/exclude` 里的项目级宿主目录（`.claude/`、`.agents/`）。
//!
//! 写入 git 公共目录的 `info/exclude`，所有工作目录共用，不改用户仓库里的 `.gitignore`。
//! 已经在 `info/exclude` 里或已被 git 跟踪的目录不动；`--remove` 时只撤掉标记块内自己加的行。

use crate::{Error, Result};
use aigit_plugin_kit::git::{self, Git};
use std::fs;
use std::path::{Path, PathBuf};

pub const START_MARKER: &str = "# aigit-setup start";
pub const END_MARKER: &str = "# aigit-setup end";
pub const MANAGED_PATTERNS: [&str; 2] = [".claude/", ".agents/"];

/// `info/exclude` 的只读检查结果。
#[derive(Debug, Clone)]
pub struct ExcludeInspection {
    pub path: PathBuf,
    /// 本次期望放进标记块里的条目（已排掉外部已有与 git 已跟踪的）。
    pub desired: Vec<String>,
    /// 现有标记块是否已与 `desired` 一致（无需改文件）。
    pub up_to_date: bool,
    /// 文件里目前是否有我们自己的标记块。
    pub has_block: bool,
}

pub fn exclude_path(git: &Git) -> PathBuf {
    git.common_dir.join("info").join("exclude")
}

/// 只读检查 `<common>/info/exclude` 是否需要写入或更新。
pub fn inspect(git: &Git, workdir: Option<&Path>) -> Result<ExcludeInspection> {
    let path = exclude_path(git);
    let content = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(Error::new(
                "io",
                format!("读取 {} 失败：{e}", path.display()),
            ));
        }
    };
    let parsed = parse_sections(&content);
    let mut desired = Vec::new();
    for &pat in &MANAGED_PATTERNS {
        if covered_by_lines(&parsed.outside, pat) || is_tracked(git, workdir, pat)? {
            continue;
        }
        desired.push(pat.to_string());
    }
    let up_to_date = if desired.is_empty() {
        !parsed.has_block
    } else {
        parsed.has_block && parsed.managed == desired
    };
    Ok(ExcludeInspection {
        path,
        desired,
        up_to_date,
        has_block: parsed.has_block,
    })
}

/// 幂等写入或更新标记块；返回是否实际改动了文件。
pub fn apply(git: &Git, workdir: Option<&Path>) -> Result<bool> {
    let insp = inspect(git, workdir)?;
    if insp.up_to_date {
        return Ok(false);
    }
    let content = match fs::read_to_string(&insp.path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(Error::new(
                "io",
                format!("读取 {} 失败：{e}", insp.path.display()),
            ));
        }
    };
    let next = rewrite_with_block(&content, &insp.desired);
    if next == content {
        return Ok(false);
    }
    write_atomic(&insp.path, &next)?;
    Ok(true)
}

/// 只撤掉自己加的 `# aigit-setup start` .. `# aigit-setup end` 块；返回是否实际改动了文件。
pub fn remove(git: &Git) -> Result<bool> {
    let path = exclude_path(git);
    let content = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(Error::new(
                "io",
                format!("读取 {} 失败：{e}", path.display()),
            ));
        }
    };
    let parsed = parse_sections(&content);
    if !parsed.has_block {
        return Ok(false);
    }
    let next = rewrite_with_block(&content, &[]);
    if next == content {
        return Ok(false);
    }
    write_atomic(&path, &next)?;
    Ok(true)
}

struct ParsedExclude {
    before: Vec<String>,
    managed: Vec<String>,
    after: Vec<String>,
    outside: Vec<String>,
    has_block: bool,
}

fn parse_sections(content: &str) -> ParsedExclude {
    let lines: Vec<&str> = content.lines().collect();
    let start_idx = lines.iter().position(|l| l.trim() == START_MARKER);
    let end_idx = start_idx.and_then(|s| {
        lines[s + 1..]
            .iter()
            .position(|l| l.trim() == END_MARKER)
            .map(|rel| s + 1 + rel)
    });
    if let (Some(s), Some(e)) = (start_idx, end_idx) {
        let before: Vec<String> = lines[..s].iter().map(|l| (*l).to_string()).collect();
        let managed: Vec<String> = lines[s + 1..e]
            .iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let after: Vec<String> = lines[e + 1..].iter().map(|l| (*l).to_string()).collect();
        let mut outside = before.clone();
        outside.extend(after.iter().cloned());
        ParsedExclude {
            before,
            managed,
            after,
            outside,
            has_block: true,
        }
    } else {
        let all: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
        ParsedExclude {
            before: all.clone(),
            managed: Vec::new(),
            after: Vec::new(),
            outside: all,
            has_block: false,
        }
    }
}

fn rewrite_with_block(content: &str, desired: &[String]) -> String {
    let mut parsed = parse_sections(content);
    let mut out: Vec<String> = Vec::new();
    if desired.is_empty() {
        // 移除标记块，同时清掉块前顺手加的一个多余空行（不动用户自己的其它空行）。
        if parsed.after.is_empty()
            && parsed.before.last().is_some_and(|l| l.is_empty())
            && parsed.before.len() >= 2
        {
            parsed.before.pop();
        }
        out.extend(parsed.before);
        out.extend(parsed.after);
    } else {
        out.extend(parsed.before);
        if !parsed.has_block && !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.push(START_MARKER.to_string());
        out.extend(desired.iter().cloned());
        out.push(END_MARKER.to_string());
        out.extend(parsed.after);
    }
    if out.is_empty() {
        String::new()
    } else {
        let mut text = out.join("\n");
        text.push('\n');
        text
    }
}

fn covered_by_lines(lines: &[String], pattern: &str) -> bool {
    let target = pattern.trim_matches('/');
    lines.iter().any(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return false;
        }
        trimmed.trim_matches('/') == target
    })
}

fn is_tracked(git: &Git, workdir: Option<&Path>, pattern: &str) -> Result<bool> {
    let target = pattern.trim_matches('/');
    if let Some(wt) = workdir {
        let mut cmd = git::command(wt);
        cmd.args(["ls-files", "--", target]);
        let out = git::output(&mut cmd, None)?;
        if out.code == 0 {
            return Ok(!out.text().is_empty());
        }
    }
    let out = git.run(&["ls-tree", "--name-only", "HEAD", "--", target])?;
    Ok(out.code == 0 && !out.text().is_empty())
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::new("io", format!("创建目录 {} 失败：{e}", parent.display())))?;
    }
    let tmp = path.with_file_name(format!("exclude.{}.tmp", std::process::id()));
    fs::write(&tmp, content)
        .map_err(|e| Error::new("io", format!("写入 {} 失败：{e}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::new("io", format!("更新 {} 失败：{e}", path.display()))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TmpRepo(PathBuf);

    impl TmpRepo {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "aigit-setup-exclude-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            assert!(
                Command::new("git")
                    .current_dir(&dir)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            Self(dir)
        }
    }

    impl Drop for TmpRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn apply_and_remove_preserves_user_lines_and_skips_tracked_or_existing() {
        let tmp = TmpRepo::new("basic");
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        fs::write(&ex, "# user header\n*.log\n.claude/\n").unwrap();

        // `.claude/` 已经由用户写了，只加 `.agents/`。
        assert!(apply(&g, Some(&tmp.0)).unwrap());
        let text = fs::read_to_string(&ex).unwrap();
        assert!(text.contains("*.log\n.claude/\n"), "{text}");
        assert!(
            text.contains("# aigit-setup start\n.agents/\n# aigit-setup end\n"),
            "{text}"
        );

        // 幂等重跑无改动。
        assert!(!apply(&g, Some(&tmp.0)).unwrap());

        // `--remove` 只撤自己加的块，用户的 `.claude/` 与 `*.log` 原样留着。
        assert!(remove(&g).unwrap());
        let after = fs::read_to_string(&ex).unwrap();
        assert_eq!(after, "# user header\n*.log\n.claude/\n");
        assert!(!remove(&g).unwrap());
    }

    #[test]
    fn skips_tracked_directory_and_writes_nothing_if_all_covered() {
        let tmp = TmpRepo::new("tracked");
        fs::create_dir_all(tmp.0.join(".agents")).unwrap();
        fs::write(tmp.0.join(".agents/readme.txt"), "tracked\n").unwrap();
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["add", ".agents/readme.txt"])
                .status()
                .unwrap()
                .success()
        );
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        fs::write(&ex, "/.claude\n").unwrap();

        // `.claude` 已在 exclude、`.agents` 已被跟踪 -> 不写空标记块。
        assert!(!apply(&g, Some(&tmp.0)).unwrap());
        assert_eq!(fs::read_to_string(&ex).unwrap(), "/.claude\n");
    }
}
