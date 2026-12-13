//! 生成物要有独立的安全依据才跟着整个工作目录删（`prune` 第 5 条，预演、实跑和删前复核共用）。
//!
//! 安装程序装进工作目录的文件，由该工作目录自己的生成物清单（`aigit_plugin_kit::owned`）作证：
//! 清单绑定在这个工作目录上，文件是普通文件，内容摘要和清单一致。新版 `aigit-setup` 不再把
//! 宿主路径写进公共配置 `aigit.generated`，回收方直接从清单和 `aigit.generated` 两处汇集候选。
//! 作证的范围（“证据根”）是清单里认领的生成物路径，加上旧版 `aigit-setup` 写过的两条宿主路径。
//! 证据根以外、由用户或别的程序写进 `aigit.generated` 的条目照旧按声明放行。证据根里任何没有
//! 依据的文件（手改过、清单没记、软链接替换、旧安装没清单、多出来的文件）都挡住回收，并逐个给出原因。

use crate::generated::GeneratedEntry;
use aigit_plugin_kit::owned::{self, Manifest, Proof};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

/// 过渡：旧版 `aigit-setup` 只往 `aigit.generated` 写这两条、不写生成物清单，可能还在
/// `aigit-setup.generated` 落盘前中断。不论条目是谁写的，这两处都要有清单作证才删，
/// 缺依据时保留。删除条件：安装包不再支持从未写过生成物清单的 `aigit-setup` 版本升级。
const LEGACY_SETUP_ROOTS: [&str; 2] = [".claude/settings.json", ".agents/plugins/aigit-agent"];

/// 一个因缺少依据而挡住回收的生成物路径。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unproven {
    pub path: String,
    /// `unrecorded` | `changed` | `not_file`（见 `aigit_plugin_kit::owned::Proof`）。
    pub why: &'static str,
}

/// 有清单作证、删目录前要先挪到可恢复位置的文件。
#[derive(Debug, Clone)]
pub struct ProvenFile {
    pub rel: String,
    pub abs: PathBuf,
    pub digest: String,
}

/// 一个工作目录里全部生成物的判断结果。
#[derive(Debug, Clone, Default)]
pub struct GeneratedJudgement {
    /// 可以随目录删的路径：证据根以外的整条生成物，加上证据根里作证过的文件。
    pub allowed: Vec<PathBuf>,
    pub proven: Vec<ProvenFile>,
    pub unproven: Vec<Unproven>,
}

enum ManifestState {
    Bound(Manifest),
    /// 清单格式合法但未绑定到当前工作目录（例如检出被移到新目录、或从别处拷来）：
    /// 其中的根仍必须受证据保护，但清单本身不作数。
    Unbound(Manifest),
    /// 清单损坏、不可读或格式号不认识：对全部生成物按缺依据保守保留。
    CorruptOrUnknown,
    Missing,
}

fn load_manifest_state(wt: &Path) -> ManifestState {
    match owned::load(wt) {
        Ok(Some(m)) if m.bound_to(wt) => ManifestState::Bound(m),
        Ok(Some(m)) if m.format == owned::FORMAT => ManifestState::Unbound(m),
        Ok(Some(_)) | Err(_) => ManifestState::CorruptOrUnknown,
        Ok(None) => ManifestState::Missing,
    }
}

/// 判断 `generated` 里哪些路径有依据可删（只读，不改任何文件）。
pub fn judge(wt: &Path, generated: &[GeneratedEntry]) -> GeneratedJudgement {
    let state = load_manifest_state(wt);
    let (trusted, roots, require_all) = match &state {
        ManifestState::Bound(m) => (Some(m), proof_roots(Some(m)), false),
        ManifestState::Unbound(m) => (None, proof_roots(Some(m)), false),
        ManifestState::CorruptOrUnknown => (None, proof_roots(None), true),
        ManifestState::Missing => (None, proof_roots(None), false),
    };
    let mut out = GeneratedJudgement::default();
    for entry in generated {
        if !require_all && !roots.iter().any(|r| overlaps(&entry.rel, r)) {
            out.allowed.push(entry.abs.clone());
            continue;
        }
        let mut files = Vec::new();
        walk(wt, &entry.rel, &mut files);
        for rel in files {
            let abs = wt.join(&rel);
            if !require_all && !roots.iter().any(|r| within(&rel, r)) {
                out.allowed.push(abs);
                continue;
            }
            let proof = match trusted {
                Some(m) => m.prove(wt, &rel),
                None => unrecorded_or_not_file(wt, &rel),
            };
            match (proof, trusted.and_then(|m| m.get(&rel))) {
                (Proof::Owned, Some(rec)) => {
                    out.allowed.push(abs.clone());
                    out.proven.push(ProvenFile {
                        rel,
                        abs,
                        digest: rec.digest.clone(),
                    });
                }
                (Proof::Missing, _) => {}
                (p, _) => out.unproven.push(Unproven {
                    path: rel,
                    why: p.as_str(),
                }),
            }
        }
    }
    out.unproven.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn unrecorded_or_not_file(wt: &Path, rel: &str) -> Proof {
    match owned::probe(wt, rel) {
        owned::FileState::File(_) => Proof::Unrecorded,
        owned::FileState::Other => Proof::NotFile,
        owned::FileState::Missing => Proof::Missing,
    }
}

fn proof_roots(manifest: Option<&Manifest>) -> Vec<String> {
    let mut roots: Vec<String> = LEGACY_SETUP_ROOTS.iter().map(|s| s.to_string()).collect();
    for r in manifest.map(Manifest::roots).unwrap_or_default() {
        let norm = norm_rel(&r);
        if !norm.is_empty() && !roots.contains(&norm) {
            roots.push(norm);
        }
    }
    roots
}

pub(crate) fn norm_rel(p: &str) -> String {
    p.trim()
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

/// `rel` 是 `root` 本身或在它下面。
pub(crate) fn within(rel: &str, root: &str) -> bool {
    rel == root || (rel.starts_with(root) && rel.as_bytes().get(root.len()) == Some(&b'/'))
}

/// 两条路径有包含关系（任一在另一个下面或相等）。
fn overlaps(a: &str, b: &str) -> bool {
    within(a, b) || within(b, a)
}

/// 列出 `rel` 下所有非目录项（不跟软链接、不进软链接目录；`rel` 本身不是目录、或上层经过软链接时
/// 就是它自己）。
fn walk(wt: &Path, rel: &str, out: &mut Vec<String>) {
    let abs = wt.join(rel);
    if !owned::parents_real(wt, rel) {
        if fs::symlink_metadata(&abs).is_ok() {
            out.push(rel.to_string());
        }
        return;
    }
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return;
    };
    if !meta.file_type().is_dir() {
        out.push(rel.to_string());
        return;
    }
    let Ok(rd) = fs::read_dir(&abs) else {
        out.push(rel.to_string());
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
    use aigit_plugin_kit::owned::{OwnedFile, bytes_digest};

    #[test]
    fn roots_overlap_and_legacy_paths_need_proof() {
        assert!(within(
            ".agents/plugins/aigit-agent/hooks.json",
            ".agents/plugins/aigit-agent"
        ));
        assert!(!within(
            ".agents/plugins/aigit-agent2/x",
            ".agents/plugins/aigit-agent"
        ));
        assert!(overlaps(".claude", ".claude/settings.json"));
        assert!(!overlaps("custom.gen", ".claude/settings.json"));
        let m = Manifest::new(
            Path::new("/tmp/x"),
            vec![OwnedFile {
                path: "gen/a".into(),
                kind: "file".into(),
                digest: bytes_digest(b"a"),
                root: "gen/".into(),
                owner: "setup".into(),
            }],
        );
        let roots = proof_roots(Some(&m));
        assert!(roots.contains(&".claude/settings.json".to_string()));
        assert!(roots.contains(&"gen".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn walk_does_not_enter_a_symlinked_parent() {
        let dir =
            std::env::temp_dir().join(format!("aigit-disk-owned-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("wt/.agents")).unwrap();
        fs::create_dir_all(dir.join("elsewhere/aigit-agent")).unwrap();
        fs::write(dir.join("elsewhere/aigit-agent/hooks.json"), "{}").unwrap();
        std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("wt/.agents/plugins")).unwrap();
        let wt = dir.join("wt");
        let mut out = Vec::new();
        walk(&wt, ".agents/plugins/aigit-agent", &mut out);
        assert_eq!(out, vec![".agents/plugins/aigit-agent".to_string()]);
        let entry = GeneratedEntry {
            rel: ".agents/plugins/aigit-agent".into(),
            abs: wt.join(".agents/plugins/aigit-agent"),
            is_dir: true,
            is_symlink: false,
            pattern: ".agents/plugins/aigit-agent/".into(),
        };
        let j = judge(&wt, &[entry]);
        assert!(j.proven.is_empty() && j.allowed.is_empty(), "{j:?}");
        assert_eq!(j.unproven.len(), 1);
        assert_eq!(j.unproven[0].why, "not_file");
        let _ = fs::remove_dir_all(&dir);
    }
}
