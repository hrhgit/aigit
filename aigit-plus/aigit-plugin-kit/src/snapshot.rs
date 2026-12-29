//! 状态快照：插件把上次的 `status` 回答连同依据存在自己的数据目录里，依据没变就直接用。
//!
//! 依据是算这份回答时读过的引用、文件、git 配置，以及必须空着的锁。文件比修改时间和大小。
//! 快照只是缓存：对不上、读不懂、过了 [`MAX_AGE`] 秒都重算，随时可以删。取决于进程是否
//! 活着、工作目录里真实文件的回答不能存，由调用方在 `compute` 里给 `keep: false`。
//! 公开格式见 `docs/plugins/status.md`。

use crate::git::{Git, resolve_ref_fast};
use crate::{Result, fsutil, now};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 数据目录里的文件名。
pub const FILE: &str = "status-snapshot.json";
/// 设成非空就不读也不写快照，每次现算。
pub const DISABLE_ENV: &str = "AIGIT_NO_SNAPSHOT";
/// 最多用多久（秒）。漏列了依据时，最坏晚这么久。
pub const MAX_AGE: i64 = 60;

const FORMAT: u32 = 2;
/// 有的文件系统时间粒度粗，刚改过的文件同一刻再改一次分不出来，不拿它作依据。
const SETTLED: Duration = Duration::from_secs(1);

/// 修改时间（纳秒）和大小，文件不在是 `None`。
type Stamp = Option<(u64, u64)>;

type Program = (PathBuf, (u64, u64));

/// 某个锁必须空着。若持有方用另一把锁协调短暂探测，填上同一把协调锁。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleLock {
    pub path: PathBuf,
    pub probe_guard: Option<PathBuf>,
}

/// 算回答时读过什么。git 配置和程序本身总是算在内，不用列。
pub struct Inputs<'a> {
    pub refs: &'a [&'a str],
    pub files: Vec<PathBuf>,
    pub locks: Vec<IdleLock>,
}

/// 算出来的回答，以及能不能存下来给下次用。
pub struct Answer {
    pub value: Value,
    pub keep: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Basis {
    /// 算这份回答的程序。换了版本就重算。
    program: Program,
    /// 影响 git 读哪些配置的环境变量。
    env: BTreeMap<String, String>,
    refs: BTreeMap<String, Option<String>>,
    files: BTreeMap<PathBuf, Stamp>,
    locks: Vec<IdleLock>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    format: u32,
    read_at: i64,
    basis: Basis,
    answer: Value,
}

/// 这一轮拿到的依据和回答。快照失效后，网页还能比较两轮的依据，
/// 例如看出写快照前必须空着的锁刚被释放。
#[derive(Debug, PartialEq, Eq)]
pub struct Inspection {
    observed: Option<ObservedBasis>,
    pub answer: Option<Value>,
}

#[derive(Debug, PartialEq, Eq)]
struct ObservedBasis {
    basis: Basis,
    idle: Vec<bool>,
}

/// 读某个插件上一次的 JSON 回答。传入调用方按现行查找规则选中的程序。
/// 没有可用快照时，调用方照常运行该插件的 `status --json`。
pub fn read(git: &Git, dir: &Path, executable: &Path) -> Option<Value> {
    inspect(git, dir, executable)?.answer
}

/// 核对快照并保留这次观察。无快照、格式不支持或关闭快照时返回 None。
pub fn inspect(git: &Git, dir: &Path, executable: &Path) -> Option<Inspection> {
    Some(load(&dir.join(FILE))?.inspect(git, executable))
}

/// 依据没变就给上次的回答，否则现算，能存就存。`dir` 是插件自己的数据目录，不在时不建。
pub fn answer(
    git: &Git,
    dir: &Path,
    inputs: Inputs<'_>,
    compute: impl FnOnce() -> Result<Answer>,
) -> Result<Value> {
    let Some(executable) = std::env::current_exe()
        .ok()
        .filter(|_| !disabled() && dir.is_dir())
    else {
        return Ok(compute()?.value);
    };
    let path = dir.join(FILE);
    if let Some(snapshot) = load(&path)
        && snapshot.basis.covers(&inputs)
        && let Some(value) = snapshot.inspect(git, &executable).answer
    {
        return Ok(value);
    }
    let read_at = now();
    // 先记依据再算，写之前再核对一次：中途变了就不存，免得新依据配上旧回答。
    let basis = Basis::take(git, &inputs, &executable);
    let answer = compute()?;
    if answer.keep
        && answer.value.is_object()
        && let Some(basis) = basis
        && basis.settled()
        && basis
            .observe(git, &executable)
            .is_some_and(|observed| observed.matches(&basis))
    {
        let snapshot = Snapshot {
            format: FORMAT,
            read_at,
            basis,
            answer: answer.value,
        };
        // 存不下只是下次再算一遍。
        if let Ok(bytes) = serde_json::to_vec(&snapshot) {
            let _ = fsutil::write_atomic(&path, &bytes, false, false);
        }
        return Ok(snapshot.answer);
    }
    Ok(answer.value)
}

fn disabled() -> bool {
    std::env::var_os(DISABLE_ENV).is_some_and(|v| !v.is_empty())
}

fn load(path: &Path) -> Option<Snapshot> {
    if disabled() {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (snapshot.format == FORMAT && snapshot.answer.is_object()).then_some(snapshot)
}

impl Snapshot {
    fn inspect(self, git: &Git, executable: &Path) -> Inspection {
        let observed = self.basis.observe(git, executable);
        let now = now();
        let answer = ((now - MAX_AGE..=now).contains(&self.read_at)
            && observed
                .as_ref()
                .is_some_and(|observed| observed.matches(&self.basis)))
        .then_some(self.answer);
        Inspection { observed, answer }
    }
}

impl ObservedBasis {
    fn matches(&self, saved: &Basis) -> bool {
        self.basis == *saved && self.idle.iter().all(|idle| *idle)
    }
}

impl Basis {
    fn take(git: &Git, inputs: &Inputs<'_>, executable: &Path) -> Option<Self> {
        if !inputs.locks.iter().all(IdleLock::is_free) {
            return None;
        }
        let files = inputs.files.iter().cloned().chain(config_files(git)?);
        Some(Self {
            program: program(executable)?,
            env: config_env(),
            refs: inputs
                .refs
                .iter()
                .map(|name| ((*name).to_string(), resolve(git, name)))
                .collect(),
            files: files
                .map(|file| stamp(&file).map(|stamp| (file, stamp)))
                .collect::<io::Result<_>>()
                .ok()?,
            locks: inputs.locks.clone(),
        })
    }

    fn covers(&self, inputs: &Inputs<'_>) -> bool {
        self.refs.keys().eq(sorted(inputs.refs).iter())
            && inputs.files.iter().all(|f| self.files.contains_key(f))
            && self.locks == inputs.locks
    }

    fn observe(&self, git: &Git, executable: &Path) -> Option<ObservedBasis> {
        let program = program(executable)?;
        let files = self
            .files
            .keys()
            .map(|path| {
                if !path.is_absolute() {
                    return None;
                }
                Some((path.clone(), stamp(path).ok()?))
            })
            .collect::<Option<_>>()?;
        let refs = self
            .refs
            .keys()
            .map(|name| {
                (name.starts_with("refs/")
                    && Path::new(name)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))))
                .then(|| (name.clone(), resolve(git, name)))
            })
            .collect::<Option<_>>()?;
        Some(ObservedBasis {
            basis: Self {
                program,
                env: config_env(),
                refs,
                files,
                locks: self.locks.clone(),
            },
            idle: self.locks.iter().map(IdleLock::is_free).collect(),
        })
    }

    fn settled(&self) -> bool {
        let limit = nanos(SystemTime::now()).saturating_sub(SETTLED.as_nanos() as u64);
        self.files.values().flatten().all(|(at, _)| *at < limit)
    }
}

impl IdleLock {
    fn is_free(&self) -> bool {
        self.check().unwrap_or(false)
    }

    fn check(&self) -> io::Result<bool> {
        let _guard = if let Some(guard) = &self.probe_guard {
            match open_lock(guard)? {
                Some(file) if file.try_lock().is_ok() => Some(file),
                Some(_) => return Ok(false),
                None => return Ok(open_lock(&self.path)?.is_none()),
            }
        } else {
            None
        };
        Ok(open_lock(&self.path)?.is_none_or(|file| file.try_lock().is_ok()))
    }
}

/// 探测不建锁文件。按 Windows 的文件锁要求打开已有文件，探测本身不写数据。
fn open_lock(path: &Path) -> io::Result<Option<File>> {
    if !path.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => File::options().read(true).write(true).open(path).map(Some),
        Ok(_) => Err(ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
    names.sort();
    names.dedup();
    names
}

fn resolve(git: &Git, name: &str) -> Option<String> {
    resolve_ref_fast(&git.common_dir, &git.common_dir, name)
}

fn program(path: &Path) -> Option<Program> {
    let path = path.canonicalize().ok()?;
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || !crate::platform::can_execute(&meta) {
        return None;
    }
    Some((path, metadata_stamp(&meta).ok()?))
}

fn nanos(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

fn metadata_stamp(meta: &Metadata) -> io::Result<(u64, u64)> {
    Ok((nanos(meta.modified()?), meta.len()))
}

fn stamp(file: &Path) -> io::Result<Stamp> {
    match fs::metadata(file) {
        Ok(meta) => metadata_stamp(&meta).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn config_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into_owned())))
        .filter(|(k, _)| {
            k.starts_with("GIT_CONFIG") || matches!(k.as_str(), "HOME" | "XDG_CONFIG_HOME")
        })
        .collect()
}

/// git 这次读到了哪些配置文件（含 `include` 进来的）。读不出来就不存快照。
fn config_files(git: &Git) -> Option<Vec<PathBuf>> {
    let out = git
        .run(&["config", "--null", "--show-origin", "--name-only", "--list"])
        .ok()
        .filter(|out| out.code == 0)?;
    let mut files: Vec<PathBuf> = out
        .records()
        .iter()
        .filter_map(|record| record.strip_prefix("file:"))
        .map(|file| git.common_dir.join(file))
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    use std::fs;
    use std::process::Command;

    struct Lab {
        _root: tempfile::TempDir,
        git: Git,
        dir: PathBuf,
        input: PathBuf,
        runs: Cell<u32>,
    }

    impl Lab {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let common = root.path().canonicalize().unwrap();
            let ok = Command::new("git")
                .args(["init", "-q", "--bare"])
                .arg(&common)
                .status()
                .unwrap();
            assert!(ok.success());
            let dir = common.join("aigit/demo");
            fs::create_dir_all(&dir).unwrap();
            let input = dir.join("state.json");
            fs::write(&input, "a").unwrap();
            let lab = Self {
                git: Git {
                    data_dir: common.join("aigit"),
                    common_dir: common,
                    config_error: Some("config"),
                },
                _root: root,
                dir,
                input,
                runs: Cell::new(0),
            };
            lab.age();
            lab
        }

        /// 把依据的修改时间拨回去，不用真等一秒。
        fn age(&self) {
            let old = SystemTime::now() - Duration::from_secs(5);
            for file in [self.input.clone(), self.git.common_dir.join("config")] {
                let file = fs::File::options().write(true).open(file).unwrap();
                file.set_modified(old).unwrap();
            }
        }

        fn ask_with(&self, keep: bool, during: impl FnOnce()) -> Value {
            let inputs = Inputs {
                refs: &["refs/aigit/main"],
                files: vec![self.input.clone()],
                locks: vec![],
            };
            answer(&self.git, &self.dir, inputs, || {
                self.runs.set(self.runs.get() + 1);
                let value = json!({"state": fs::read_to_string(&self.input).unwrap()});
                during();
                Ok(Answer { value, keep })
            })
            .unwrap()
        }

        fn ask(&self) -> (Value, u32) {
            let value = self.ask_with(true, || ());
            (value, self.runs.get())
        }
    }

    #[test]
    fn unchanged_basis_is_reused_and_each_change_recomputes() {
        let lab = Lab::new();
        assert_eq!(lab.ask(), (json!({"state": "a"}), 1));
        assert_eq!(lab.ask(), (json!({"state": "a"}), 1), "没变就不重算");

        fs::write(&lab.input, "bb").unwrap();
        assert_eq!(lab.ask(), (json!({"state": "bb"}), 2), "文件变了");
        assert_eq!(lab.ask().1, 3, "刚改过的文件不作依据");
        lab.age();
        assert_eq!(lab.ask().1, 4);
        assert_eq!(lab.ask().1, 4);

        let refs = lab.git.common_dir.join("refs/aigit");
        fs::create_dir_all(&refs).unwrap();
        fs::write(refs.join("main"), format!("{}\n", "1".repeat(40))).unwrap();
        assert_eq!(lab.ask().1, 5, "引用变了");
        assert_eq!(lab.ask().1, 5);

        lab.git.checked(&["config", "demo.key", "1"]).unwrap();
        assert_eq!(lab.ask().1, 6, "配置变了");
    }

    #[test]
    fn a_change_while_computing_is_not_stored() {
        let lab = Lab::new();
        let old = SystemTime::now() - Duration::from_secs(3);
        let said = lab.ask_with(true, || {
            fs::write(&lab.input, "new").unwrap();
            let file = fs::File::options().write(true).open(&lab.input).unwrap();
            file.set_modified(old).unwrap();
        });
        assert_eq!(said, json!({"state": "a"}));
        assert!(!lab.dir.join(FILE).exists());
        assert_eq!(lab.ask(), (json!({"state": "new"}), 2));
    }

    #[test]
    fn damaged_expired_and_unkeepable_snapshots_are_recomputed() {
        let lab = Lab::new();
        lab.ask_with(false, || ());
        assert!(!lab.dir.join(FILE).exists(), "不能存的不写");
        assert_eq!(lab.ask().1, 2);
        let path = lab.dir.join(FILE);
        let good = fs::read(&path).unwrap();

        fs::write(&path, &good[..good.len() / 2]).unwrap();
        assert_eq!(lab.ask().1, 3, "截断");
        let mut edited: Value = serde_json::from_slice(&good).unwrap();
        edited["read_at"] = json!(now() - MAX_AGE - 1);
        fs::write(&path, edited.to_string()).unwrap();
        assert_eq!(lab.ask().1, 4, "过期");
        edited["read_at"] = json!(now() + 100);
        fs::write(&path, edited.to_string()).unwrap();
        assert_eq!(lab.ask().1, 5, "时钟回拨");
        edited["read_at"] = json!(now());
        edited["format"] = json!(FORMAT + 1);
        fs::write(&path, edited.to_string()).unwrap();
        assert_eq!(lab.ask().1, 6, "别的格式");
    }

    #[test]
    fn a_missing_data_directory_is_not_created() {
        let lab = Lab::new();
        let dir = lab.git.data_dir.join("absent");
        let inputs = Inputs {
            refs: &[],
            files: vec![],
            locks: vec![],
        };
        let said = answer(&lab.git, &dir, inputs, || {
            Ok(Answer {
                value: json!(1),
                keep: true,
            })
        });
        assert_eq!(said.unwrap(), json!(1));
        assert!(!dir.exists());
    }
}
