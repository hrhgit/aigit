//! `prune` 删整个工作目录前，先把有清单作证的生成物挪到 `<数据目录>/disk/prune-stage/`
//! （独立于 `trash/`，绝不被 `clean`/`sweep`/`prune` 开头的清空误删）并记录元数据、再核摘要；
//! 挪走之后外面的编辑器再写原路径，紧接着的复核扫描能看到并挡住删除。
//! 删除没做成或中途被杀时，优先按非覆盖方式挪回原处；无法安全放回的移入持久目录
//! `<数据目录>/disk/preserved/`（保留原相对路径与来源元数据），供用户找回。

pub(crate) use crate::prune_recover::recover_interrupted_locked;
pub use crate::prune_recover::{has_pending_for, recover_interrupted};

use crate::owned::ProvenFile;
use crate::prune_guard::verify_exact_worktree_dir;
use crate::remove::{ensure_real_dir, remove_tree_nofollow};
use crate::{now, testhook};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::owned::{file_digest, parents_real};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const STAGE_FORMAT: u32 = 1;
pub(crate) const STAGE_SUBDIR: &str = "prune-stage";
pub(crate) const PRESERVED_SUBDIR: &str = "preserved";
pub(crate) const META_NAME: &str = "meta.json";
pub(crate) const FILES_SUBDIR: &str = "files";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StageFileMeta {
    pub(crate) rel: String,
    pub(crate) digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StageMeta {
    pub(crate) format: u32,
    pub(crate) worktree: String,
    pub(crate) git_dir: String,
    pub(crate) files: Vec<StageFileMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreservedMeta {
    format: u32,
    worktree: String,
    git_dir: String,
    reason: String,
    files: Vec<String>,
}

#[derive(Debug, Clone)]
struct MovedFile {
    rel: String,
    orig: PathBuf,
    staged: PathBuf,
}

/// 已挪进独立暂存区的生成物。
#[derive(Debug, Default)]
pub struct Staged {
    state_dir: PathBuf,
    run_id: String,
    stage_dir: Option<PathBuf>,
    worktree: PathBuf,
    git_dir: PathBuf,
    moved: Vec<MovedFile>,
}

impl Staged {
    /// 删工作目录成功后丢掉已作证的暂存副本。
    pub fn discard(self) {
        if let Some(dir) = &self.stage_dir {
            let _ = remove_tree_nofollow(dir);
        }
    }

    /// 删目录没做成：核验工作目录与上层真实目录后非覆盖放回；无法安全放回的移入持久 `preserved/`，
    /// 返回这些持久保留路径。
    pub fn restore(self) -> Vec<PathBuf> {
        let Some(stage_dir) = &self.stage_dir else {
            return Vec::new();
        };
        let mut preserved = Vec::new();
        let mut preserved_rels = Vec::new();
        let mut all_drained = true;
        let wt_ok = verify_exact_worktree_dir(&self.worktree, &self.git_dir);

        for item in self.moved.iter().rev() {
            if wt_ok && try_restore_one(&self.worktree, &item.rel, &item.staged, &item.orig) {
                continue;
            }
            match move_to_preserved(
                &self.state_dir,
                &self.run_id,
                &self.worktree,
                &item.rel,
                &item.staged,
            ) {
                Ok(dst) => {
                    preserved.push(dst);
                    preserved_rels.push(item.rel.clone());
                }
                Err(_) => {
                    all_drained = false;
                    preserved.push(item.staged.clone());
                }
            }
        }
        if !preserved_rels.is_empty() {
            write_preserved_meta(
                &self.state_dir,
                &self.run_id,
                &self.worktree,
                &self.git_dir,
                "原处已有新文件或目录已变更，保留暂存副本供找回",
                &preserved_rels,
            );
        }
        if all_drained {
            let _ = remove_tree_nofollow(stage_dir);
        }
        preserved
    }
}

/// 把作证过的生成物挪进 `<state_dir>/prune-stage/<run-id>/files/<rel>` 并前后两次核对类型与摘要；
/// 任一项不符就全部放回（放不回的进持久 `preserved/`）并返回说明。
pub fn stage(
    state_dir: &Path,
    wt: &Path,
    git_dir: &Path,
    proven: &[ProvenFile],
) -> Result<Staged, String> {
    if proven.is_empty() {
        return Ok(Staged::default());
    }
    for f in proven {
        if !is_safe_rel(&f.rel) {
            return Err(format!("生成物相对路径非法：{}", f.rel));
        }
    }
    if !verify_exact_worktree_dir(wt, git_dir) {
        return Err("工作目录在移出生成物前已变动，不动".to_string());
    }

    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let run_id = format!("{}-{}-{seq}", now(), std::process::id());
    let stage_dir = state_dir.join(STAGE_SUBDIR).join(&run_id);
    if let Err(e) = write_stage_meta(&stage_dir, wt, git_dir, proven) {
        return Err(format!("写暂存记录失败：{e}"));
    }

    let mut staged = Staged {
        state_dir: state_dir.to_path_buf(),
        run_id,
        stage_dir: Some(stage_dir.clone()),
        worktree: wt.to_path_buf(),
        git_dir: git_dir.to_path_buf(),
        moved: Vec::new(),
    };
    for f in proven {
        if let Err(why) = precheck_file(wt, git_dir, f) {
            return Err(fail(staged, why));
        }
        testhook::pause("before_stage_rename");
        let target = stage_dir.join(FILES_SUBDIR).join(&f.rel);
        if let Some(parent) = target.parent()
            && let Err(e) = fs::create_dir_all(parent)
        {
            return Err(fail(staged, format!("建暂存目录失败：{e}")));
        }
        match fs::rename(&f.abs, &target) {
            Ok(()) => {
                staged.moved.push(MovedFile {
                    rel: f.rel.clone(),
                    orig: f.abs.clone(),
                    staged: target.clone(),
                });
                testhook::failpoint("after_stage_rename");
            }
            Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                let left = staged.restore();
                if !left.is_empty() {
                    return Err(left_msg(&left));
                }
                return verify_in_place(wt, git_dir, proven).map(|()| Staged::default());
            }
            Err(e) => return Err(fail(staged, format!("挪走 {} 失败：{e}", f.rel))),
        }
        if let Err(why) = postcheck_staged_file(&target, f) {
            return Err(fail(staged, why));
        }
    }
    Ok(staged)
}

fn precheck_file(wt: &Path, git_dir: &Path, f: &ProvenFile) -> Result<(), String> {
    if !verify_exact_worktree_dir(wt, git_dir) {
        return Err("工作目录在移出生成物前已变动".to_string());
    }
    if !parents_real(wt, &f.rel) {
        return Err(format!("{} 的上层目录已换成软链接", f.rel));
    }
    match fs::symlink_metadata(&f.abs) {
        Ok(m) if m.file_type().is_file() => {}
        Ok(_) => return Err(format!("{} 已不是普通文件", f.rel)),
        Err(_) => return Err(format!("{} 在核对后已消失或不可访问", f.rel)),
    }
    if file_digest(&f.abs).ok().as_deref() != Some(f.digest.as_str()) {
        return Err(format!("{} 在核对后又被改过", f.rel));
    }
    Ok(())
}

fn postcheck_staged_file(target: &Path, f: &ProvenFile) -> Result<(), String> {
    match fs::symlink_metadata(target) {
        Ok(m) if m.file_type().is_file() => {}
        _ => return Err(format!("{} 已不是普通文件", f.rel)),
    }
    if file_digest(target).ok().as_deref() != Some(f.digest.as_str()) {
        return Err(format!("{} 在核对后又被改过", f.rel));
    }
    Ok(())
}

fn verify_in_place(wt: &Path, git_dir: &Path, proven: &[ProvenFile]) -> Result<(), String> {
    for f in proven {
        precheck_file(wt, git_dir, f)?;
    }
    Ok(())
}

pub(crate) fn try_restore_one(wt: &Path, rel: &str, staged: &Path, orig: &Path) -> bool {
    if !parents_real(wt, rel) || fs::symlink_metadata(orig).is_ok() {
        return false;
    }
    if let Some(parent) = orig.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    if !parents_real(wt, rel) {
        return false;
    }
    move_no_overwrite(staged, orig).is_ok()
}

fn move_no_overwrite(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dst).is_ok() {
        return Err(io::Error::new(ErrorKind::AlreadyExists, "target exists"));
    }
    let is_regular = fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_file());
    if is_regular {
        match fs::hard_link(src, dst) {
            Ok(()) => {
                let _ = fs::remove_file(src);
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(e),
            Err(e) if e.kind() == ErrorKind::Unsupported => {}
            Err(e) => return Err(e),
        }
    }
    if fs::symlink_metadata(dst).is_ok() {
        return Err(io::Error::new(ErrorKind::AlreadyExists, "target exists"));
    }
    fs::rename(src, dst)
}

pub(crate) fn move_to_preserved(
    state_dir: &Path,
    run_id: &str,
    wt: &Path,
    rel: &str,
    staged: &Path,
) -> io::Result<PathBuf> {
    let preserved_root = state_dir.join(PRESERVED_SUBDIR);
    ensure_real_dir(&preserved_root, "disk/preserved").map_err(|e| e.into_io())?;
    let base = preserved_root.join(run_id).join(wt_label(wt));
    let mut dst = base.join(rel);
    if fs::symlink_metadata(&dst).is_ok() {
        let mut n = 1u32;
        loop {
            let candidate = base.join(format!("{rel}.{n}"));
            if fs::symlink_metadata(&candidate).is_err() {
                dst = candidate;
                break;
            }
            n = n.saturating_add(1);
        }
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if !parents_real(&preserved_root, &format!("{run_id}/{}/{rel}", wt_label(wt))) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "preserved 目标父目录不是真实目录",
        ));
    }
    fs::rename(staged, &dst)?;
    Ok(dst)
}

fn write_stage_meta(
    stage_dir: &Path,
    wt: &Path,
    git_dir: &Path,
    proven: &[ProvenFile],
) -> io::Result<()> {
    let meta = StageMeta {
        format: STAGE_FORMAT,
        worktree: wt.to_string_lossy().into_owned(),
        git_dir: git_dir.to_string_lossy().into_owned(),
        files: proven
            .iter()
            .map(|f| StageFileMeta {
                rel: f.rel.clone(),
                digest: f.digest.clone(),
            })
            .collect(),
    };
    let mut bytes = serde_json::to_vec_pretty(&meta).map_err(io::Error::other)?;
    bytes.push(b'\n');
    fsutil::write_atomic(&stage_dir.join(META_NAME), &bytes, true, false)
}

pub(crate) fn parse_stage_meta(bytes: &[u8]) -> Result<StageMeta, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let meta: StageMeta = serde_json::from_str(text).map_err(|_| ())?;
    if meta.format != STAGE_FORMAT
        || meta.worktree.is_empty()
        || meta.git_dir.is_empty()
        || !meta.files.iter().all(|f| is_safe_rel(&f.rel))
    {
        return Err(());
    }
    Ok(meta)
}

pub(crate) fn read_stage_meta(run_dir: &Path) -> Result<StageMeta, ()> {
    let meta_path = run_dir.join(META_NAME);
    if !fs::symlink_metadata(&meta_path).is_ok_and(|m| m.file_type().is_file()) {
        return Err(());
    }
    let bytes = fs::read(&meta_path).map_err(|_| ())?;
    parse_stage_meta(&bytes)
}

pub(crate) fn serialize_preserved_meta(
    wt: &Path,
    git_dir: &Path,
    reason: &str,
    rels: &[String],
) -> Option<Vec<u8>> {
    let meta = PreservedMeta {
        format: STAGE_FORMAT,
        worktree: wt.to_string_lossy().into_owned(),
        git_dir: git_dir.to_string_lossy().into_owned(),
        reason: reason.to_string(),
        files: rels.to_vec(),
    };
    let mut bytes = serde_json::to_vec_pretty(&meta).ok()?;
    bytes.push(b'\n');
    Some(bytes)
}

pub(crate) fn write_preserved_meta(
    state_dir: &Path,
    run_id: &str,
    wt: &Path,
    git_dir: &Path,
    reason: &str,
    rels: &[String],
) {
    if ensure_real_dir(&state_dir.join(PRESERVED_SUBDIR), "disk/preserved").is_err() {
        return;
    }
    if let Some(bytes) = serialize_preserved_meta(wt, git_dir, reason, rels) {
        let path = state_dir
            .join(PRESERVED_SUBDIR)
            .join(run_id)
            .join(META_NAME);
        let _ = fsutil::write_atomic(&path, &bytes, false, false);
    }
}

pub(crate) fn wt_label(wt: &Path) -> String {
    let raw = wt
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "worktree".to_string());
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "worktree".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn is_safe_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return false;
    }
    let mut has_component = false;
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(_) => has_component = true,
            _ => return false,
        }
    }
    has_component
}

fn fail(staged: Staged, why: String) -> String {
    let left = staged.restore();
    if left.is_empty() {
        format!("生成物没有安全依据，保留：{why}")
    } else {
        format!("{why}；{}", left_msg(&left))
    }
}

pub(crate) fn left_msg(left: &[PathBuf]) -> String {
    let list: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
    format!(
        "原处已有新文件或目录已变更，生成物已保留在 {} 供找回",
        list.join("、")
    )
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

    fn bind_fake_worktree(root: &Path, name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let common = root.join("repo/.git");
        let admin = common.join("worktrees").join(name);
        let wt = root.join(name);
        fs::create_dir_all(&admin).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(
            admin.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        (common, wt, admin)
    }

    #[test]
    fn stage_prechecks_before_moving_restores_and_preserves_durably() {
        let root = tmp("basic");
        let (common, wt, admin) = bind_fake_worktree(&root, "wt");
        let state_dir = root.join("disk");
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
        let msg = stage(&state_dir, &wt, &admin, &files).unwrap_err();
        assert!(msg.contains("g/b"), "{msg}");
        assert_eq!(fs::read_to_string(wt.join("g/a")).unwrap(), "a");
        assert_eq!(fs::read_to_string(wt.join("g/b")).unwrap(), "b-edited");

        let ok = stage(&state_dir, &wt, &admin, &files[..1]).unwrap();
        assert!(!wt.join("g/a").exists());
        fs::write(wt.join("g/a"), "user-new").unwrap();
        let left = ok.restore();
        assert_eq!(left.len(), 1);
        assert!(left[0].starts_with(state_dir.join("preserved")));
        assert!(left[0].ends_with("wt/g/a"));
        assert_eq!(fs::read_to_string(&left[0]).unwrap(), "a");
        assert_eq!(fs::read_to_string(wt.join("g/a")).unwrap(), "user-new");

        fs::write(wt.join("g/a"), "a").unwrap();
        let interrupted = stage(&state_dir, &wt, &admin, &files[..1]).unwrap();
        std::mem::forget(interrupted);
        assert!(!wt.join("g/a").exists());
        assert!(has_pending_for(&state_dir, &wt, &admin));
        let notes = recover_interrupted(&state_dir, &common);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(fs::read_to_string(wt.join("g/a")).unwrap(), "a");
        assert!(!has_pending_for(&state_dir, &wt, &admin));

        let _ = fs::remove_dir_all(&root);
    }
}
