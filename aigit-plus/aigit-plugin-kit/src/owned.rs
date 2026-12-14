//! 生成物清单：安装程序在某个工作目录里从零创建（或核实只含自己内容）、删了能重新生成的文件，
//! 逐个记下相对路径、类型和内容摘要，绑定到这个工作目录。
//!
//! 清单放在该工作目录自己的 git 目录里（主检出是 `.git/`，其它是 `.git/worktrees/<名字>/`），
//! 文件名 [`MANIFEST_NAME`]；工作目录被 `git worktree remove` 或 `prune` 掉时随之消失，
//! 同一路径重建的新工作目录拿不到旧清单。清单里还记着工作目录路径，挪过位置的也不认。
//!
//! 这里只管格式、读写和“这个文件现在是否还和记下的一样”，不管查出不一样之后怎么办：
//! 写清单的是安装方，删不删由回收方自己判断（约定见 `docs/plus/disk/rules.md`）。

use crate::fsutil::{self, normalize_path};
use crate::{Error, Result, git};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 清单在工作目录 git 目录里的文件名。
pub const MANIFEST_NAME: &str = "aigit-generated.json";
/// 清单写锁在工作目录 git 目录里的文件名。
pub const MANIFEST_LOCK_NAME: &str = "aigit-generated.lock";
/// 当前格式号；读到更高的格式号一律当没有清单（回收变保守）。
pub const FORMAT: u32 = 1;

/// 清单里的一个文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedFile {
    /// 相对工作目录根、以 `/` 分隔的路径。
    pub path: String,
    /// 类型，目前只有 `"file"`（普通文件；软链接和目录从不记）。
    pub kind: String,
    /// 内容摘要，`sha256:<十六进制>`。
    pub digest: String,
    /// 这个文件属于哪条生成物路径（和 `aigit.generated` 的写法一样，如 `.agents/plugins/aigit-agent/`）。
    pub root: String,
    /// 写下这条的程序（如 `setup`）。
    pub owner: String,
}

/// 一个工作目录的生成物清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// 写清单时工作目录的规范路径。
    pub worktree: String,
    pub files: Vec<OwnedFile>,
}

/// 一个路径和清单对照的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// 普通文件，清单里有，内容摘要一致。
    Owned,
    /// 清单里没有这个路径（或没有绑定到本目录的清单）。
    Unrecorded,
    /// 清单里有，但内容已经改了。
    Changed,
    /// 不是普通文件（软链接、目录或别的），清单只认普通文件。
    NotFile,
    /// 盘上已经没有。
    Missing,
}

impl Proof {
    /// 核对当前路径和调用方选出的记录。归属者和是否允许删除由调用方判断。
    pub fn check(worktree: &Path, rel: &str, record: Option<&OwnedFile>) -> Self {
        let file = match open_regular(worktree, rel) {
            Ok(file) => file,
            Err(reason) => return reason,
        };
        let Some(rec) = record.filter(|r| r.path == rel) else {
            return Self::Unrecorded;
        };
        if rec.kind != "file" {
            return Self::Changed;
        }
        match digest_reader(file) {
            Ok(d) if d == rec.digest => Self::Owned,
            Ok(_) => Self::Changed,
            Err(_) => Self::NotFile,
        }
    }

    /// 固定原因码（给 JSON 用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owned => "owned",
            Self::Unrecorded => "unrecorded",
            Self::Changed => "changed",
            Self::NotFile => "not_file",
            Self::Missing => "missing",
        }
    }
}

impl Manifest {
    pub fn new(worktree: &Path, files: Vec<OwnedFile>) -> Self {
        Self {
            format: FORMAT,
            worktree: normalize_path(worktree).to_string_lossy().into_owned(),
            files,
        }
    }

    /// 清单是否记在这个工作目录名下（路径一致）。
    pub fn bound_to(&self, worktree: &Path) -> bool {
        self.format == FORMAT && fsutil::same_dir(Path::new(&self.worktree), worktree)
    }

    pub fn get(&self, rel: &str) -> Option<&OwnedFile> {
        self.files.iter().find(|f| f.path == rel)
    }

    /// 清单里认领的生成物路径（去重，保序）。
    pub fn roots(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for f in &self.files {
            if !out.contains(&f.root) {
                out.push(f.root.clone());
            }
        }
        out
    }

    /// 对照盘上的 `rel`：类型、内容都要和清单一致才是 [`Proof::Owned`]。
    pub fn prove(&self, worktree: &Path, rel: &str) -> Proof {
        Proof::check(worktree, rel, self.get(rel))
    }
}

/// 盘上一个路径的样子（不跟软链接）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    Missing,
    /// 软链接、目录或别的非普通文件。
    Other,
    /// 普通文件及其摘要。
    File(String),
}

/// `rel` 在工作目录里的每一级上层（不含它自己）凡是存在的都是真目录、不是软链接。
/// 不满足时路径会穿过软链接落到别处，既不能当作证据，也不能往里写或删。
pub fn parents_real(worktree: &Path, rel: &str) -> bool {
    let mut cur = worktree.to_path_buf();
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return false,
            Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
        }
    }
    true
}

/// 看 `<worktree>/<rel>` 现在是什么（读不出内容、或上层穿过软链接都按 [`FileState::Other`]）。
pub fn probe(worktree: &Path, rel: &str) -> FileState {
    match open_regular(worktree, rel).and_then(|f| digest_reader(f).map_err(|_| Proof::NotFile)) {
        Ok(digest) => FileState::File(digest),
        Err(Proof::Missing) => FileState::Missing,
        Err(_) => FileState::Other,
    }
}

fn open_regular(worktree: &Path, rel: &str) -> std::result::Result<fs::File, Proof> {
    if !parents_real(worktree, rel) {
        return Err(Proof::NotFile);
    }
    let abs = worktree.join(rel);
    match fs::symlink_metadata(&abs) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Proof::Missing),
        Ok(m) if m.file_type().is_file() => fs::File::open(&abs).map_err(|_| Proof::NotFile),
        _ => Err(Proof::NotFile),
    }
}

/// 工作目录对应的清单文件路径（不起 git 进程）。
pub fn manifest_path(worktree: &Path) -> Result<PathBuf> {
    let dirs = git::discover_dirs(worktree, false)?;
    Ok(dirs.git_dir.join(MANIFEST_NAME))
}

/// 工作目录对应的清单写锁文件路径（不起 git 进程）。
pub fn manifest_lock_path(worktree: &Path) -> Result<PathBuf> {
    let dirs = git::discover_dirs(worktree, false)?;
    Ok(dirs.git_dir.join(MANIFEST_LOCK_NAME))
}

fn load_at(path: &Path) -> Result<Option<Manifest>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(Error::new(
                "manifest",
                format!("{} 不能是符号链接", path.display()),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::new("io", format!("读 {} 失败：{e}", path.display()))),
    }
    let text = match fsutil::retry_on_sharing_violation(|| fs::read_to_string(path)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::new("io", format!("读 {} 失败：{e}", path.display()))),
    };
    let m: Manifest = serde_json::from_str(&text)
        .map_err(|e| Error::new("manifest", format!("{} 不是合法清单：{e}", path.display())))?;
    Ok(Some(m))
}

/// 读清单：没有文件返回 `None`；坏了报错（调用方按“没有依据”处理）。只读，不建锁文件。
pub fn load(worktree: &Path) -> Result<Option<Manifest>> {
    load_at(&manifest_path(worktree)?)
}

/// 读出绑定到本目录的清单；没有、坏了、格式不认识或不是本目录的都给 `None`。
pub fn load_bound(worktree: &Path) -> Option<Manifest> {
    load(worktree)
        .ok()
        .flatten()
        .filter(|m| m.bound_to(worktree))
}

fn lock_manifest(worktree: &Path) -> Result<(PathBuf, fsutil::FileLock)> {
    let dirs = git::discover_dirs(worktree, false)?;
    if !dirs.git_dir.is_dir() {
        return Err(Error::new(
            "io",
            format!("git 目录 {} 不存在或不是目录", dirs.git_dir.display()),
        ));
    }
    let lock = dirs.git_dir.join(MANIFEST_LOCK_NAME);
    let guard = fsutil::lock_exclusive_checked(&lock)
        .map_err(|e| Error::new("io", format!("锁 {} 失败：{e}", lock.display())))?;
    let current = git::discover_dirs(worktree, false)?;
    if !fsutil::same_dir(&current.git_dir, &dirs.git_dir) {
        return Err(Error::new(
            "io",
            format!(
                "工作目录 {} 的 git 目录在等待清单锁期间已变化",
                worktree.display()
            ),
        ));
    }
    Ok((dirs.git_dir.join(MANIFEST_NAME), guard))
}

fn split_by_owner(
    bound: Option<&Manifest>,
    owner: &str,
) -> (Vec<OwnedFile>, HashSet<String>, Vec<OwnedFile>) {
    let mut others = Vec::new();
    let mut other_paths = HashSet::new();
    let mut mine = Vec::new();
    if let Some(m) = bound {
        for f in &m.files {
            if f.owner == owner {
                mine.push(f.clone());
            } else {
                other_paths.insert(f.path.clone());
                others.push(f.clone());
            }
        }
    }
    mine.sort_by(|a, b| a.path.cmp(&b.path));
    (others, other_paths, mine)
}

fn normalize_mine(
    mine: Vec<OwnedFile>,
    owner: &str,
    other_paths: &HashSet<String>,
) -> Vec<OwnedFile> {
    let mut by_path: BTreeMap<String, OwnedFile> = BTreeMap::new();
    for f in mine {
        if other_paths.contains(&f.path) {
            continue;
        }
        by_path.insert(
            f.path.clone(),
            OwnedFile {
                owner: owner.to_string(),
                ..f
            },
        );
    }
    by_path.into_values().collect()
}

fn remove_manifest(path: &Path) -> Result<bool> {
    fsutil::retry_on_sharing_violation(|| match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    })
    .map_err(|e| Error::new("io", format!("删 {} 失败：{e}", path.display())))
}

/// 在工作目录清单排他锁（[`MANIFEST_LOCK_NAME`]）下读取盘上最新清单、由 `mutate` 更新 `owner`
/// 名下的条目并原子写回。
///
/// 别的生成者的条目原样保留，`mutate` 留下的条目若和别的生成者已记的路径相同则不接管、直接丢掉。
/// 清单损坏、不可读、是符号链接或格式号不受支持时拒绝写入并保留原文件；清单未绑定本目录（同格式号但
/// 拷来的、挪过位置的）时它的条目不作数，`mutate` 看到 `None` 与空列表，且只有实际写入新条目时才重写，
/// 避免无改动操作误删保守证据。整份清单空了就删掉文件。返回 `(是否改了盘上内容, mutate 返回值)`。
pub fn update<T>(
    worktree: &Path,
    owner: &str,
    mutate: impl FnOnce(Option<&Manifest>, &mut Vec<OwnedFile>) -> Result<T>,
) -> Result<(bool, T)> {
    let (path, _guard) = lock_manifest(worktree)?;
    let old = load_at(&path)?;
    if let Some(m) = &old
        && m.format != FORMAT
    {
        return Err(Error::new(
            "format",
            format!(
                "{} 的格式版本 {} 不受支持（仅支持 {FORMAT}）",
                path.display(),
                m.format
            ),
        ));
    }
    let bound = old.as_ref().filter(|m| m.bound_to(worktree));
    let (others, other_paths, mine_before) = split_by_owner(bound, owner);
    let mut mine = mine_before.clone();
    let out = mutate(bound, &mut mine)?;

    let mine_after = normalize_mine(mine, owner, &other_paths);
    if mine_after == mine_before {
        return Ok((false, out));
    }

    let mut all = others;
    all.extend(mine_after);
    all.sort_by(|a, b| a.path.cmp(&b.path));
    if all.is_empty() {
        return Ok((remove_manifest(&path)?, out));
    }
    let next = Manifest::new(worktree, all);
    if old.as_ref() == Some(&next) {
        return Ok((false, out));
    }
    let mut bytes = serde_json::to_vec_pretty(&next)?;
    bytes.push(b'\n');
    fsutil::write_atomic(&path, &bytes, true, false)
        .map_err(|e| Error::new("io", format!("写 {} 失败：{e}", path.display())))?;
    Ok((true, out))
}

/// 在工作目录清单排他锁下原子替换清单里 `owner` 名下的条目（按路径排序写出），别的生成者的条目
/// 原样保留；`files` 里和别的生成者已记的路径相同的条目不接管、直接丢掉。整份清单空了就删掉文件。
/// 规则详见 [`update`]。返回是否改了盘上内容。
pub fn save(worktree: &Path, owner: &str, files: Vec<OwnedFile>) -> Result<bool> {
    let (changed, ()) = update(worktree, owner, |_, mine| {
        *mine = files;
        Ok(())
    })?;
    Ok(changed)
}

/// 文件内容摘要：`sha256:<十六进制>`。
pub fn file_digest(path: &Path) -> std::io::Result<String> {
    digest_reader(fs::File::open(path)?)
}

fn digest_reader(mut f: fs::File) -> std::io::Result<String> {
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(bytes_digest(&buf))
}

/// 一段字节的摘要：`sha256:<十六进制>`。
pub fn bytes_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", crate::hash::sha256_hex(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_includes_algorithm_and_handles_many_blocks() {
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            bytes_digest(&million),
            "sha256:cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn prove_binds_type_content_and_worktree() {
        let dir = std::env::temp_dir().join(format!("aigit-kit-owned-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/a.json"), "{}").unwrap();
        let rec = OwnedFile {
            path: "sub/a.json".into(),
            kind: "file".into(),
            digest: bytes_digest(b"{}"),
            root: "sub/a.json".into(),
            owner: "test".into(),
        };
        let m = Manifest::new(&dir, vec![rec]);
        assert!(m.bound_to(&dir));
        assert!(!m.bound_to(&dir.join("sub")));
        assert_eq!(m.prove(&dir, "sub/a.json"), Proof::Owned);
        assert_eq!(m.prove(&dir, "sub"), Proof::NotFile);
        assert_eq!(m.prove(&dir, "sub/none"), Proof::Missing);
        fs::write(dir.join("sub/b.json"), "{}").unwrap();
        assert_eq!(m.prove(&dir, "sub/b.json"), Proof::Unrecorded);
        let mut rec = m.files[0].clone();
        assert_eq!(
            Proof::check(&dir, "sub/b.json", Some(&rec)),
            Proof::Unrecorded
        );
        rec.kind = "symlink".into();
        assert_eq!(Proof::check(&dir, "sub/a.json", Some(&rec)), Proof::Changed);
        assert_eq!(Proof::check(&dir, "sub/a.json/x", None), Proof::NotFile);
        fs::write(dir.join("sub/a.json"), "{\"x\":1}").unwrap();
        assert_eq!(m.prove(&dir, "sub/a.json"), Proof::Changed);
        assert_eq!(m.roots(), vec!["sub/a.json".to_string()]);
        #[cfg(unix)]
        {
            // 上层是软链接的路径不算普通文件，哪怕清单里有、内容也一样。
            fs::create_dir_all(dir.join("real")).unwrap();
            fs::write(dir.join("real/a.json"), "{}").unwrap();
            fs::remove_dir_all(dir.join("sub")).unwrap();
            std::os::unix::fs::symlink(dir.join("real"), dir.join("sub")).unwrap();
            assert!(!parents_real(&dir, "sub/a.json"));
            assert!(parents_real(&dir, "sub"));
            assert_eq!(m.prove(&dir, "sub/a.json"), Proof::NotFile);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
