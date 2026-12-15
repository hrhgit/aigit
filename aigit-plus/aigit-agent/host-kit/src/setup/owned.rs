//! Worktree generated-file ownership helpers shared by `aigit-setup` and host adapters.

use aigit_plugin_kit::owned::{self, FileState, OwnedFile, Proof};
use aigit_plugin_kit::{Error, Result, git};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const SETUP_OWNER: &str = "setup";

#[derive(Debug)]
pub struct Baseline {
    wt: PathBuf,
    may_claim: Vec<String>,
}

pub fn baseline_owned(wt: &Path, rels: &[String]) -> Result<Baseline> {
    let (_, may_claim) = owned::update(wt, SETUP_OWNER, |manifest, mine| {
        let mut may_claim = Vec::new();
        let mut stale: HashSet<&str> = HashSet::new();
        for rel in rels {
            let rec = manifest.and_then(|m| m.get(rel));
            if rec.is_some_and(|r| r.owner != SETUP_OWNER) {
                continue;
            }
            let state = Proof::check(wt, rel, rec);
            if state == Proof::Owned {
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
    pub fn may_claim(&self, rel: &str) -> bool {
        self.may_claim.iter().any(|r| r == rel)
    }

    pub fn vacated(&mut self, rel: &str) {
        if !self.may_claim(rel) {
            self.may_claim.push(rel.to_string());
        }
    }

    pub fn record(&self, root: &str, accept: impl Fn(&str, &[u8]) -> bool) -> Result<()> {
        let wt = &self.wt;
        owned::update(wt, SETUP_OWNER, |manifest, mine| {
            mine.retain(|f| {
                !self.may_claim(&f.path) && Proof::check(wt, &f.path, Some(f)) == Proof::Owned
            });
            for rel in &self.may_claim {
                if manifest
                    .and_then(|m| m.get(rel))
                    .is_some_and(|r| r.owner != SETUP_OWNER)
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
                    mine.push(OwnedFile {
                        path: rel.clone(),
                        kind: "file".into(),
                        digest,
                        root: root.to_string(),
                        owner: SETUP_OWNER.into(),
                    });
                }
            }
            Ok(())
        })?;
        Ok(())
    }
}

pub fn is_setup_owned(wt: &Path, rel: &str) -> bool {
    let m = owned::load_bound(wt);
    let rec = m
        .as_ref()
        .and_then(|m| m.get(rel))
        .filter(|r| r.owner == SETUP_OWNER);
    Proof::check(wt, rel, rec) == Proof::Owned
}

pub fn removable_owned(wt: &Path, rel: &str, tracked: &HashSet<String>) -> bool {
    !tracked.contains(rel) && is_setup_owned(wt, rel)
}

pub fn revoke_owned(wt: &Path, rels: &[&str]) -> Result<bool> {
    let (changed, ()) = owned::update(wt, SETUP_OWNER, |_, mine| {
        mine.retain(|f| !rels.contains(&f.path.as_str()));
        Ok(())
    })?;
    Ok(changed)
}

pub fn refresh_owned_under(wt: &Path, root_prefix: &str) -> Result<bool> {
    let prefix = root_prefix.trim_end_matches('/');
    let (changed, ()) = owned::update(wt, SETUP_OWNER, |_, mine| {
        mine.retain(|f| {
            let in_scope = f.path == prefix
                || (f.path.starts_with(prefix)
                    && f.path.as_bytes().get(prefix.len()) == Some(&b'/'));
            !in_scope || Proof::check(wt, &f.path, Some(f)) == Proof::Owned
        });
        Ok(())
    })?;
    Ok(changed)
}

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

pub fn backup_unowned(wt: &Path, rel: &str) -> Result<PathBuf> {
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

pub fn walk_host_files(wt: &Path, pattern: &str) -> Vec<String> {
    let rel = pattern.trim_end_matches('/');
    let mut out = Vec::new();
    if !owned::parents_real(wt, rel) {
        if wt.join(rel).exists() {
            out.push(rel.to_string());
        }
        return out;
    }
    walk_rel(wt, rel, &mut out);
    out
}

fn walk_rel(wt: &Path, rel: &str, out: &mut Vec<String>) {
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
        walk_rel(wt, &format!("{rel}/{name}"), out);
    }
}
