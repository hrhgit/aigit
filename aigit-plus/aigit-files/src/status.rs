use crate::paths::{self, Directory, Label};
use crate::{NAME, POINTS};
use aigit_plugin_kit::fileclass::{Matcher, PRIVATE, Rules};
use aigit_plugin_kit::git::{self, Git, WorktreeInfo};
use aigit_plugin_kit::{Global, Result, err, now};
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Serialize)]
pub struct Exposed {
    #[serde(flatten)]
    label: Label<'static>,
    tracked: bool,
}

pub fn exposed(dir: &Path, private: &Rules, matcher: &mut Matcher) -> Result<Vec<Exposed>> {
    if private.is_empty() {
        return Ok(Vec::new());
    }
    let all = paths::ls_files(dir, &["--cached", "--others", "--exclude-standard"])?;
    let files: Vec<_> = paths::records(&all).collect();
    let matches = matcher.matches(private, &files)?;
    let mut hits: Vec<_> = files
        .into_iter()
        .zip(matches)
        .filter_map(|(path, matched)| matched.then_some(path))
        .collect();
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    hits.sort_unstable();
    hits.dedup();

    // 只在有报警时查询索引，用于区分两种处理办法。
    let index = paths::ls_files(dir, &["--cached"])?;
    let tracked: HashSet<_> = paths::records(&index).collect();
    Ok(hits
        .into_iter()
        .map(|raw| Exposed {
            label: Label::new(raw).into_owned(),
            tracked: tracked.contains(raw),
        })
        .collect())
}

const EXAMPLES: usize = 5;

pub fn warning(exposed: &[Exposed]) -> String {
    let paths = exposed
        .iter()
        .take(EXAMPLES)
        .map(|item| {
            let state = if item.tracked {
                "已跟踪"
            } else {
                "未忽略"
            };
            format!("{}（{state}）", item.label.text())
        })
        .collect::<Vec<_>>();
    let more = if exposed.len() > EXAMPLES { " 等" } else { "" };
    let mut text = format!(
        "{} 个私密文件可能进版本：{}{more}。",
        exposed.len(),
        paths.join("、")
    );
    if exposed.iter().any(|item| !item.tracked) {
        text.push_str(" 尚未忽略的，请加进 .gitignore。");
    }
    if exposed.iter().any(|item| item.tracked) {
        text.push_str(" 已被跟踪的，请用 git rm --cached 取消跟踪，再加进 .gitignore。Git 历史里还留着旧内容。");
    }
    text
}

fn check(git: &Git, worktree: &WorktreeInfo, matcher: &mut Matcher) -> Result<Vec<Exposed>> {
    let dir = &worktree.path;
    match fs::metadata(dir) {
        Ok(_) => {}
        Err(e) if !worktree.is_main && e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    if !worktree.is_main && !connected(git, dir)? {
        return Ok(Vec::new());
    }
    let private = Rules::read(&dir.join(PRIVATE))?;
    exposed(dir, &private, matcher)
}

fn connected(git: &Git, dir: &Path) -> Result<bool> {
    fs::metadata(dir.join(".git"))?;
    let dirs = git::discover_dirs(dir, false)?;
    if dirs.worktree.is_none() || dirs.common_dir != git.common_dir {
        return err(
            "repo",
            format!("{} 的 Git 工作目录无法与中心对应", dir.display()),
        );
    }
    // aigit dirs 会顺手对齐主干和关闭已消失目录的改动。
    // 这里只读 docs/core/workdir.md 记载的本机接入标记，aigit-agent 也直接读取它。
    match fs::read_to_string(dirs.git_dir.join("aigit-dir-id")) {
        Ok(id) if !id.trim().is_empty() => Ok(true),
        Ok(_) => err("config", "接入标记 aigit-dir-id 为空"),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn run(git: &Git, global: &Global) -> Result<()> {
    let registration = git.check_points(NAME, POINTS, "aigit files install")?;
    let mut alarms = Vec::new();
    let since = now();
    let mut matcher = Matcher::default();
    for worktree in git.list_worktrees(true)? {
        let directory = Directory::new(&worktree.path);
        let mut alarm = match check(git, &worktree, &mut matcher) {
            Ok(hits) if hits.is_empty() => continue,
            Ok(hits) => json!({
                "kind": "private_exposed", "text": warning(&hits), "since": since,
                "total": hits.len(), "exposed": &hits[..hits.len().min(EXAMPLES)],
            }),
            Err(e) => json!({
                "kind": "files_check_failed", "since": since, "error": e.code,
                "text": format!("无法检查私密文件：{}", e.message),
            }),
        };
        alarm["dir"] = json!(directory.dir);
        if let Some(raw) = directory.dir_raw {
            alarm["dir_raw"] = json!(raw);
        }
        alarms.push(alarm);
    }
    if global.json {
        aigit_plugin_kit::out::line(json!({
            "ok": true, "installed": registration.complete, "registration": registration,
            "alarms": alarms, "held": [],
        }));
    } else {
        aigit_plugin_kit::out::line(registration.format_status());
        if alarms.is_empty() {
            aigit_plugin_kit::out::line("没有发现可能进版本的私密文件。");
        }
        for alarm in alarms {
            let text = alarm["text"].as_str().unwrap_or_default();
            if let Some(dir) = alarm["dir"].as_str() {
                aigit_plugin_kit::out::line(format!("{dir}  {text}"));
            } else {
                aigit_plugin_kit::out::line(text);
            }
        }
    }
    Ok(())
}
