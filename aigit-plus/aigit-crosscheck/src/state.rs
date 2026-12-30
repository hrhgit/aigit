//! 插件自己记的东西：`<数据目录>/crosscheck/state.json`。
//!
//! 整份读、整份写（先写临时文件再换名）。读不出来（截断、格式号不对）当成丢了，
//! 从头记，`status` 里 `recovered` 是 true：命中的记录是下一次检查重新算出来的，丢的只是
//! 已经不在的旧命中和“第一次看到”的时间。

use crate::git::Repo;
use crate::locks::{self, DirLock};
use crate::{Result, now};
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;

const FORMAT: u32 = 2;
const CHECK_GENERATION: &str = "check.generation";
/// 历史已失效命中最多保留的天数。
pub const KEEP_INACTIVE_SECS: i64 = 90 * 86_400;
/// 历史已失效命中最多保留的条数（按 `last_seen` 留最新的）。
pub const MAX_INACTIVE_HITS: usize = 1000;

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
    /// `change` 所在的工作目录路径；未知目录为 `null`。
    pub dir: Option<String>,
    /// 另一方的改动号：删了名字的一方，或先有这个号的一方。在主干上又认不出是哪次落地时是 `null`。
    pub other: Option<String>,
    /// 另一方在途改动所在的工作目录路径；另一方已落地或未知目录为 `null`。
    pub other_dir: Option<String>,
    /// 另一方已在主干时对应的主干完整提交号；未落地为 `null`。
    pub other_commit: Option<String>,
    /// 另一方落没落地（在主干上就是落了）。
    pub other_landed: bool,
    /// `change` 这一方的那一行。
    pub at: Place,
    /// 另一方的那一处：名字是在哪个文件里删掉的，编号原来在哪。
    pub other_at: Place,
    /// 名字命中出现在 `at` 这一行的哪里：`code`、`comment`、`string`；唯一编号命中是 `null`。
    pub within: Option<String>,
    /// 名字命中里 `change` 是删名字的一方（还在途），`other` 是主干上新写了用法的那次落地：
    /// `at` 是它删掉名字的那个文件（行号是 0，`text` 是删掉的那一行），`other_at` 是主干上用的那一行。
    /// 其余命中是 false。
    pub deletes: bool,
    /// 签名命中（`kind` 是 `signature`）里改之前、改之后的签名；别的命中是 `null`。
    pub old_signature: Option<String>,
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

/// 没能经 `aigit agent tell` 交出去的一条提醒。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldNotice {
    pub change: String,
    pub dir: Option<String>,
    pub key: String,
    pub todo: bool,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub format: u32,
    pub hits: Vec<Hit>,
    /// 上一次检查时的主干。
    pub checked_main: Option<String>,
    pub checked_at: Option<i64>,
    /// 经 `aigit agent tell` 记过话、还没撤掉的键：目录 → 键集合。
    pub told_keys: BTreeMap<String, BTreeSet<String>>,
    /// 上一次检查没能送出的提醒（不含远端目录 `dir_remote`）。
    pub held: Vec<HeldNotice>,
    /// 上一次检查遇到的规则问题（配置写错之类）。
    pub problems: Vec<String>,
    /// 每条规则问题首次看到的时间（Unix 秒），供 `status` 输出稳定的 `alarm.since`。
    pub problem_since: BTreeMap<String, i64>,
    /// 状态文件读不出来、从头记过。
    pub recovered: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            format: FORMAT,
            hits: vec![],
            checked_main: None,
            checked_at: None,
            told_keys: BTreeMap::new(),
            held: vec![],
            problems: vec![],
            problem_since: BTreeMap::new(),
            recovered: false,
        }
    }
}

pub fn path(repo: &Repo) -> std::path::PathBuf {
    repo.state_dir.join("state.json")
}

/// 代数文件经原子替换，允许分析前无锁读取；写者拿锁后再复核一次。
pub fn generation(repo: &Repo) -> Result<u64> {
    match fs::read(repo.state_dir.join(CHECK_GENERATION)) {
        Ok(bytes) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| crate::Error::new("state", "crosscheck/check.generation 损坏")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

/// 单次读取状态文件的结果（不改动磁盘）。
pub enum Loaded {
    Missing,
    Valid(State),
    /// 文件存在但无法解析或格式号不匹配，附带可读原因供持锁隔离日志使用。
    Corrupt(String),
}

/// 单次读盘判断状态文件不存在、合法或损坏；真实 I/O 错误直接传播。
pub fn inspect(repo: &Repo) -> Result<Loaded> {
    let target = path(repo);
    let bytes = match fsutil::retry_on_sharing_violation(|| fs::read(&target)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_slice::<State>(&bytes) {
        Ok(s) if s.format == FORMAT => Ok(Loaded::Valid(s)),
        Ok(s) => Ok(Loaded::Corrupt(format!(
            "格式号不匹配（文件里是 {}，期望 {FORMAT}）",
            s.format
        ))),
        Err(e) => Ok(Loaded::Corrupt(e.to_string())),
    }
}

/// 持 `check.lock` 时隔离已确认损坏的状态文件并打印提示（不再重读磁盘）。
pub fn quarantine(repo: &Repo, why: &str) {
    let target = path(repo);
    aigit_plugin_kit::warn!(
        "aigit-crosscheck: 状态文件 {} 无法读取（{why}），已移至 state.json.bad 并重建",
        target.display()
    );
    let _ = fs::rename(&target, repo.state_dir.join("state.json.bad"));
}

/// 读状态：没有文件返回空；真实的 I/O 错误直接报错不洗白历史；内容损坏或格式号不对时标 `recovered`，
/// 仅在持锁写路径（`do_quarantine == true`）才把坏文件挪成 `state.json.bad`。
pub fn load(repo: &Repo, do_quarantine: bool) -> Result<(State, bool)> {
    match inspect(repo)? {
        Loaded::Missing => Ok((State::default(), false)),
        Loaded::Valid(s) => Ok((s, false)),
        Loaded::Corrupt(why) => {
            if do_quarantine {
                quarantine(repo, &why);
            }
            Ok((
                State {
                    recovered: true,
                    ..State::default()
                },
                do_quarantine,
            ))
        }
    }
}

/// 持有全局 `check.lock` 的写者，只负责短临界区内的状态、代数与目录序号提交。
pub struct Writer<'a> {
    pub repo: &'a Repo,
    _guard: fsutil::FileLock,
    pub generation: u64,
}

impl Writer<'_> {
    /// 通知之前和记回执时都要落盘并同步父目录。
    pub fn save(&self, state: &State) -> Result<()> {
        fsutil::write_atomic(
            &path(self.repo),
            &serde_json::to_vec_pretty(state)?,
            true,
            true,
        )?;
        Ok(())
    }

    /// 读取目录当前已提交的投递计划序号。
    pub fn dir_seq(&self, lock_key: &str) -> Result<u64> {
        locks::read_dir_seq(self.repo, lock_key)
    }

    /// 为本目录推进一次投递计划序号，使早先尚未完成或迟到回执的同目录计划失效。
    pub fn advance_dir_seq(&self, lock_key: &str) -> Result<u64> {
        let next = locks::read_dir_seq(self.repo, lock_key)?
            .checked_add(1)
            .ok_or_else(|| crate::Error::new("state", "目录投递序号溢出"))?;
        locks::write_dir_seq(self.repo, lock_key, next)?;
        Ok(next)
    }

    /// 持 `check.lock` 时非阻塞试拿目录投递锁，避免在放开 `check.lock` 与拿目录锁之间产生窗口。
    pub(crate) fn try_lock_dir(&self, lock_key: &str) -> Result<Option<DirLock>> {
        locks::try_lock_dir(self.repo, lock_key)
    }

    /// 让卸载前已开始、尚未提交或正在投递的检查在复核时失效。
    pub fn advance_generation(&mut self) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| crate::Error::new("state", "检查代数溢出"))?;
        fsutil::write_atomic(
            &self.repo.state_dir.join(CHECK_GENERATION),
            self.generation.to_string().as_bytes(),
            true,
            true,
        )?;
        Ok(())
    }
}

pub fn lock(repo: &Repo) -> Result<Writer<'_>> {
    locks::check_no_reentry(repo)?;
    let path = locks::check_lock_path(repo);
    let guard = fsutil::lock_exclusive(&path)?;
    let generation = generation(repo)?;
    Ok(Writer {
        repo,
        _guard: guard,
        generation,
    })
}

/// 把这一次找到的命中并进记录：还在的更新，新的加上，这次没找到的标成不在了，并裁剪过期/超量的历史失效命中。
pub fn merge(state: &mut State, found: Vec<Hit>) -> Vec<String> {
    let t = now();
    let mut new_ids = Vec::new();
    let mut index: HashMap<String, usize> = state
        .hits
        .iter()
        .enumerate()
        .map(|(i, h)| (h.id(), i))
        .collect();
    let mut seen_idx: HashSet<usize> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for h in found {
        let id = h.id();
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let fresh = |first_seen| Hit {
            first_seen,
            last_seen: t,
            active: true,
            ..h
        };
        // 还在的：换成这一次看到的样子，只留第一次看到的时间。
        if let Some(&idx) = index.get(&id) {
            let first = state.hits[idx].first_seen;
            state.hits[idx] = fresh(first);
            seen_idx.insert(idx);
        } else {
            let idx = state.hits.len();
            index.insert(id.clone(), idx);
            seen_idx.insert(idx);
            new_ids.push(id);
            state.hits.push(fresh(t));
        }
    }
    for (i, h) in state.hits.iter_mut().enumerate() {
        if !seen_idx.contains(&i) {
            h.active = false;
        }
    }
    prune(state, t, KEEP_INACTIVE_SECS, MAX_INACTIVE_HITS);
    new_ids
}

/// 裁剪历史已失效命中：活跃命中永远保留；失效命中超过 `max_age_secs` 或总数超过 `max_inactive` 时，优先丢掉最早的。
pub fn prune(state: &mut State, current: i64, max_age_secs: i64, max_inactive: usize) {
    let cutoff = current.saturating_sub(max_age_secs);
    state.hits.retain(|h| h.active || h.last_seen >= cutoff);
    let inactive: Vec<(i64, usize)> = state
        .hits
        .iter()
        .enumerate()
        .filter(|(_, h)| !h.active)
        .map(|(i, h)| (h.last_seen, i))
        .collect();
    if inactive.len() <= max_inactive {
        return;
    }
    let mut by_age = inactive;
    by_age.sort_by_key(|&(ts, i)| (ts, i));
    let drop_count = by_age.len() - max_inactive;
    let drop_set: HashSet<usize> = by_age
        .into_iter()
        .take(drop_count)
        .map(|(_, i)| i)
        .collect();
    let mut idx = 0usize;
    state.hits.retain(|_| {
        let keep = !drop_set.contains(&idx);
        idx += 1;
        keep
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_hit_fields_fail_deserialization() {
        let raw = r#"{
            "format": 2,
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
            "checked_at": null,
            "told_keys": {},
            "held": [],
            "problems": [],
            "problem_since": {},
            "recovered": false
        }"#;
        assert!(serde_json::from_str::<State>(raw).is_err());
    }

    #[test]
    fn prune_bounds_inactive_hits_and_keeps_active() {
        let mk = |key: &str, last_seen: i64, active: bool| Hit {
            kind: "name".into(),
            key: key.into(),
            change: format!("c-{key}"),
            last_seen,
            first_seen: last_seen,
            active,
            ..Hit::default()
        };
        let mut st = State {
            hits: vec![
                mk("active-old", 10, true),
                mk("expired", 100, false),
                mk("recent-1", 950, false),
                mk("recent-2", 960, false),
                mk("recent-3", 970, false),
            ],
            ..State::default()
        };
        prune(&mut st, 1000, 100, 2);
        let keys: Vec<&str> = st.hits.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(keys, ["active-old", "recent-2", "recent-3"]);
    }
}
