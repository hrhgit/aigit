//! 待清理 `prune-stage/<run-id>` 目录树的预检快照与隔离后身份/摘要完整复核。

use crate::prune_stage::{FILES_SUBDIR, META_NAME, StageMeta, is_safe_rel};
use aigit_plugin_kit::owned::bytes_digest;
use aigit_plugin_kit::platform::{self, DirFd, DirStat, EntryType, FileIdentity, PinnedNode};
use std::ffi::{OsStr, OsString};
use std::io::Read;

const MAX_STAGE_DEPTH: usize = 64;

pub(super) struct VerifiedFile {
    pub name: OsString,
    pub stat: DirStat,
    pub digest: String,
    pub pinned: PinnedNode,
}

pub(super) struct VerifiedFilesNode {
    pub id: FileIdentity,
    pub child_names: Vec<OsString>,
    pub leaves: Vec<VerifiedFile>,
    pub subdirs: Vec<(OsString, usize)>,
    pub dir_fd: Option<DirFd>,
}

pub(super) struct VerifiedFilesTree {
    pub root_dev: u64,
    pub nodes: Vec<VerifiedFilesNode>,
}

pub(super) struct VerifiedRun {
    pub run_stat: DirStat,
    pub run_fd: Option<DirFd>,
    pub expected_entries: Vec<OsString>,
    pub meta: Option<VerifiedFile>,
    pub files: Option<VerifiedFilesTree>,
}

/// 在隔离前经已钉住 `DirFd` 捕获待清理 run 的完整预期结构，并用 `PinnedNode`/`DirFd` 钉住每个对象，
/// 阻止替换窗口内内核复用 inode 号。`expected_meta` 为 `None` 时仅接受不含任何文件的空/已迁空 `files/`。
pub(super) fn capture_verified_run(
    run_fd: DirFd,
    stage_dev: u64,
    expected_meta: Option<(&StageMeta, &str)>,
) -> Option<VerifiedRun> {
    let run_stat = run_fd.stat().ok()?;
    if !run_stat.is_dir() || run_stat.dev != stage_dev {
        return None;
    }
    let mut entries = run_fd.read_entries().ok()?;
    entries.sort();
    for entry in &entries {
        if entry != OsStr::new(META_NAME) && entry != OsStr::new(FILES_SUBDIR) {
            return None;
        }
    }

    let meta = if entries.iter().any(|e| e == OsStr::new(META_NAME)) {
        let exp_digest = expected_meta.map(|(_, d)| d);
        Some(capture_verified_file(
            &run_fd,
            OsStr::new(META_NAME),
            exp_digest,
        )?)
    } else if expected_meta.is_some() {
        return None;
    } else {
        None
    };

    let files = if entries.iter().any(|e| e == OsStr::new(FILES_SUBDIR)) {
        let files_fd = run_fd.open_dir(OsStr::new(FILES_SUBDIR)).ok()?;
        let stage_meta = expected_meta.map(|(m, _)| m);
        Some(capture_files_tree(files_fd, run_stat.dev, stage_meta)?)
    } else {
        None
    };

    Some(VerifiedRun {
        run_stat,
        run_fd: Some(run_fd),
        expected_entries: entries,
        meta,
        files,
    })
}

/// 在独占 `0o700` 隔离槽内重新逐层核对 run 根目录、`meta.json` 与 `files/` 下所有目录和文件的身份与摘要。
pub(super) fn verify_isolated_run(q_fd: &DirFd, run_token: &OsStr, verified: &VerifiedRun) -> bool {
    let Ok(q_run_fd) = q_fd.open_dir(run_token) else {
        return false;
    };
    let Ok(st) = q_run_fd.stat() else {
        return false;
    };
    if !st.is_dir() || st.dev != verified.run_stat.dev || st.ino != verified.run_stat.ino {
        return false;
    }
    let Ok(mut entries) = q_run_fd.read_entries() else {
        return false;
    };
    entries.sort();
    if entries != verified.expected_entries {
        return false;
    }
    if let Some(meta) = &verified.meta
        && !verify_file_in_dir(&q_run_fd, OsStr::new(META_NAME), &meta.stat, &meta.digest)
    {
        return false;
    }
    if let Some(tree) = &verified.files {
        let Ok(q_files_fd) = q_run_fd.open_dir(OsStr::new(FILES_SUBDIR)) else {
            return false;
        };
        if !verify_isolated_files_node(&q_files_fd, tree, 0) {
            return false;
        }
    }
    true
}

pub(super) fn verify_file_in_dir(
    dir: &DirFd,
    name: &OsStr,
    expected_stat: &DirStat,
    expected_digest: &str,
) -> bool {
    let Ok(st) = dir.stat_entry(name) else {
        return false;
    };
    if !file_stat_matches_after_rename(&st, expected_stat) {
        return false;
    }
    let Some(digest) = read_and_digest_regular(dir, name, expected_stat) else {
        return false;
    };
    digest == expected_digest
}

fn capture_verified_file(
    dir: &DirFd,
    name: &OsStr,
    expected_digest: Option<&str>,
) -> Option<VerifiedFile> {
    let pinned = dir.pin_entry(name).ok()?;
    let stat = dir.stat_entry(name).ok()?;
    if stat.kind != EntryType::File {
        return None;
    }
    let pstat = pinned.stat().ok()?;
    if !file_stat_matches_after_rename(&pstat, &stat) {
        return None;
    }
    let digest = read_and_digest_regular(dir, name, &stat)?;
    if let Some(exp) = expected_digest
        && digest != exp
    {
        return None;
    }
    Some(VerifiedFile {
        name: name.to_os_string(),
        stat,
        digest,
        pinned,
    })
}

fn capture_files_tree(
    files_fd: DirFd,
    root_dev: u64,
    expected_meta: Option<&StageMeta>,
) -> Option<VerifiedFilesTree> {
    let files_stat = files_fd.stat().ok()?;
    if !files_stat.is_dir() || files_stat.dev != root_dev {
        return None;
    }
    let mut nodes = Vec::new();
    capture_files_node(
        files_fd,
        "",
        files_stat,
        root_dev,
        expected_meta,
        0,
        &mut nodes,
    )?;
    Some(VerifiedFilesTree { root_dev, nodes })
}

fn capture_files_node(
    dir_fd: DirFd,
    prefix: &str,
    dir_stat: DirStat,
    root_dev: u64,
    expected_meta: Option<&StageMeta>,
    depth: usize,
    nodes: &mut Vec<VerifiedFilesNode>,
) -> Option<usize> {
    if depth > MAX_STAGE_DEPTH {
        return None;
    }
    let mut names = dir_fd.read_entries().ok()?;
    names.sort();

    let mut leaves = Vec::new();
    let mut pending_subdirs = Vec::new();
    for name in &names {
        let st = dir_fd.stat_entry(name).ok()?;
        let seg = name.to_str()?;
        let rel = if prefix.is_empty() {
            seg.to_string()
        } else {
            format!("{prefix}/{seg}")
        };
        if !is_safe_rel(&rel) {
            return None;
        }
        if st.kind == EntryType::Dir {
            if st.dev != root_dev {
                return None;
            }
            let sub_fd = dir_fd.open_dir(name).ok()?;
            let sub_st = sub_fd.stat().ok()?;
            if !sub_st.is_dir() || sub_st.dev != root_dev || sub_st.identity() != st.identity() {
                return None;
            }
            pending_subdirs.push((name.clone(), rel, sub_fd, sub_st));
        } else {
            let meta = expected_meta?;
            if st.kind != EntryType::File {
                return None;
            }
            let rec = meta.files.iter().find(|f| f.rel == rel)?;
            let vf = capture_verified_file(&dir_fd, name, Some(&rec.digest))?;
            leaves.push(vf);
        }
    }

    let node_idx = nodes.len();
    nodes.push(VerifiedFilesNode {
        id: dir_stat.identity(),
        child_names: names,
        leaves,
        subdirs: Vec::with_capacity(pending_subdirs.len()),
        dir_fd: Some(dir_fd),
    });

    let mut subdirs = Vec::with_capacity(pending_subdirs.len());
    for (sub_name, sub_rel, sub_fd, sub_st) in pending_subdirs {
        let sub_idx = capture_files_node(
            sub_fd,
            &sub_rel,
            sub_st,
            root_dev,
            expected_meta,
            depth + 1,
            nodes,
        )?;
        subdirs.push((sub_name, sub_idx));
    }
    nodes[node_idx].subdirs = subdirs;
    Some(node_idx)
}

fn verify_isolated_files_node(dir_fd: &DirFd, tree: &VerifiedFilesTree, idx: usize) -> bool {
    let node = &tree.nodes[idx];
    let Ok(st) = dir_fd.stat() else {
        return false;
    };
    if !st.is_dir() || st.dev != tree.root_dev || st.identity() != node.id {
        return false;
    }
    let Ok(mut names) = dir_fd.read_entries() else {
        return false;
    };
    names.sort();
    if names != node.child_names {
        return false;
    }
    for leaf in &node.leaves {
        if !verify_file_in_dir(dir_fd, &leaf.name, &leaf.stat, &leaf.digest) {
            return false;
        }
    }
    for (sub_name, sub_idx) in &node.subdirs {
        let Ok(sub_fd) = dir_fd.open_dir(sub_name) else {
            return false;
        };
        if !verify_isolated_files_node(&sub_fd, tree, *sub_idx) {
            return false;
        }
    }
    true
}

fn read_and_digest_regular(dir: &DirFd, name: &OsStr, expected: &DirStat) -> Option<String> {
    let mut file = dir.open_file_ro(name).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.is_file() || platform::file_inode(&fmeta) != expected.ino {
        return None;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let after = dir.stat_entry(name).ok()?;
    if !file_stat_matches_after_rename(&after, expected) {
        return None;
    }
    Some(bytes_digest(&buf))
}

fn file_stat_matches_after_rename(actual: &DirStat, expected: &DirStat) -> bool {
    actual.kind == EntryType::File
        && actual.dev == expected.dev
        && actual.ino == expected.ino
        && actual.len == expected.len
        && actual.mtime_secs == expected.mtime_secs
        && actual.mtime_nsec == expected.mtime_nsec
}
