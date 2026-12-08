//! 插件自己记的东西：`<数据目录>/crosscheck/state.json`。
//!
//! 整份读、整份写（先写临时文件再换名）。读不出来（截断、格式号不对）当成丢了，
//! 从头记，`status` 里 `recovered` 是 true：命中的记录是下一次检查重新算出来的，丢的只是
//! 已经不在的旧命中和“第一次看到”的时间。

use crate::git::Repo;
use crate::{Result, now};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;

const FORMAT: u32 = 1;

/// 命中的一处：哪个文件、第几行、那一行写的什么。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub file: String,
    /// 行号；按文件名比的唯一编号是 0。
    pub line: u32,
    pub text: String,
}

/// 一条命中。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hit {
    /// `name`（名字交叉检查）、`signature`（签名版交叉检查）或 `unique`（唯一编号）。
    pub kind: String,
    /// 唯一编号的规则名；名字交叉检查是 `null`。
    pub rule: Option<String>,
    /// 名字，或重了的编号。
    pub key: String,
    /// 会被坏到、该被告诉的改动：用了被删名字的一方，或后加重号的一方。
    pub change: String,
    /// 另一方的改动号：删了名字的一方，或先有这个号的一方。在主干上又认不出是哪次落地时是 `null`。
    pub other: Option<String>,
    /// 另一方落没落地（在主干上就是落了）。
    pub other_landed: bool,
    /// `change` 这一方的那一行。
    pub at: Place,
    /// 另一方的那一处：名字是在哪个文件里删掉的，编号原来在哪。
    pub other_at: Place,
    /// 名字命中出现在 `at` 这一行的哪里：`code`、`comment`、`string`；唯一编号命中（或旧记录）是 `null`。
    #[serde(default)]
    pub within: Option<String>,
    /// 名字命中里 `change` 是删名字的一方（还在途），`other` 是主干上新写了用法的那次落地：
    /// `at` 是它删掉名字的那个文件（行号是 0，`text` 是删掉的那一行），`other_at` 是主干上用的那一行。
    /// 其余命中（和旧记录）是 false。
    #[serde(default)]
    pub deletes: bool,
    /// 签名命中（`kind` 是 `signature`）里改之前、改之后的签名；别的命中（和旧记录）是 `null`。
    #[serde(default)]
    pub old_signature: Option<String>,
    #[serde(default)]
    pub new_signature: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
    /// 上一次检查还在。
    pub active: bool,
}

impl Hit {
    /// 认同一条命中的键：种类、规则、名字或编号、两个改动。两个改动不分先后：两方都在途时
    /// 记在用的一方，用的一方先落地后改记在删的一方（`deletes`），还是同一条。
    pub fn id(&self) -> String {
        let other = self.other.as_deref().unwrap_or("");
        let (a, b) = if self.change.as_str() <= other {
            (self.change.as_str(), other)
        } else {
            (other, self.change.as_str())
        };
        format!(
            "{}\x1f{}\x1f{}\x1f{a}\x1f{b}",
            self.kind,
            self.rule.as_deref().unwrap_or(""),
            self.key,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub format: u32,
    pub hits: Vec<Hit>,
    /// 上一次检查时的主干。
    pub checked_main: Option<String>,
    pub checked_at: Option<i64>,
    /// 经 `aigit agent tell` 说过话、还没撤掉的目录。
    #[serde(default)]
    pub told: Vec<String>,
    /// 上一次检查遇到的规则问题（配置写错之类）。
    #[serde(default)]
    pub problems: Vec<String>,
    #[serde(skip)]
    pub recovered: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            format: FORMAT,
            hits: vec![],
            checked_main: None,
            checked_at: None,
            told: vec![],
            problems: vec![],
            recovered: false,
        }
    }
}

fn path(repo: &Repo) -> std::path::PathBuf {
    repo.state_dir.join("state.json")
}

/// 读状态。没有文件是空的；读不出来也是空的，但标上 `recovered`。
pub fn load(repo: &Repo) -> State {
    let Ok(bytes) = fs::read(path(repo)) else {
        return State::default();
    };
    match serde_json::from_slice::<State>(&bytes) {
        Ok(s) if s.format == FORMAT => s,
        _ => State {
            recovered: true,
            ..State::default()
        },
    }
}

/// 写状态并落盘：回答“接住了”之前要先落盘。
pub fn save(repo: &Repo, state: &State) -> Result<()> {
    fs::create_dir_all(&repo.state_dir)?;
    let tmp = repo
        .state_dir
        .join(format!("state.json.{}.tmp", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(state)?)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path(repo))?;
    Ok(())
}

/// 同一时间只有一个检查在改状态。锁在文件关掉时（包括进程退出）放开。
pub fn lock(repo: &Repo) -> Result<File> {
    fs::create_dir_all(&repo.state_dir)?;
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(repo.state_dir.join("check.lock"))?;
    f.lock()?;
    Ok(f)
}

/// 把这一次找到的命中并进记录：还在的更新，新的加上，这次没找到的标成不在了。
pub fn merge(state: &mut State, found: Vec<Hit>) -> Vec<String> {
    let t = now();
    let mut new_ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for h in found {
        let id = h.id();
        if !seen.insert(id.clone()) {
            continue;
        }
        let fresh = |first_seen| Hit {
            first_seen,
            last_seen: t,
            active: true,
            ..h
        };
        // 还在的：换成这一次看到的样子，只留第一次看到的时间。
        if let Some(old) = state.hits.iter_mut().find(|o| o.id() == id) {
            *old = fresh(old.first_seen);
        } else {
            new_ids.push(id);
            state.hits.push(fresh(t));
        }
    }
    for h in &mut state.hits {
        if !seen.contains(&h.id()) {
            h.active = false;
        }
    }
    new_ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_state_without_within_defaults_to_none() {
        let raw = r#"{
            "format": 1,
            "hits": [{
                "kind": "name",
                "rule": null,
                "key": "old_helper",
                "change": "chg1",
                "other": "chg2",
                "other_landed": false,
                "at": {"file": "src/a.rs", "line": 2, "text": "old_helper();"},
                "other_at": {"file": "src/lib.rs", "line": 0, "text": ""},
                "first_seen": 100,
                "last_seen": 100,
                "active": true
            }],
            "checked_main": null,
            "checked_at": null
        }"#;
        let mut st: State = serde_json::from_str(raw).expect("parse legacy state");
        assert_eq!(st.hits.len(), 1);
        assert_eq!(st.hits[0].within, None);

        // 下一次 merge 会补上 within。
        let mut updated = st.hits[0].clone();
        updated.within = Some("code".into());
        merge(&mut st, vec![updated]);
        assert_eq!(st.hits[0].within.as_deref(), Some("code"));
    }
}
