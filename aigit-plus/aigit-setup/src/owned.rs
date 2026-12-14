//! 认领本程序装进工作目录、删了能重新生成的文件，记进该目录的生成物清单（`aigit_plugin_kit::owned`）。
//!
//! 认领只在安装当刻发生，依据是先后而不是内容：写之前先记下各目标路径的底子（[`baseline`]），
//! 只有原来不存在、或仍和清单里本程序记的一样的路径，安装后才记进清单（[`Baseline::record`]）。
//! 安装前就有的文件（哪怕内容和插件写的一模一样，比如用户手写的 `{}`、只有 `$schema` 的配置、
//! 自己定义的 `aigit` 市场、手抄的插件文件）、装好后又改过的、软链接或经过软链接的路径都不认领。
//! 重跑、`--check`、`dir_connected` 和卸载只核对、去掉不再相符的条目（[`compute`]、[`refresh`]），
//! 从不凭“看起来像插件的内容”补认领。清单里别的生成者记的条目不碰。

use crate::hosts::{self, Host, SourceChecker};
use crate::{Error, Result};
use aigit_plugin_kit::git;
use aigit_plugin_kit::owned::{self, FileState, Manifest, OwnedFile, Proof};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 写进清单的 `owner`。
pub const OWNER: &str = "setup";

/// 一个没被认领的宿主文件及原因（只列路径，不带内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unclaimed {
    pub path: String,
    /// `unrecorded`（没有本程序创建它的记录）| `changed`（装好后改过）|
    /// `not_file`（软链接等，或路径经过软链接）| `other_owner`（别的生成者记的）|
    /// `unverified_source`（无法核实生成物来源）。
    pub why: &'static str,
}

/// 核对一个工作目录清单的结果。
#[derive(Debug, Clone, Default)]
pub struct Claims {
    /// 本程序名下仍然相符的条目。
    pub files: Vec<OwnedFile>,
    pub unclaimed: Vec<Unclaimed>,
    /// 本程序名下有不再相符的条目要去掉（需要写清单）。
    pub changed: bool,
}

/// 只读核对：清单里本程序记的条目哪些还相符，宿主路径下哪些文件不归本程序（不新增认领）。
pub fn compute(wt: &Path) -> Claims {
    compute_with(wt, owned::load_bound(wt).as_ref())
}

fn compute_with(wt: &Path, manifest: Option<&Manifest>) -> Claims {
    let mut mine: Vec<OwnedFile> = manifest
        .map(|m| {
            m.files
                .iter()
                .filter(|f| f.owner == OWNER)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    mine.sort_by(|a, b| a.path.cmp(&b.path));
    let mut claims = Claims::default();
    for host in Host::ALL {
        for rel in host_files(wt, host) {
            match proof(manifest, wt, &rel, hosts::source_checker(host)) {
                Ok(rec) => claims.files.push(rec),
                Err(why) => claims.unclaimed.push(Unclaimed { path: rel, why }),
            }
        }
    }
    claims.files.sort_by(|a, b| a.path.cmp(&b.path));
    claims.changed = mine != claims.files;
    claims
}

/// 核对并写回清单（只去掉不再相符的条目）；`changed` 表示确实改了盘上的清单。
pub fn refresh(wt: &Path) -> Result<Claims> {
    let (changed, mut claims) = owned::update(wt, OWNER, |manifest, mine| {
        let claims = compute_with(wt, manifest);
        if claims.changed {
            *mine = claims.files.clone();
        }
        Ok(claims)
    })?;
    claims.changed = changed;
    Ok(claims)
}

/// 一次安装动手前各目标路径的底子：哪些路径安装后可以认领。
#[derive(Debug)]
pub struct Baseline {
    wt: PathBuf,
    may_claim: Vec<String>,
}

/// 记下 `rels` 现在的底子：原来不存在（上层也没有软链接），或者是本程序记过且内容没变的普通文件，
/// 才可能在安装后认领。
pub fn baseline(wt: &Path, rels: &[String]) -> Result<Baseline> {
    // 安装可能写回恰好与旧摘要相同的内容。动手前先作废已有的失效记录，
    // 即使安装中断，回收方也不能再按旧摘要认领用户文件。
    let (_, may_claim) = owned::update(wt, OWNER, |manifest, mine| {
        let mut may_claim = Vec::new();
        let mut stale: HashSet<&str> = HashSet::new();
        for rel in rels {
            let rec = manifest.and_then(|m| m.get(rel));
            if rec.is_some_and(|r| r.owner != OWNER) {
                continue;
            }
            let state = Proof::check(wt, rel, rec);
            if state == Proof::Owned && source_matches(wt, rel, hosts::source_checker_for_path(rel))
            {
                may_claim.push(rel.clone());
                continue;
            }
            if rec.is_some() {
                stale.insert(rel.as_str());
            }
            if state == Proof::Missing {
                may_claim.push(rel.clone());
            }
        }
        if !stale.is_empty() {
            mine.retain(|f| !stale.contains(f.path.as_str()));
        }
        Ok(may_claim)
    })?;
    Ok(Baseline {
        wt: wt.to_path_buf(),
        may_claim,
    })
}

impl Baseline {
    /// 安装后能不能认领 `rel`（安装前不存在或仍归本程序）。
    pub fn may_claim(&self, rel: &str) -> bool {
        self.may_claim.iter().any(|r| r == rel)
    }

    /// 挡路的文件已挪进备份，这个路径现在是空的，本次写出来的算从零创建。
    pub fn vacated(&mut self, rel: &str) {
        if !self.may_claim(rel) {
            self.may_claim.push(rel.to_string());
        }
    }

    /// 安装做完：可认领的路径现在是普通文件、且内容通过 `accept`（确实是插件写的样子）就记进清单，
    /// 否则去掉本程序在这个路径上的旧条目。`root` 是这些文件所属的生成物路径。
    pub fn record(&self, root: &str, accept: impl Fn(&str, &[u8]) -> bool) -> Result<()> {
        let wt = &self.wt;
        owned::update(wt, OWNER, |manifest, mine| {
            let mut files: Vec<OwnedFile> = compute_with(wt, manifest)
                .files
                .into_iter()
                .filter(|f| !self.may_claim(&f.path))
                .collect();
            for rel in &self.may_claim {
                if manifest
                    .and_then(|m| m.get(rel))
                    .is_some_and(|r| r.owner != OWNER)
                {
                    continue;
                }
                let FileState::File(digest) = owned::probe(wt, rel) else {
                    continue;
                };
                let Ok(bytes) = fs::read(wt.join(rel)) else {
                    continue;
                };
                if owned::bytes_digest(&bytes) == digest && accept(rel, &bytes) {
                    files.push(OwnedFile {
                        path: rel.clone(),
                        kind: "file".into(),
                        digest,
                        root: root.to_string(),
                        owner: OWNER.into(),
                    });
                }
            }
            *mine = files;
            Ok(())
        })?;
        Ok(())
    }
}

/// 这个文件此刻能不能当成本程序的东西删掉：未被 git 跟踪，清单里本程序记过、类型和内容都没变。
pub fn removable(wt: &Path, rel: &str, tracked: &HashSet<String>) -> bool {
    !tracked.contains(rel) && is_owned(wt, rel)
}

/// 清单里本程序记过 `rel`，它现在仍是同样内容的普通文件。
pub fn is_owned(wt: &Path, rel: &str) -> bool {
    proof(
        owned::load_bound(wt).as_ref(),
        wt,
        rel,
        hosts::source_checker_for_path(rel),
    )
    .is_ok()
}

/// `rel` 下被 git 跟踪的文件（相对工作目录根）。
pub fn tracked_under(wt: &Path, rel: &str) -> Result<HashSet<String>> {
    let mut cmd = git::command(wt);
    cmd.args(["ls-files", "-z", "--", rel]);
    let out = git::output(&mut cmd, None)?;
    if out.code != 0 {
        return Err(Error::new(
            "git",
            format!("git ls-files 失败：{}", out.stderr.trim()),
        ));
    }
    Ok(out.records().into_iter().collect())
}

/// 把一个不能证明归属、却挡在安装路径上的文件挪到 `<数据目录>/setup/backup/` 下，返回新位置。
pub fn backup(wt: &Path, rel: &str) -> Result<PathBuf> {
    let dirs = git::discover_dirs(wt, false)?;
    let stamp = format!("{}-{}", aigit_plugin_kit::now(), std::process::id());
    let label = wt
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());
    let dst = dirs
        .data_dir()
        .join("setup")
        .join("backup")
        .join(stamp)
        .join(label)
        .join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Error::new("io", format!("建备份目录 {} 失败：{e}", parent.display())))?;
    }
    fs::rename(wt.join(rel), &dst)
        .map_err(|e| Error::new("io", format!("备份 {rel} 失败：{e}")))?;
    Ok(dst)
}

/// 宿主在工作目录里可能放下的文件（相对路径，`/` 分隔）。不跟软链接、不进软链接目录：
/// 上层经过软链接时只列出那条路径本身（核对时按 `not_file`）。
pub fn host_files(wt: &Path, host: Host) -> Vec<String> {
    let mut out = Vec::new();
    let Some(pattern) = host.generated_pattern() else {
        return out;
    };
    let rel = pattern.trim_end_matches('/');
    if !owned::parents_real(wt, rel) {
        if wt.join(rel).exists() {
            out.push(rel.to_string());
        }
        return out;
    }
    walk(wt, rel, &mut out);
    out
}

/// 工作目录里还留着哪些宿主的项目级生成物（不论宿主程序在不在）。
pub fn hosts_on_disk(wt: &Path) -> Vec<Host> {
    Host::ALL
        .into_iter()
        .filter(|h| !host_files(wt, *h).is_empty())
        .collect()
}

/// 对照清单：本程序记过、仍是同样内容的普通文件给出那条记录，否则给出原因。
fn proof(
    manifest: Option<&Manifest>,
    wt: &Path,
    rel: &str,
    checker: Option<SourceChecker>,
) -> std::result::Result<OwnedFile, &'static str> {
    let rec = manifest.and_then(|m| m.get(rel));
    let mine = rec.filter(|r| r.owner == OWNER);
    match Proof::check(wt, rel, mine) {
        Proof::Missing => Err("unrecorded"),
        Proof::Unrecorded if rec.is_some() => Err("other_owner"),
        Proof::Owned if !source_matches(wt, rel, checker) => Err("unverified_source"),
        Proof::Owned => mine.cloned().ok_or("unrecorded"),
        reason => Err(reason.as_str()),
    }
}

fn source_matches(wt: &Path, rel: &str, checker: Option<SourceChecker>) -> bool {
    let Some(checker) = checker else {
        return true;
    };
    fs::read(wt.join(rel)).is_ok_and(|bytes| checker(wt, rel, &bytes))
}

fn walk(wt: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(meta) = fs::symlink_metadata(wt.join(rel)) else {
        return;
    };
    if !meta.file_type().is_dir() {
        out.push(rel.to_string());
        return;
    }
    let Ok(rd) = fs::read_dir(wt.join(rel)) else {
        return;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        walk(wt, &format!("{rel}/{name}"), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_owner_keeps_the_path_even_when_missing_or_changed() {
        let dir = std::env::temp_dir().join(format!("aigit-setup-other-{}", std::process::id()));
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        let rel = "settings.json";
        let rec = OwnedFile {
            owner: "other".into(),
            path: rel.into(),
            root: rel.into(),
            kind: "file".into(),
            digest: owned::bytes_digest(b"original"),
        };
        owned::save(&dir, "other", vec![rec]).unwrap();
        let m = owned::load_bound(&dir).unwrap();
        let check = |reason| {
            assert_eq!(proof(Some(&m), &dir, rel, None), Err(reason));
            assert!(!baseline(&dir, &[rel.to_owned()]).unwrap().may_claim(rel));
        };
        check("unrecorded");
        fs::write(dir.join(rel), b"original").unwrap();
        check("other_owner");
        fs::write(dir.join(rel), b"edited").unwrap();
        check("other_owner");
        fs::remove_file(dir.join(rel)).unwrap();
        fs::create_dir(dir.join(rel)).unwrap();
        check("not_file");
        fs::remove_dir_all(dir).unwrap();
    }
}
