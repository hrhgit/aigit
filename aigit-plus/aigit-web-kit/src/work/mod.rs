//! 整理工作记录，按机器、会话和请求列出改动与落地。

mod build;
mod log;
mod tasks;

pub use build::build;
pub use log::{Change, Changes, Commits, Landing};

use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// 整理一张表所需的数据。没有本机时，各台机器都用上报的记录。
pub struct Input<'a> {
    pub now: i64,
    pub since: i64,
    pub repo: &'a Value,
    pub decisions: &'a Value,
    pub errors: Vec<Value>,
    pub local_machine: Option<&'a str>,
    /// 本机请求，没有记录时为 None。
    pub turns: Option<&'a Value>,
    pub titles: Value,
    pub cards: &'a [Value],
    /// 各台机器上报的请求和会话名单。
    pub reported: Option<&'a Value>,
    pub machines: &'a [Value],
    pub machine_names: BTreeMap<&'a str, &'a Value>,
    pub shared: Option<&'a str>,
    pub changes: &'a Changes,
    pub commits: &'a Commits,
    /// 本机主干上还没共享的提交，无法确定时为 None。
    pub unshared: Option<Vec<String>>,
    pub distance: &'a HashMap<(String, String), Value>,
}

pub fn unshared(git: &Git, shared: &str) -> Option<Vec<String>> {
    let range = format!("{shared}..{}", aigit_plugin_kit::git::MAIN_REF);
    let out = git.run(&["rev-list", &range]).ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.code == 0).then(|| text.lines().map(str::to_owned).collect())
}

/// 每台机器的主干和共有主干差几次。提交不在本机的算不出来，记成 `null`。
pub fn measure(
    git: &Git,
    machines: &[Value],
    shared: Option<&str>,
    known: &mut HashMap<(String, String), Value>,
) {
    let mut now = HashMap::new();
    for m in machines {
        let (Some(main), Some(shared)) = (m["main"].as_str(), shared) else {
            continue;
        };
        let key = (main.to_owned(), shared.to_owned());
        if now.contains_key(&key) {
            continue;
        }
        let value = known.remove(&key).filter(|v| !v.is_null());
        let value = value.unwrap_or_else(|| distance(git, main, shared).unwrap_or(Value::Null));
        now.insert(key, value);
    }
    *known = now;
}

fn distance(git: &Git, main: &str, shared: &str) -> Option<Value> {
    let range = format!("{main}...{shared}");
    let out = git
        .run(&["rev-list", "--left-right", "--count", &range])
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut counts = text.split_whitespace().map(|n| n.parse::<u64>().ok());
    let (ahead, behind) = (counts.next()??, counts.next()??);
    Some(json!({"ahead": ahead, "behind": behind}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_machines_at_the_same_commit_keep_the_cached_distance() {
        let git = Git {
            common_dir: std::path::PathBuf::new(),
            data_dir: std::path::PathBuf::new(),
            config_error: None,
        };
        let machines = [json!({"main":"local"}), json!({"main":"local"})];
        let key = ("local".to_owned(), "shared".to_owned());
        let distance = json!({"ahead":1,"behind":2});
        let mut known = HashMap::from([(key.clone(), distance.clone())]);
        measure(&git, &machines, Some("shared"), &mut known);
        assert_eq!(known[&key], distance);
    }
}
