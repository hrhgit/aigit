//! 清掉 Cargo 构建目录里不会再用到的旧编译结果。
//!
//! 同一种编译条件的新结果覆盖旧结果，换了功能、依赖或参数就另存一份，Cargo 不会清。
//! 一份编好之后，它自己或依赖的源码又改过，下次用到时 Cargo 必定重编它，留着没有用。
//! 其余仍有效的，同一个目标只留最近几份。
//!
//! 只管工作区自己的包和 Cargo 按包分目录的布局（`build/<包>/<编号>/{fingerprint,out}`），
//! 认不出来的一律不动。

use aigit_plugin_kit::{fsutil, git::Git};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// 这么久之内编过的不动，可能还有测试在用它编出的程序。
const RECENT: Duration = Duration::from_secs(3600);
/// 仍有效的，同一个目标留几份。
const KEEP: usize = 3;

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Trimmed {
    /// 编好之后源码又改过、必定要重编的。
    pub outdated: usize,
    /// 仍有效，但同一个目标里排在最近几份之后的。
    pub surplus: usize,
    pub kept: usize,
    pub bytes: u64,
}

/// 一次编译结束后顺手清。清不了不影响这次编译。
pub fn after_build(root: &Path, target: &Path) {
    let on = Git::discover(root, false).and_then(|g| g.config_bool("aigit-test.trimBuilds", true));
    if !on.unwrap_or(false) {
        return;
    }
    let done = trim(root, target, false);
    if done.outdated + done.surplus > 0 {
        aigit_plugin_kit::note!("trimmed", "{done}");
    }
}

impl std::fmt::Display for Trimmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "旧编译结果：源码改过、必定重编的 {} 份，多余的 {} 份，共 {:.1} GB；留下 {} 份",
            self.outdated,
            self.surplus,
            self.bytes as f64 / 1e9,
            self.kept
        )
    }
}

/// 清工作区 `root` 的构建目录 `target`。Cargo 正在用的那一档跳过，不等。
pub fn trim(root: &Path, target: &Path, dry_run: bool) -> Trimmed {
    let mut done = Trimmed::default();
    let profiles = profiles(target);
    if profiles.is_empty() {
        return done;
    }
    let Some(owners) = workspace(root, target) else {
        return done;
    };
    for profile in profiles {
        // Cargo 编译时占着这把锁。
        let Ok(Some(_lock)) = fsutil::try_lock_exclusive(&profile.join(LOCK)) else {
            continue;
        };
        trim_profile(root, target, &owners, &profile, dry_run, &mut done);
    }
    done
}

const LOCK: &str = ".cargo-build-lock";

/// `target/<档>` 和 `target/<平台>/<档>`。
fn profiles(target: &Path) -> Vec<PathBuf> {
    if target.is_symlink() {
        return Vec::new();
    }
    let known = |dir: &PathBuf| {
        let build = dir.join("build");
        dir.join(LOCK).is_file() && build.is_dir() && !build.is_symlink()
    };
    let (mut found, other): (Vec<_>, Vec<_>) = subdirs(target).into_iter().partition(known);
    found.extend(
        other
            .iter()
            .filter(|dir| dir.join("CACHEDIR.TAG").is_file())
            .flat_map(|dir| subdirs(dir))
            .filter(known),
    );
    found
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// 一次编译的结果。
struct Unit {
    dir: PathBuf,
    package: String,
    /// 如 `lib-aigit_core`、`test-integration-test-all`。
    target: String,
    /// 编译档的编号，`check` 和 `build` 也不同。
    profile: u64,
    /// 开始编的时间，Cargo 拿它和源码的修改时间比。
    built: SystemTime,
    bytes: u64,
    sources: Vec<PathBuf>,
    hash: u64,
    deps: Vec<u64>,
}

fn read_units(root: &Path, target: &Path, owners: &Owners, profile: &Path) -> Vec<Unit> {
    let dirs: Vec<_> = subdirs(&profile.join("build"))
        .into_iter()
        .flat_map(|package| {
            let entries = package
                .file_name()
                .and_then(|name| owners.get(name.to_str()?));
            entries.into_iter().flat_map(move |entries| {
                subdirs(&package).into_iter().map(move |dir| (dir, entries))
            })
        })
        .collect();
    let read =
        |(dir, entries): &(PathBuf, &HashSet<PathBuf>)| read_unit(root, target, dir, entries);
    let workers = crate::platform::default_jobs();
    if dirs.len() < workers || workers == 1 {
        return dirs.iter().filter_map(read).collect();
    }
    // 各份的输出互不相干。轮流分给读目录的线程，避免大包集中在一路。
    std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..workers)
            .map(|i| {
                let batch = dirs.iter().skip(i).step_by(workers);
                scope.spawn(move || batch.filter_map(read).collect::<Vec<_>>())
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect()
    })
}

fn trim_profile(
    root: &Path,
    target: &Path,
    owners: &Owners,
    profile: &Path,
    dry_run: bool,
    done: &mut Trimmed,
) {
    let units = read_units(root, target, owners, profile);
    let mut sources = Sources::new(&units);
    let now = SystemTime::now();
    let mut valid: HashMap<(&str, &str, u64), Vec<&Unit>> = HashMap::new();
    let mut remove = Vec::new();
    for unit in &units {
        if unit.target.starts_with("run-build-script-") {
            continue;
        }
        if sources.outdated(unit) {
            if !recent(unit, now) {
                done.outdated += 1;
                remove.push(unit);
                continue;
            }
            done.kept += 1;
        } else {
            let same = (unit.package.as_str(), unit.target.as_str(), unit.profile);
            valid.entry(same).or_default().push(unit);
        }
    }
    for mut same in valid.into_values() {
        same.sort_by_key(|unit| std::cmp::Reverse(unit.built));
        for (i, unit) in same.into_iter().enumerate() {
            if i < KEEP || recent(unit, now) {
                done.kept += 1;
            } else {
                done.surplus += 1;
                remove.push(unit);
            }
        }
    }
    for unit in remove {
        if !dry_run {
            // 先去掉指纹：删到一半中断时，Cargo 当它没编过。
            if fs::remove_dir_all(unit.dir.join("fingerprint"))
                .and_then(|()| fs::remove_dir_all(&unit.dir))
                .is_err()
            {
                continue;
            }
        }
        done.bytes += unit.bytes;
    }
}

fn recent(unit: &Unit, now: SystemTime) -> bool {
    now.duration_since(unit.built).is_ok_and(|age| age < RECENT) || unit.built > now
}

type Owners = HashMap<String, HashSet<PathBuf>>;

/// 只读工作区成员和入口。路径依赖也可能写相对路径，不能据此认作自己的包。
fn workspace(root: &Path, target: &Path) -> Option<Owners> {
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let root = root.canonicalize().ok()?;
    let target = target.canonicalize().ok()?;
    if Path::new(data["workspace_root"].as_str()?) != root
        || Path::new(data["target_directory"].as_str()?) != target
        || Path::new(data["build_directory"].as_str()?) != target
    {
        return None;
    }
    let members = data["workspace_members"].as_array()?;
    let mut owners = Owners::new();
    for package in data["packages"].as_array()? {
        if !members.contains(&package["id"]) {
            continue;
        }
        let name = package["name"].as_str()?;
        let entries = owners.entry(name.to_owned()).or_default();
        for item in package["targets"].as_array()? {
            let path = Path::new(item["src_path"].as_str()?);
            if let Ok(entry) = path.strip_prefix(&root) {
                entries.insert(entry.to_owned());
            }
        }
    }
    Some(owners)
}

fn read_unit(
    root: &Path,
    build_root: &Path,
    dir: &Path,
    entries: &HashSet<PathBuf>,
) -> Option<Unit> {
    let id = dir.file_name()?.to_str()?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let fingerprint = dir.join("fingerprint");
    let out = dir.join("out");
    if fingerprint.is_symlink() || out.is_symlink() || !out.is_dir() {
        return None;
    }
    let record = single_file(&fingerprint, "json")?;
    let target = record.file_stem()?.to_str()?.to_owned();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&record).ok()?).ok()?;
    let hash = u64::from_str_radix(&fs::read_to_string(record.with_extension("")).ok()?, 16)
        .ok()?
        .swap_bytes();
    let deps = saved["deps"]
        .as_array()?
        .iter()
        .map(|d| d[3].as_u64())
        .collect::<Option<_>>()?;
    let (built, sources, bytes) = if target == "run-build-script-build-script-build" {
        // 脚本的运行结果只用来连起脚本和使用它的库，保留生成的文件。
        (modified(&dir.join("run/invoked.timestamp"))?, Vec::new(), 0)
    } else {
        let local = saved["local"].as_array()?;
        let info = &local.first()?["CheckDepInfo"];
        let stamp = fingerprint.join(format!("dep-{target}"));
        // 另一个 --target-dir 可能就在 target 下面，看起来像一个平台目录。
        if info["fingerprint"] != "mtime"
            || Path::new(info["dep_info"].as_str()?) != stamp.strip_prefix(build_root).ok()?
        {
            return None;
        }
        let (path, bytes) = crate::platform::build_outputs(&out)?;
        let paths = dep_info(&path)?;
        if !entries.contains(Path::new(paths.first()?)) {
            return None;
        }
        let built = modified(&stamp)?;
        (built, paths.iter().map(|s| root.join(s)).collect(), bytes)
    };
    Some(Unit {
        built,
        bytes,
        profile: saved["profile"].as_u64()?,
        package: dir.parent()?.file_name()?.to_str()?.to_owned(),
        hash,
        deps,
        sources,
        target,
        dir: dir.to_owned(),
    })
}

fn single_file(dir: &Path, extension: &str) -> Option<PathBuf> {
    let mut matches = files(dir).filter(|p| p.extension() == Some(OsStr::new(extension)));
    let path = matches.next()?;
    (matches.next().is_none() && !path.is_symlink()).then_some(path)
}

fn files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

/// rustc 写的 `.d`：第一条规则列出用到的全部源码。
fn dep_info(path: &Path) -> Option<Vec<String>> {
    let sources = parse_rule(fs::read_to_string(path).ok()?.lines().next()?)?;
    (!sources.is_empty()).then_some(sources)
}

/// `目标: 源码 源码`，路径里的空格写成 `\ `。
fn parse_rule(line: &str) -> Option<Vec<String>> {
    let (_, list) = line.split_once(": ")?;
    let mut sources = vec![String::new()];
    let mut chars = list.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&' ') => sources.last_mut()?.extend(chars.next()),
            ' ' => sources.push(String::new()),
            _ => sources.last_mut()?.push(c),
        }
    }
    sources.retain(|s| !s.is_empty());
    Some(sources)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// 依赖里记的是这一份编译结果的指纹，同名库的不同功能、检查和构建各有自己的指纹。
struct Sources<'a> {
    modified: HashMap<&'a Path, Option<SystemTime>>,
    units: HashMap<u64, &'a Unit>,
    outdated: HashMap<u64, bool>,
}

impl<'a> Sources<'a> {
    fn new(units: &'a [Unit]) -> Self {
        Self {
            modified: HashMap::new(),
            units: units.iter().map(|unit| (unit.hash, unit)).collect(),
            outdated: HashMap::new(),
        }
    }

    fn modified(&mut self, path: &'a Path) -> Option<SystemTime> {
        *self.modified.entry(path).or_insert_with(|| modified(path))
    }

    fn outdated(&mut self, unit: &'a Unit) -> bool {
        if let Some(&known) = self.outdated.get(&unit.hash) {
            return known;
        }
        self.outdated.insert(unit.hash, false);
        let own = unit
            .sources
            .iter()
            .any(|path| self.modified(path).is_none_or(|at| at > unit.built));
        let stale = own
            || unit.deps.iter().any(|hash| {
                self.units
                    .get(hash)
                    .copied()
                    .is_some_and(|dep| dep.built > unit.built || self.outdated(dep))
            });
        self.outdated.insert(unit.hash, stale);
        stale
    }
}

#[cfg(test)]
#[path = "trim_tests.rs"]
mod tests;
