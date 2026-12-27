//! 改动的经过和落地提交的标题、文件。

use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// 一次落地最多列多少个文件。
const MAX_FILES: usize = 200;
/// 一条 git 命令最多问多少个提交。
const BATCH: usize = 200;

/// 一个改动到现在为止的经过。
#[derive(Default, Debug)]
pub struct Change {
    pub title: String,
    pub machine: Option<String>,
    pub agent: Option<String>,
    pub start: i64,
    /// 最后一次有动静，冲突的来去不算。
    pub last: i64,
    pub open: bool,
    /// 正和主干冲突的文件。
    pub conflict: Option<Vec<String>>,
    pub conflicts: u32,
    pub rejected: u32,
    /// 版本提交 → 记下它的时间。
    pub versions: HashMap<String, i64>,
    pub landings: Vec<Landing>,
}

#[derive(Debug)]
pub struct Landing {
    pub commit: String,
    pub time: i64,
    /// 落的那一版是什么时候记下的，用来对上是哪次请求做的。
    pub made: i64,
    pub agent: Option<String>,
}

#[derive(Default)]
pub struct Changes {
    pub all: BTreeMap<String, Change>,
}

impl Changes {
    /// 早就结束的不再留着；还开着的一直留着。
    pub fn forget_before(&mut self, since: i64) {
        self.all.retain(|_, c| c.open || c.last >= since);
    }

    pub fn landed_commits(&self) -> impl Iterator<Item = &str> {
        self.all
            .values()
            .flat_map(|c| &c.landings)
            .map(|l| l.commit.as_str())
    }
}

/// 落地提交 → 标题和文件。提交不会变，读过就留着。
#[derive(Default)]
pub struct Commits(HashMap<String, Value>);

impl Commits {
    pub fn load<'a>(&mut self, git: &Git, wanted: impl Iterator<Item = &'a str>) {
        let mut old = std::mem::take(&mut self.0);
        let mut missing = vec![];
        for commit in wanted {
            match old.remove(commit) {
                Some(v) => {
                    self.0.insert(commit.to_owned(), v);
                }
                None => missing.push(commit),
            }
        }
        for batch in missing.chunks(BATCH) {
            let mut args = vec![
                "log",
                "--no-walk=unsorted",
                "--ignore-missing",
                "--diff-merges=first-parent",
                "--name-only",
                "-z",
                "--format=%x1e%H%x1f%s%x1f",
            ];
            args.extend(batch);
            let Ok(out) = git.run(&args) else { continue };
            if out.code == 0 {
                self.parse(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }

    fn parse(&mut self, text: &str) {
        for record in text.split('\x1e').skip(1) {
            let mut fields = record.splitn(3, '\x1f');
            let (Some(commit), Some(subject), Some(rest)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let files: Vec<&str> = rest
                .split('\0')
                .map(|f| f.trim_start_matches('\n'))
                .filter(|f| !f.is_empty())
                .collect();
            let shown = &files[..files.len().min(MAX_FILES)];
            let value = json!({"subject": subject, "files": shown, "files_total": files.len()});
            self.0.insert(commit.to_owned(), value);
        }
    }

    pub fn get(&self, commit: &str) -> &Value {
        self.0.get(commit).unwrap_or(&Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_records_split_subject_and_files() {
        let mut commits = Commits::default();
        commits.parse("\x1eaa\x1f标题\x1f\0\na b.rs\0中文.md\0\x1ebb\x1f空\x1f\0");
        assert_eq!(commits.get("aa")["files"], json!(["a b.rs", "中文.md"]));
        assert_eq!(commits.get("bb")["files_total"], 0);
        assert!(commits.get("cc").is_null());
    }
}
