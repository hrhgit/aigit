//! 插件自己记的东西：`<数据目录>/early/state.json`。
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit {
    /// `name`（名字交叉检查）或 `unique`（唯一编号）。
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
    pub first_seen: i64,
    pub last_seen: i64,
    /// 上一次检查还在。
    pub active: bool,
}

impl Hit {
    /// 认同一条命中的键：种类、规则、名字或编号、两个改动。
    pub fn id(&self) -> String {
        format!(
            "{}\x1f{}\x1f{}\x1f{}\x1f{}",
            self.kind,
            self.rule.as_deref().unwrap_or(""),
            self.key,
            self.change,
            self.other.as_deref().unwrap_or("")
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
    for mut h in found {
        let id = h.id();
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(old) = state.hits.iter_mut().find(|o| o.id() == id) {
            old.other_landed = h.other_landed;
            old.at = h.at;
            old.other_at = h.other_at;
            old.last_seen = t;
            old.active = true;
        } else {
            h.first_seen = t;
            h.last_seen = t;
            h.active = true;
            new_ids.push(id);
            state.hits.push(h);
        }
    }
    for h in &mut state.hits {
        if !seen.contains(&h.id()) {
            h.active = false;
        }
    }
    new_ids
}
