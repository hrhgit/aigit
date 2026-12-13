//! `prune` 删整个工作目录前，先把有清单作证的生成物挪到 `<数据目录>/disk/trash/` 下的暂存处并再核一次摘要：
//! 挪走之后外面的编辑器再写原路径，会在工作目录里留下新文件，紧接着的复核扫描能看到并挡住删除；
//! 删除没做成时原样挪回。跨文件系统挪不动时不挪，只在原处核对（由紧接着的同一套判断兜底）。

use crate::now;
use crate::owned::ProvenFile;
use aigit_plugin_kit::owned::file_digest;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 已挪进暂存处的生成物（原路径 → 暂存路径）。
#[derive(Debug, Default)]
pub struct Staged {
    dir: Option<PathBuf>,
    moved: Vec<(PathBuf, PathBuf)>,
}

impl Staged {
    /// 删目录成功后丢掉暂存。
    pub fn discard(self) {
        if let Some(dir) = &self.dir {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// 删目录没做成：原样挪回；原处已被别人重新写了的留在暂存处，返回这些暂存路径。
    pub fn restore(self) -> Vec<PathBuf> {
        let mut left = Vec::new();
        for (orig, staged) in self.moved.iter().rev() {
            if fs::symlink_metadata(orig).is_ok() {
                left.push(staged.clone());
                continue;
            }
            if let Some(parent) = orig.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::rename(staged, orig).is_err() {
                left.push(staged.clone());
            }
        }
        if left.is_empty()
            && let Some(dir) = &self.dir
        {
            let _ = fs::remove_dir_all(dir);
        }
        left
    }
}

/// 把作证过的生成物挪进暂存处并核对摘要；有一个对不上就全部挪回并返回说明。
pub fn stage(trash: &Path, proven: &[ProvenFile]) -> Result<Staged, String> {
    if proven.is_empty() {
        return Ok(Staged::default());
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = trash.join(format!("generated-{}-{}-{seq}", now(), std::process::id()));
    let mut staged = Staged {
        dir: Some(dir.clone()),
        moved: Vec::new(),
    };
    for (idx, f) in proven.iter().enumerate() {
        let target = dir.join(idx.to_string());
        if let Err(e) = fs::create_dir_all(&dir) {
            return Err(fail(staged, format!("建暂存目录失败：{e}")));
        }
        if !parents_real_abs(f) {
            return Err(fail(staged, format!("{} 的上层目录已换成软链接", f.rel)));
        }
        match fs::rename(&f.abs, &target) {
            Ok(()) => staged.moved.push((f.abs.clone(), target.clone())),
            Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                // 挪不动：放回已挪的，改在原处核对。
                let left = staged.restore();
                if !left.is_empty() {
                    return Err(left_msg(&left));
                }
                return verify_in_place(proven).map(|()| Staged::default());
            }
            Err(e) => return Err(fail(staged, format!("挪走 {} 失败：{e}", f.rel))),
        }
        match fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_file() => {}
            _ => return Err(fail(staged, format!("{} 已不是普通文件", f.rel))),
        }
        if file_digest(&target).ok().as_deref() != Some(f.digest.as_str()) {
            return Err(fail(staged, format!("{} 在核对后又被改过", f.rel)));
        }
    }
    Ok(staged)
}

/// 复核时上层目录仍不是软链接（挪走前再看一次，免得挪的是软链接那头的文件）。
fn parents_real_abs(f: &ProvenFile) -> bool {
    let depth = f.rel.split('/').filter(|p| !p.is_empty()).count();
    f.abs
        .ancestors()
        .nth(depth)
        .is_some_and(|wt| aigit_plugin_kit::owned::parents_real(wt, &f.rel))
}

fn verify_in_place(proven: &[ProvenFile]) -> Result<(), String> {
    for f in proven {
        let regular = parents_real_abs(f)
            && fs::symlink_metadata(&f.abs).is_ok_and(|m| m.file_type().is_file());
        if !regular || file_digest(&f.abs).ok().as_deref() != Some(f.digest.as_str()) {
            return Err(format!("{} 在核对后又被改过", f.rel));
        }
    }
    Ok(())
}

fn fail(staged: Staged, why: String) -> String {
    let left = staged.restore();
    if left.is_empty() {
        format!("生成物没有安全依据，保留：{why}")
    } else {
        format!("{why}；{}", left_msg(&left))
    }
}

fn left_msg(left: &[PathBuf]) -> String {
    let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
    format!("原处已有新文件，生成物留在 {}", list.join("、"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::owned::bytes_digest;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aigit-disk-stage-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stage_restores_everything_when_a_file_changed_and_discards_on_success() {
        let root = tmp("basic");
        let wt = root.join("wt");
        let trash = root.join("trash");
        fs::create_dir_all(wt.join("g")).unwrap();
        fs::write(wt.join("g/a"), "a").unwrap();
        fs::write(wt.join("g/b"), "b-edited").unwrap();
        let files = vec![
            ProvenFile {
                rel: "g/a".into(),
                abs: wt.join("g/a"),
                digest: bytes_digest(b"a"),
            },
            ProvenFile {
                rel: "g/b".into(),
                abs: wt.join("g/b"),
                digest: bytes_digest(b"b"),
            },
        ];
        let msg = stage(&trash, &files).unwrap_err();
        assert!(msg.contains("g/b"), "{msg}");
        assert_eq!(fs::read_to_string(wt.join("g/a")).unwrap(), "a");
        assert_eq!(fs::read_to_string(wt.join("g/b")).unwrap(), "b-edited");

        let ok = stage(&trash, &files[..1]).unwrap();
        assert!(!wt.join("g/a").exists());
        assert!(ok.restore().is_empty());
        assert_eq!(fs::read_to_string(wt.join("g/a")).unwrap(), "a");
        let ok = stage(&trash, &files[..1]).unwrap();
        ok.discard();
        assert!(!wt.join("g/a").exists());
        let _ = fs::remove_dir_all(&root);
    }
}
