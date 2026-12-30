//! 各插件共用的日志：一个程序一份 `<数据目录>/log/<程序名>.jsonl`，一行一条 JSON。
//!
//! 日志只用来查问题。程序不能拿它做判断，事实仍以文件、git 和事件为准。
//!
//! - [`begin`] 由 [`crate::version::handle`] 调用，每个插件的 `main` 自动接上；没调用过
//!   （比如库的单元测试里）什么都不写。
//! - [`crate::warn!`] 照旧写标准错误，再记一条；[`crate::note!`] 只记，不出声。
//! - 命令出错退出由 [`crate::Global::fail`] 统一记，程序崩溃由 panic hook 记。
//! - 同一句话反复出现时只写第一次，次数和最后一次的时间先放在 `<程序名>.repeats.json`，
//!   停了 [`QUIET_MS`] 之后再补一行总数。
//! - 写不进去就算了，不影响正事，也不等落盘。仓库没有数据目录时不记；服务端的裸仓库
//!   这类没有中心的地方，由程序用 [`fallback`] 指定记在哪。

use crate::{Error, fsutil, git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 数据目录下放日志的目录名。
pub const DIR: &str = "log";
/// 没有中心的裸仓库把日志放在它自己下面的这个目录。
pub const BARE_DIR: &str = "aigit-log";
/// 一份日志超过这么大就换成 `.1`，只留最近两份。
const MAX_BYTES: u64 = 1 << 20;
/// 同一句话停了这么久，就算这一阵过去了。
const QUIET_MS: u64 = 10 * 60 * 1000;
/// 同时记着多少句正在重复的话。
const MAX_REPEATS: usize = 64;
/// 一条最多留这么长的话（字节）。
const MAX_TEXT: usize = 4000;
/// 等别的进程写完的时间。等不到就直接追加，不合并重复。
const LOCK_WAIT: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// 正常的决定，比如这次为什么没落地。
    Info,
    /// 出了问题，但程序接着往下走。
    Warn,
    /// 命令失败或程序崩溃。
    Error,
}

/// 日志里的一条。字段只加不改。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub time_ms: u64,
    pub level: Level,
    pub program: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub text: String,
    /// 代码里的位置，`模块:行号`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// 当时在跑的子命令。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// `<宿主>/<会话>`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default)]
    pub pid: u32,
    /// 程序启动后过了多少毫秒。
    #[serde(default)]
    pub ran_ms: u64,
    /// 一共出现了几次，没重复就不写。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// 最后一次出现的时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ms: Option<u64>,
}

impl Row {
    pub fn last(&self) -> u64 {
        self.last_ms.unwrap_or(self.time_ms)
    }

    fn same(&self, other: &Self) -> bool {
        self.level == other.level
            && self.code == other.code
            && self.text == other.text
            && self.at == other.at
            && self.dir == other.dir
    }

    fn id(&self) -> (String, u64, u32, String) {
        (
            self.program.clone(),
            self.time_ms,
            self.pid,
            self.text.clone(),
        )
    }
}

struct Run {
    settings_probe: bool,
    program: String,
    started: Instant,
    cmd: Option<String>,
    /// `-C` 给的目录。
    start: Option<PathBuf>,
}

struct Scene {
    dir: Option<PathBuf>,
    agent: Option<String>,
    fallback: Option<PathBuf>,
}

static RUN: OnceLock<Run> = OnceLock::new();
static SCENE: Mutex<Scene> = Mutex::new(Scene {
    dir: None,
    agent: None,
    fallback: None,
});

fn scene() -> MutexGuard<'static, Scene> {
    SCENE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// 从现在起记日志，并让程序崩溃时也留一条。
pub fn begin<S: AsRef<OsStr>>(program: &str, args: &[S]) {
    let (cmd, start) = parse(args);
    let run = Run {
        settings_probe: std::env::var_os("AIGIT_SETTINGS_PROBE").is_some()
            && matches!(args, [a, b] if a.as_ref() == "settings" && b.as_ref() == "--json"),
        program: program.to_owned(),
        started: Instant::now(),
        cmd,
        start,
    };
    if RUN.set(run).is_err() {
        return;
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let said = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()));
        write(Level::Error, Some("panic"), &said, at.as_deref());
        before(info);
    }));
}

/// 子命令（最多两个词）和 `-C` 的目录。别的参数可能是用户写的话，不记。
pub(crate) fn parse<S: AsRef<OsStr>>(args: &[S]) -> (Option<String>, Option<PathBuf>) {
    let (mut words, mut start) = (Vec::new(), None);
    let mut args = args.iter().map(AsRef::as_ref);
    while let Some(arg) = args.next() {
        if arg == "-C" {
            start = args.next().map(PathBuf::from);
            continue;
        }
        let word = arg.to_string_lossy();
        if words.is_empty() && word.starts_with('-') {
            continue;
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if word.starts_with('-') || word.len() > 40 || !word.chars().all(plain) {
            break;
        }
        words.push(word.into_owned());
        if words.len() == 2 {
            break;
        }
    }
    ((!words.is_empty()).then(|| words.join(" ")), start)
}

/// 之后的日志说的是这个目录、这个会话的事。只知道其中一样就只改那一样。
pub fn about(dir: Option<&Path>, agent: Option<String>) {
    let mut scene = scene();
    if let Some(dir) = dir {
        scene.dir = Some(dir.to_owned());
    }
    if agent.is_some() {
        scene.agent = agent;
    }
}

/// 所在仓库没有中心时，日志写进这个目录（没有就建）。
pub fn fallback(dir: PathBuf) {
    scene().fallback = Some(dir);
}

/// 命令以这个错误结束。
pub fn failed(error: &Error) {
    refused(Some(&error.code), &error.message);
}

/// 列设置时会试问没有 settings 子命令的程序。只略过这次探测的拒绝，崩溃和警告照记。
pub fn refused(code: Option<&str>, text: &str) {
    if !RUN.get().is_some_and(|run| run.settings_probe) {
        write(Level::Error, code, text, None);
    }
}

/// 记到当前目录所在的仓库。
pub fn write(level: Level, code: Option<&str>, text: &str, at: Option<&str>) {
    let dir = scene().dir.clone();
    let start = dir
        .or_else(|| RUN.get()?.start.clone())
        .or_else(|| std::env::current_dir().ok());
    if let Some(start) = start {
        write_in(&start, level, code, text, at);
    }
}

/// 记到 `dir` 所在的仓库。一个进程管几个仓库时用。
pub fn write_in(dir: &Path, level: Level, code: Option<&str>, text: &str, at: Option<&str>) {
    let Some(run) = RUN.get() else {
        return;
    };
    let (agent, fallback) = {
        let scene = scene();
        (scene.agent.clone(), scene.fallback.clone())
    };
    let dirs = git::discover_dirs(dir, false).ok();
    let center = dirs.as_ref().map(git::RepoDirs::data_dir);
    let Some(log_dir) = center
        .filter(|data| data.is_dir())
        .map(|data| data.join(DIR))
        .or(fallback)
    else {
        return;
    };
    let shown = dirs
        .as_ref()
        .map_or(dir, |d| d.worktree.as_deref().unwrap_or(&d.common_dir));
    let row = Row {
        time_ms: now_ms(),
        level,
        program: run.program.clone(),
        code: code.filter(|c| !c.is_empty()).map(str::to_owned),
        text: tidy(text),
        at: at.map(str::to_owned),
        cmd: run.cmd.clone(),
        dir: Some(shown.to_string_lossy().into_owned()),
        agent: agent.or_else(crate::aigit::identity::environment_agent),
        pid: std::process::id(),
        ran_ms: run.started.elapsed().as_millis() as u64,
        count: None,
        last_ms: None,
    };
    let _ = append(&log_dir, row);
}

/// 去掉开头的程序名（另有一栏），过长的截断。
pub(crate) fn tidy(text: &str) -> String {
    let text = text.trim();
    let text = match text.split_once([':', '：']) {
        Some((head, rest)) if head.starts_with("aigit-") && !head.contains(' ') => rest.trim(),
        _ => text,
    };
    if text.len() <= MAX_TEXT {
        return text.to_owned();
    }
    let end = (0..=MAX_TEXT)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    format!("{}…", &text[..end])
}

fn paths(dir: &Path, program: &str) -> (PathBuf, PathBuf, PathBuf) {
    let file = |end: &str| dir.join(format!("{program}.{end}"));
    (file("jsonl"), file("repeats.json"), file("lock"))
}

fn append(dir: &Path, row: Row) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let (path, repeats_path, lock_path) = paths(dir, &row.program);
    let Some(_lock) = fsutil::try_lock_exclusive_within(&lock_path, LOCK_WAIT)? else {
        return write_rows(&path, &[row]);
    };
    let mut repeats = read_repeats(&repeats_path);
    let rows = fold(&mut repeats, row);
    if !rows.is_empty() {
        if fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
            fsutil::rename_with_retry(&path, &path.with_extension("jsonl.1"))?;
        }
        write_rows(&path, &rows)?;
    }
    fsutil::write_atomic(&repeats_path, &serde_json::to_vec(&repeats)?, false, false)
}

fn read_repeats(path: &Path) -> Vec<Row> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_rows(path: &Path, rows: &[Row]) -> std::io::Result<()> {
    let mut lines = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut lines, row)?;
        lines.push(b'\n');
    }
    // 一次写完，和别的进程的行不会交错。
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&lines)
}

/// 把新的一条并进正在重复的那些，返回这次要写进日志的行。
pub(crate) fn fold(repeats: &mut Vec<Row>, row: Row) -> Vec<Row> {
    let now = row.time_ms;
    let mut out = Vec::new();
    let mut end = |old: Row| {
        if old.count.is_some() {
            out.push(old);
        }
    };
    let (live, over): (Vec<_>, Vec<_>) = std::mem::take(repeats)
        .into_iter()
        .partition(|old| now.saturating_sub(old.last()) < QUIET_MS);
    *repeats = live;
    over.into_iter().for_each(&mut end);
    if let Some(old) = repeats.iter_mut().find(|old| old.same(&row)) {
        old.count = Some(old.count.unwrap_or(1) + 1);
        old.last_ms = Some(now);
        return out;
    }
    if repeats.len() >= MAX_REPEATS
        && let Some(i) = (0..repeats.len()).min_by_key(|&i| repeats[i].last())
    {
        end(repeats.swap_remove(i));
    }
    repeats.push(row.clone());
    out.push(row);
    out
}

/// 读一个仓库的全部日志，按最后出现的时间排好：各插件的，加上 aigit 自己后台程序的
/// `plugin.log` 和 `queue.log`。没有中心的裸仓库读 [`BARE_DIR`]。读不懂的行跳过。
/// 只读，不建文件。
pub fn read(common_dir: &Path) -> Vec<Row> {
    let data = common_dir.join("aigit");
    if data.is_dir() {
        read_from(&data.join(DIR), Some(&data))
    } else {
        read_from(&common_dir.join(BARE_DIR), None)
    }
}

pub(crate) fn read_from(dir: &Path, center: Option<&Path>) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut own = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(program) = name.strip_suffix(".repeats.json") {
            own.push(program.to_owned());
            rows.extend(read_repeats(&entry.path()));
        } else if name.ends_with(".jsonl") || name.ends_with(".jsonl.1") {
            rows.extend(read_rows(&entry.path()));
        }
    }
    for name in ["plugin.log.1", "plugin.log", "queue.log.1", "queue.log"] {
        let Some(data) = center else { break };
        // 插件写到标准错误的话，它自己有日志时已经记过一遍。
        rows.extend(
            read_rows(&data.join(name))
                .into_iter()
                .filter(|row| row.code.as_deref() != Some(SAID) || !own.contains(&row.program)),
        );
    }
    merge(rows)
}

/// `plugin.log` 里转记插件标准错误的行用这个错误码。
pub const SAID: &str = "subscriber_stderr";

fn read_rows(path: &Path) -> Vec<Row> {
    let text = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&text)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// 同一条先写了第一次、后来又补了总数，只留次数多的。
fn merge(rows: Vec<Row>) -> Vec<Row> {
    let mut kept: HashMap<_, Row> = HashMap::new();
    for row in rows {
        match kept.entry(row.id()) {
            std::collections::hash_map::Entry::Occupied(mut old) => {
                if row.count > old.get().count {
                    old.insert(row);
                }
            }
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(row);
            }
        }
    }
    let mut rows: Vec<_> = kept.into_values().collect();
    rows.sort_by(|a, b| (a.last(), a.id()).cmp(&(b.last(), b.id())));
    rows
}

impl Row {
    pub fn to_json(&self) -> Value {
        json!(self)
    }
}

/// 写到标准错误，并记一条警告。知道错误码时写成 `warn!(code = e.code, "…")`。
#[macro_export]
macro_rules! warn {
    (code = $code:expr, $($arg:tt)+) => {
        $crate::__warn(Some(&*$code), &format!($($arg)+), concat!(module_path!(), ":", line!()))
    };
    ($($arg:tt)+) => {
        $crate::__warn(None, &format!($($arg)+), concat!(module_path!(), ":", line!()))
    };
}

/// 只记一条，不写标准错误：正常情况下做的决定，查“为什么没做”时要看的。
#[macro_export]
macro_rules! note {
    ($code:expr, $($arg:tt)+) => {
        $crate::log::write(
            $crate::log::Level::Info,
            Some(&*$code),
            &format!($($arg)+),
            Some(concat!(module_path!(), ":", line!())),
        )
    };
}

#[doc(hidden)]
pub fn warn(code: Option<&str>, text: &str, at: &str) {
    eprintln!("{text}");
    write(Level::Warn, code, text, Some(at));
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
