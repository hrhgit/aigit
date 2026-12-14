//! 管理 `<git-common-dir>/info/exclude` 里本程序维护的标记块。
//!
//! 写入 git 公共目录的 `info/exclude`，所有工作目录共用，不改用户仓库里的 `.gitignore`。
//! 块里只放根锚定、已转义的精确路径：实际要装项目级生成物的宿主各一条（`claude` 是
//! `/.claude/settings.json`，`agy` 是 `/.agents/plugins/aigit-agent/`），不整棵忽略 `.claude/`、`.agents/`，
//! 用户自己的技能、配置照常被 git 看见。没装宿主就不写块。已在块外被用户忽略或已被 git 跟踪的路径不写；
//! 要新加的行若会盖住某个工作树里原来就看得见、又不是本程序创建的已有文件（用户预先放的配置），也不写，
//! 并说明（`info/exclude` 各工作树共用，没法只忽略其中一处）。
//! 撤掉块里的行（含旧版的整棵 `.claude/`、`.agents/`）前先盘点所有工作树，把会因此暴露的已有文件
//! 改成精确行留着（`exclude_protect`）；盘点不了就整块保持原样并说明。块外用户写的行从不改动。
//! 安装、重跑、`dir_connected`、预演和卸载都经 [`plan`] 算出同一份结果，实跑时按当时的盘面重算。

use crate::exclude_protect::{self, Protection};
use crate::{Error, Result};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{self, Git};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const START_MARKER: &str = "# aigit-setup start";
pub const END_MARKER: &str = "# aigit-setup end";
pub const EXCLUDE_REL: &str = "info/exclude";

const EXCLUDE_LOCK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_EXCLUDE_RETRIES: usize = 8;
const ENV_TEST_PAUSE: &str = "AIGIT_SETUP_EXCLUDE_TEST_PAUSE";

/// 一次对标记块的规划（只读算出，[`apply`] 照它写）。
#[derive(Debug, Clone)]
pub struct ExcludePlan {
    pub path: PathBuf,
    /// 规划后的块内容（为空表示不要块）。
    pub lines: Vec<String>,
    /// 其中为保护已有文件而留下的精确行。
    pub protect: Vec<String>,
    /// 块已经是这个样子，不用写。
    pub up_to_date: bool,
    /// 文件里目前是否有标记块。
    pub has_block: bool,
    /// 盘点不了或有歧义而保持原规则时的原因。
    pub held: Option<String>,
    /// 因已有可见的非本程序文件而没加的宿主行，及挡住它的文件（`工作树:路径`）或盘点失败的原因。
    pub skipped: Vec<(String, Vec<String>)>,
}

impl ExcludePlan {
    /// 给人看的附注：保护了哪些已有文件、为什么保持原规则（只列路径）。
    pub fn note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(why) = &self.held {
            parts.push(format!("保持原有忽略规则：{why}"));
        }
        for (line, by) in &self.skipped {
            parts.push(format!(
                "不加 {line}：这些已有文件原来就被 git 看见、不是本程序创建的，不强行忽略（其它目录里本程序新生成的同名文件也会被看见）：{}",
                by.join("、")
            ));
        }
        if !self.protect.is_empty() {
            parts.push(format!(
                "为免已有文件突然被 git 看见，继续忽略：{}",
                self.protect.join("、")
            ));
        }
        (!parts.is_empty()).then(|| parts.join("；"))
    }
}

pub fn exclude_path(git: &Git) -> PathBuf {
    git.common_dir.join("info").join("exclude")
}

/// 与跨工作树、跨语言写者共用的 `info/exclude` 排他锁路径（`<规范化 common_dir>/aigit-info-exclude.lock`）。
pub fn lock_path(git: &Git) -> Result<PathBuf> {
    fsutil::common_file_lock_path(&git.common_dir, EXCLUDE_REL)
        .map_err(|e| Error::new("lock", format!("无法解析 info/exclude 锁路径：{e}")))
}

/// 宿主生成物路径（`aigit.generated` 的写法）对应的块内行。
pub fn host_line(root: &str) -> Option<String> {
    exclude_protect::anchored(root, root.ends_with('/'))
}

/// 规划标记块：`roots` 是要装或还留着项目级生成物的宿主路径（`aigit.generated` 写法）。
pub fn plan(git: &Git, workdir: Option<&Path>, roots: &[String]) -> Result<ExcludePlan> {
    let path = exclude_path(git);
    let content = read_exclude(&path)?;
    let parsed = parse_sections(&content);
    plan_from_parsed(git, workdir, path, &parsed, roots)
}

fn plan_from_parsed(
    git: &Git,
    workdir: Option<&Path>,
    path: PathBuf,
    parsed: &ParsedExclude,
    roots: &[String],
) -> Result<ExcludePlan> {
    let mut desired: Vec<String> = Vec::new();
    let mut skipped = Vec::new();
    for root in roots {
        let Some(line) = host_line(root) else {
            continue;
        };
        if desired.contains(&line)
            || covered_by_lines(&parsed.outside, root)
            || is_tracked(git, workdir, root)?
        {
            continue;
        }
        // 块里已有的行照留（它盖住的文件现在本就看不见）；新加的行不能把原来可见的已有文件藏起来。
        if !parsed.managed.contains(&line) {
            match exclude_protect::visible_foreign(git, root) {
                Ok(by) if by.is_empty() => {}
                Ok(by) => {
                    skipped.push((line, by));
                    continue;
                }
                Err(why) => {
                    skipped.push((line, vec![why]));
                    continue;
                }
            }
        }
        desired.push(line);
    }
    desired.sort();
    let dropped: Vec<(usize, String)> = parsed
        .managed_numbered
        .iter()
        .filter(|(_, l)| !desired.contains(l))
        .cloned()
        .collect();
    let (mut protect, held) = if dropped.is_empty() {
        (Vec::new(), None)
    } else {
        match exclude_protect::protect(git, &path, &dropped, &desired)? {
            Protection::Lines(lines) => (lines, None),
            Protection::Held(why) => (Vec::new(), Some(why)),
        }
    };
    protect.sort();
    let mut lines = if held.is_some() {
        parsed.managed.clone()
    } else {
        desired.clone()
    };
    for l in desired.iter().chain(protect.iter()) {
        if !lines.contains(l) {
            lines.push(l.clone());
        }
    }
    if held.is_none() {
        lines.sort();
    }
    let protect: Vec<String> = protect
        .into_iter()
        .filter(|l| !desired.contains(l))
        .collect();
    let up_to_date = lines == parsed.managed && (parsed.has_block || lines.is_empty());
    Ok(ExcludePlan {
        path,
        lines,
        protect,
        up_to_date,
        has_block: parsed.has_block,
        held,
        skipped,
    })
}

/// 按当时的盘面重算并写入；返回（是否改了文件，规划）。
///
/// 扫描、Git 查询与工作树盘点都在锁外完成；仅对“重读最新文件、合并本方块、原子落盘”
/// 的短临界区持 `<common_dir>/aigit-info-exclude.lock`。
pub fn apply(git: &Git, workdir: Option<&Path>, roots: &[String]) -> Result<(bool, ExcludePlan)> {
    apply_with_roots(git, workdir, |_| roots.to_vec())
}

/// 与 [`apply`] 相同，但每次在锁外规划前按当前块里已有的宿主路径现算目标 `roots`，
/// 避免同属 `# aigit-setup` 块的并发增删互相覆盖。
pub fn apply_with_roots(
    git: &Git,
    workdir: Option<&Path>,
    mut build_roots: impl FnMut(Vec<String>) -> Vec<String>,
) -> Result<(bool, ExcludePlan)> {
    let lock_file = lock_path(git)?;
    for _ in 0..MAX_EXCLUDE_RETRIES {
        let path = exclude_path(git);
        let initial_content = read_exclude(&path)?;
        let initial_parsed = parse_sections(&initial_content);
        let roots = build_roots(extract_roots(&initial_parsed.managed));
        let plan = plan_from_parsed(git, workdir, path, &initial_parsed, &roots)?;
        if plan.up_to_date {
            return Ok((false, plan));
        }
        test_pause("after_plan");

        let _guard =
            fsutil::try_lock_common_file_within(&git.common_dir, EXCLUDE_REL, EXCLUDE_LOCK_TIMEOUT)
                .map_err(|e| Error::new("lock", format!("无法锁定 {}：{e}", lock_file.display())))?
                .ok_or_else(|| {
                    Error::new(
                        "lock",
                        format!(
                            "等待 {} 锁超时，另一处 info/exclude 写入仍在进行，请稍后重试",
                            lock_file.display()
                        ),
                    )
                })?;
        test_pause("in_lock");

        ensure_exclude_safe(&git.common_dir, &plan.path)?;
        let current = read_exclude(&plan.path)?;
        let cur_parsed = parse_sections(&current);
        let block_changed = cur_parsed.has_block != initial_parsed.has_block
            || cur_parsed.managed != initial_parsed.managed;
        let coverage_changed = roots.iter().any(|r| {
            covered_by_lines(&cur_parsed.outside, r) != covered_by_lines(&initial_parsed.outside, r)
        });
        if block_changed || coverage_changed {
            drop(_guard);
            continue;
        }
        let next = rewrite_with_block(&current, &plan.lines);
        if next == current {
            return Ok((false, plan));
        }
        write_atomic(&plan.path, &next)?;
        return Ok((true, plan));
    }
    Err(Error::new(
        "lock",
        format!(
            "更新 {} 时持续发生并发修改，请稍后重试",
            exclude_path(git).display()
        ),
    ))
}

/// 块里现有的宿主行对应的生成物路径（给只往块里添、不撤的场合用，如 `dir_connected`）。
pub fn current_roots(git: &Git) -> Result<Vec<String>> {
    let parsed = parse_sections(&read_exclude(&exclude_path(git))?);
    Ok(extract_roots(&parsed.managed))
}

fn extract_roots(managed: &[String]) -> Vec<String> {
    managed
        .iter()
        .filter_map(|l| {
            let root = l.trim_start_matches('/');
            crate::hosts::Host::ALL
                .iter()
                .filter_map(|h| h.generated_pattern())
                .find(|p| *p == root)
                .map(str::to_string)
        })
        .collect()
}

fn ensure_exclude_safe(common_dir: &Path, path: &Path) -> Result<()> {
    let info_dir = common_dir.join("info");
    if let Ok(meta) = fs::symlink_metadata(&info_dir)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(Error::new(
            "io",
            format!("{} 是符号链接或非普通目录，拒绝写入", info_dir.display()),
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(Error::new(
            "io",
            format!("{} 是符号链接或非普通文件，拒绝覆盖", path.display()),
        ));
    }
    Ok(())
}

fn test_pause(point: &str) {
    let Ok(spec) = std::env::var(ENV_TEST_PAUSE) else {
        return;
    };
    let Some(dir) = spec.split(',').find_map(|item| {
        let (name, path) = item.split_once(':')?;
        (name.trim() == point && !path.is_empty()).then(|| PathBuf::from(path))
    }) else {
        return;
    };
    static FIRED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let key = format!("{point}:{}", dir.display());
    let mut fired = FIRED
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !fired.insert(key) {
        return;
    }
    drop(fired);
    let _ = fs::create_dir_all(&dir);
    let _ = fsutil::write_atomic(&dir.join("reached"), b"1\n", false, false);
    let go = dir.join("go");
    let _ = fsutil::wait_backoff(
        Duration::from_secs(30),
        Duration::from_millis(2),
        Duration::from_millis(20),
        || Ok::<Option<()>, ()>(go.exists().then_some(())),
    );
}

fn read_exclude(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(Error::new(
            "io",
            format!("读取 {} 失败：{e}", path.display()),
        )),
    }
}

struct ParsedExclude {
    before: Vec<String>,
    managed: Vec<String>,
    /// 块内各行及其 1 起行号。
    managed_numbered: Vec<(usize, String)>,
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
        let managed_numbered: Vec<(usize, String)> = lines[s + 1..e]
            .iter()
            .enumerate()
            .map(|(i, l)| (s + 2 + i, l.trim().to_string()))
            .filter(|(_, l)| !l.is_empty())
            .collect();
        let managed: Vec<String> = managed_numbered.iter().map(|(_, l)| l.clone()).collect();
        let after: Vec<String> = lines[e + 1..].iter().map(|l| (*l).to_string()).collect();
        let mut outside = before.clone();
        outside.extend(after.iter().cloned());
        ParsedExclude {
            before,
            managed,
            managed_numbered,
            after,
            outside,
            has_block: true,
        }
    } else {
        let all: Vec<String> = lines.iter().map(|l| (*l).to_string()).collect();
        ParsedExclude {
            before: all.clone(),
            managed: Vec::new(),
            managed_numbered: Vec::new(),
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

/// 块外用户写的行是否已经忽略了 `pattern`：同一路径，或它的某一级上层目录（不解析通配符）。
fn covered_by_lines(lines: &[String], pattern: &str) -> bool {
    let target = pattern.trim_matches('/');
    lines.iter().any(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
            return false;
        }
        let line = trimmed.trim_matches('/');
        target == line
            || (target.starts_with(line) && target.as_bytes().get(line.len()) == Some(&b'/'))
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
    fsutil::write_atomic(path, content.as_bytes(), true, false)
        .map_err(|e| Error::new("io", format!("更新 {} 失败：{e}", path.display())))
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

    fn roots() -> Vec<String> {
        vec![
            ".claude/settings.json".to_string(),
            ".agents/plugins/aigit-agent/".to_string(),
        ]
    }

    #[test]
    fn apply_writes_exact_lines_preserves_user_lines_and_removes_only_own_block() {
        let tmp = TmpRepo::new("basic");
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        fs::write(&ex, "# user header\n*.log\n.claude/\n").unwrap();

        // `.claude/` 已由用户整棵忽略：只加 agy 的精确行。
        let (changed, plan) = apply(&g, Some(&tmp.0), &roots()).unwrap();
        assert!(changed);
        assert!(plan.protect.is_empty() && plan.held.is_none());
        let text = fs::read_to_string(&ex).unwrap();
        assert!(text.contains("*.log\n.claude/\n"), "{text}");
        assert!(
            text.contains(
                "# aigit-setup start\n/.agents/plugins/aigit-agent/\n# aigit-setup end\n"
            ),
            "{text}"
        );

        // 幂等重跑无改动。
        assert!(!apply(&g, Some(&tmp.0), &roots()).unwrap().0);

        // 没有宿主生成物要忽略：撤掉自己的块，用户的行原样留着。
        assert!(apply(&g, Some(&tmp.0), &[]).unwrap().0);
        assert_eq!(
            fs::read_to_string(&ex).unwrap(),
            "# user header\n*.log\n.claude/\n"
        );
        assert!(!apply(&g, Some(&tmp.0), &[]).unwrap().0);
    }

    #[test]
    fn skips_tracked_directory_and_writes_nothing_if_all_covered() {
        let tmp = TmpRepo::new("tracked");
        fs::create_dir_all(tmp.0.join(".agents/plugins/aigit-agent")).unwrap();
        fs::write(
            tmp.0.join(".agents/plugins/aigit-agent/readme.txt"),
            "tracked\n",
        )
        .unwrap();
        assert!(
            Command::new("git")
                .current_dir(&tmp.0)
                .args(["add", ".agents/plugins/aigit-agent/readme.txt"])
                .status()
                .unwrap()
                .success()
        );
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        fs::write(&ex, "/.claude\n").unwrap();

        // `.claude` 已在 exclude、agy 插件目录已被跟踪 -> 不写空标记块。
        assert!(!apply(&g, Some(&tmp.0), &roots()).unwrap().0);
        assert_eq!(fs::read_to_string(&ex).unwrap(), "/.claude\n");
    }

    #[test]
    fn apply_with_roots_preserves_other_blocks_and_recomputes_own_block() {
        let tmp = TmpRepo::new("recompute");
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        fs::write(
            &ex,
            "# user\n*.log\n\n# other-host start\n/.other/cfg.json\n# other-host end\n",
        )
        .unwrap();

        let (changed1, _) = apply_with_roots(&g, Some(&tmp.0), |mut cur| {
            cur.push(".agents/plugins/aigit-agent/".into());
            cur
        })
        .unwrap();
        assert!(changed1);

        let (changed2, _) = apply_with_roots(&g, Some(&tmp.0), |mut cur| {
            cur.push(".claude/settings.json".into());
            cur
        })
        .unwrap();
        assert!(changed2);

        let text = fs::read_to_string(&ex).unwrap();
        assert!(text.contains("# user\n*.log\n"), "{text}");
        assert!(
            text.contains("# other-host start\n/.other/cfg.json\n# other-host end\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "# aigit-setup start\n/.agents/plugins/aigit-agent/\n/.claude/settings.json\n# aigit-setup end\n"
            ),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_rejects_symlinked_exclude_without_overwriting_target() {
        let tmp = TmpRepo::new("symlink-exclude");
        let g = Git::discover(&tmp.0, false).unwrap();
        let ex = exclude_path(&g);
        let outside = tmp.0.join("outside.txt");
        fs::write(&outside, "# keep\n").unwrap();
        let _ = fs::remove_file(&ex);
        std::os::unix::fs::symlink(&outside, &ex).unwrap();

        let err = apply(&g, Some(&tmp.0), &roots()).unwrap_err();
        assert!(err.message.contains("符号链接"), "{}", err.message);
        assert!(fs::symlink_metadata(&ex).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "# keep\n");
    }
}
