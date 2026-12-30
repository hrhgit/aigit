//! 插件自己记的东西：数据目录下 `bigfile/state.json` 一个文件。
//!
//! 照 git 写 index 的办法：拿着旁边的锁（操作系统的文件锁，进程死了自动放开）
//! 写一个新文件再改名换上，读的人只会看到整份旧的或整份新的。
//! 回答 `on-event` 之前先落盘，因为回答出去就是说“接住了”。
//! 读不出来的（截断、格式号不对）挪成 `state.json.bad`，从头记，`recovered` 记下时间。

use crate::Result;
use crate::git::Repo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const FORMAT: u32 = 2;
const FILE: &str = "state.json";
const BAD_FILE: &str = "state.json.bad";
const LOCK: &str = "state.lock";
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
pub const KEEP_CLOSED: usize = 50;
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub format: u32,
    /// 处理到的事件序号；同一个事件再给一次时认出来跳过。
    pub seq: i64,
    /// 在途的改动。改动关掉（`closed`）就拿掉，除非还有没交出去的插话（最多留 `KEEP_CLOSED` 个）。
    pub changes: BTreeMap<String, ChangeRec>,
    /// 正撞着的两边（`pair_key`）和撞上的文件，用来把两边各发的一次算成一次。
    pub pairs: BTreeMap<String, BTreeSet<String>>,
    /// 每个文件的热度。
    pub files: BTreeMap<String, FileRec>,
    /// 状态文件读不出来、从头记的时间。
    pub recovered: Option<i64>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ChangeRec {
    /// 最新的一版和它的基线。
    pub version: String,
    pub base: String,
    /// 这一版相对基线改过的文件。
    pub paths: BTreeSet<String>,
    /// 上次找到的工作目录。
    pub dir: Option<String>,
    /// 按文件独立键（`aigit-bigfile:notice:<path>`）的附注，避免一行波动刷屏与跨文件重发。
    pub notices: BTreeMap<String, Notice>,
    /// 撑过上限的文件：路径 → 行数和上限。
    pub crossed: BTreeMap<String, (u64, u64)>,
    /// 为撑过上限插过话的文件（每个文件只插一次），和插的话。
    pub splits: BTreeMap<String, Notice>,
    /// 改动关掉的时间。关掉的只为还挂着的插话才还记着：文件降到上限以内时撤掉它，没交出去的给 `status` 看。
    pub closed: Option<i64>,
}

impl ChangeRec {
    /// 还挂着（交了或没交出去、没撤掉）的插话。
    pub fn live_splits(&self) -> impl Iterator<Item = (&String, &Notice)> {
        self.splits
            .iter()
            .filter(|(_, n)| n.reason.as_deref() != Some("cleared"))
    }

    /// 还有没交出去、也没撤掉的插话。
    pub fn kept_splits(&self) -> impl Iterator<Item = (&String, &Notice)> {
        self.live_splits().filter(|(_, n)| !n.sent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub text: String,
    pub todo: bool,
    pub paths: Vec<String>,
    /// 交给了 `aigit agent tell`。
    pub sent: bool,
    /// 没交出去的原因：`dir_gone`、`dir_unknown`、`no_agent`、`tell_failed` 或已撤回的 `cleared`。
    pub reason: Option<String>,
    pub since: i64,
    /// 附注类别（`"crossed"` / `"grown"`），用于按 `(path, kind)` 判重；拆分任务为 `None`。
    pub kind: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FileRec {
    /// 按天（Unix 时间除以 86400）记：同时在改它的改动最多几个。
    pub busy: BTreeMap<i64, u32>,
    /// 每次撞上记一条。
    pub hits: Vec<Hit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub day: i64,
    /// `tail`、`same`、`scattered`，再试合没合出冲突标记时是 `unknown`。
    pub kind: String,
    /// 撞在哪一段：冲突标记上面最近的一行提纲（`same` 才有）。
    pub region: Option<String>,
    /// 两边都只是在同一处插了几行，没删也没改别的。
    pub inserts: bool,
    /// 和主干撞的。
    pub main: bool,
}

/// 两个改动撞上，两边各发一次事件，按无序的一对记；和主干撞记成 `<改动>|main`。
pub fn pair_key(change: &str, with: Option<&str>) -> String {
    match with {
        None => format!("{change}|main"),
        Some(other) if other < change => format!("{other}|{change}"),
        Some(other) => format!("{change}|{other}"),
    }
}

/// 拿着锁的状态。
pub struct Locked {
    pub state: State,
    /// 这次加锁时是否处于损坏恢复状态（刚隔离坏文件，或上次隔离后尚未提交有效 `state.json`），
    /// 需静默重放历史事件恢复拆分待办后再原子保存。
    pub quarantined: bool,
    repo: Repo,
    _lock: File,
}

impl Locked {
    /// 写回去：新文件落盘后改名换上并同步父目录。
    pub fn save(&self) -> Result<()> {
        let dir = &self.repo.state_dir;
        let tmp = dir.join(format!(
            "{FILE}.{}.{}.tmp",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let write_res = (|| -> Result<()> {
            let mut f = File::create(&tmp)?;
            f.write_all(&serde_json::to_vec(&self.state)?)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let target = dir.join(FILE);
        if let Err(e) = retry_sharing(|| fs::rename(&tmp, &target)) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }
}

/// 并发无锁读和改名换上在 Windows 上可能短暂遇到共享冲突，重试几次。
fn retry_sharing<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for attempt in 0..6 {
        match op() {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 5 => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
    unreachable!()
}

/// 拿锁、读出来（带超时，防止永久死等撞 `eventTimeout`）。
/// 读不出来时在持锁下挪成 `state.json.bad`，但不预先写空 `state.json`，等完整历史重放成功后再原子落盘。
pub fn lock(repo: &Repo) -> Result<Locked> {
    lock_with_timeout(repo, LOCK_TIMEOUT)
}

pub fn lock_with_timeout(repo: &Repo, timeout: Duration) -> Result<Locked> {
    fs::create_dir_all(&repo.state_dir)?;
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(repo.state_dir.join(LOCK))?;
    let deadline = Instant::now() + timeout;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => {
                return crate::err("busy", "等待 bigfile 状态锁超时");
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    let (state, quarantined) = load(repo, true)?;
    Ok(Locked {
        state,
        quarantined,
        repo: repo.clone(),
        _lock: lock,
    })
}

/// 只读：不拿锁（换上是整份的），也不改动磁盘；读不出来时当成空的。
pub fn read(repo: &Repo) -> Result<State> {
    Ok(load(repo, false)?.0)
}

fn load(repo: &Repo, quarantine: bool) -> Result<(State, bool)> {
    let path = repo.state_dir.join(FILE);
    let bad = repo.state_dir.join(BAD_FILE);
    let fresh = |recovered| State {
        format: FORMAT,
        recovered,
        ..State::default()
    };
    let bytes = match retry_sharing(|| fs::read(&path)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // `state.json` 缺失但损坏备份仍在：说明上次隔离后尚未提交完整恢复状态，继续走历史重放。
            let pending_recovery = bad.exists();
            return Ok((fresh(pending_recovery.then(crate::now)), pending_recovery));
        }
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_slice::<State>(&bytes) {
        Ok(s) if s.format == FORMAT => Ok((s, false)),
        other => {
            if quarantine {
                let why = match other {
                    Ok(s) => format!("格式号不匹配（文件里是 {}，期望 {FORMAT}）", s.format),
                    Err(e) => e.to_string(),
                };
                aigit_plugin_kit::warn!(
                    "aigit-bigfile: 状态文件 {} 无法读取（{why}），已移至 {BAD_FILE} 并重建",
                    path.display()
                );
                retry_sharing(|| fs::rename(&path, &bad))?;
                if let Ok(d) = File::open(&repo.state_dir) {
                    let _ = d.sync_all();
                }
            }
            Ok((fresh(Some(crate::now())), true))
        }
    }
}

impl State {
    /// 丢掉 `keep_days` 天以前的热度，文件不随时间一直变大。
    pub fn prune(&mut self, today: i64, keep_days: i64) {
        let oldest = today - keep_days;
        for rec in self.files.values_mut() {
            rec.busy.retain(|&d, _| d >= oldest);
            rec.hits.retain(|h| h.day >= oldest);
        }
        self.files
            .retain(|_, r| !r.busy.is_empty() || !r.hits.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::pair_key;

    #[test]
    fn pairs_are_unordered() {
        assert_eq!(pair_key("b", Some("a")), pair_key("a", Some("b")));
        assert_eq!(pair_key("a", None), "a|main");
    }
}
