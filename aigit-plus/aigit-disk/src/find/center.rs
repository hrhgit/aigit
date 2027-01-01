//! 找到标记就停。要核算整仓时，同时合计一路经过的非缓存文件。
use super::{CacheCandidate, CacheScope, CacheWhy, has_cachedir_tag};
use crate::measure::{Contents, is_different_fs};
use crate::project::{Center, Scan};
use aigit_plugin_kit::platform::{self, DiskMetadata, DiskReader, EntryType};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

#[derive(Default)]
struct Layer {
    files: Contents,
    children: Vec<(OsString, DiskMetadata)>,
}

impl Layer {
    fn add(&mut self, name: Option<OsString>, meta: DiskMetadata) {
        if !meta.is_dir() {
            self.files.add_file(meta.disk);
        }
        if let Some(name) = name {
            self.children.push((name, meta));
        }
    }
}

/// 仅读目录名时用目录项类型跳过普通文件。读不全一层时仍按原规则找标记，
/// 整仓核算自行读取，不能把半份结果当成完整计量。
fn children(
    dir: &Path,
    reader: &mut DiskReader,
    center: &mut Option<Center>,
) -> Vec<(OsString, DiskMetadata)> {
    if let Some(sample) = center {
        if let Ok(layer) = reader.fold_metadata(dir, Layer::add) {
            sample.files.merge(layer.files);
            return layer.children;
        }
        *center = None;
    }
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map_or(true, |t| t.is_dir() || t.is_symlink()))
        .filter_map(|e| Some((e.file_name(), DiskMetadata::from(&e.metadata().ok()?))))
        .collect()
}

pub(super) fn scan(data_dir: &Path, scan: Option<&mut Scan>) -> Vec<CacheCandidate> {
    let root = fs::symlink_metadata(data_dir).ok().filter(|m| m.is_dir());
    let root_fs = root
        .as_ref()
        .and_then(|m| platform::file_disk_info(m).fs_id);
    let mut center = scan.as_ref().and(root).and_then(|_| {
        Some(Center {
            id: platform::file_identity(data_dir)?,
            files: Contents::default(),
            pending: Vec::new(),
        })
    });
    let mut reader = DiskReader::default();
    let mut owners = children(data_dir, &mut reader, &mut center);
    owners.sort_by(|a, b| a.0.to_string_lossy().cmp(&b.0.to_string_lossy()));
    let mut out = Vec::new();
    for (name, meta) in owners {
        if name == crate::NAME {
            if meta.is_dir()
                && let Some(sample) = &mut center
            {
                sample.pending.push(name);
            }
            continue;
        }
        let owner = name.to_string_lossy().into_owned();
        let owner_dir = data_dir.join(name);
        let mut stack = vec![(owner_dir.clone(), meta)];
        while let Some((dir, meta)) = stack.pop() {
            let is_symlink = meta.kind == EntryType::Symlink;
            if !(meta.is_dir() || is_symlink && dir.is_dir()) {
                continue;
            }
            if is_different_fs(root_fs, meta.disk.fs_id) {
                center = None;
            }
            let tagged = has_cachedir_tag(&dir);
            if let Some(sample) = &mut center
                && meta.is_dir()
            {
                if tagged {
                    let rel = dir.strip_prefix(data_dir).expect("center descendant");
                    sample.pending.push(rel.as_os_str().to_owned());
                } else {
                    sample.files.directories += meta.disk.disk_bytes;
                }
            }
            if tagged {
                out.push(CacheCandidate {
                    path: dir,
                    why: CacheWhy::Tag,
                    scope: CacheScope::Center {
                        owner: owner.clone(),
                        owner_dir: owner_dir.clone(),
                    },
                    is_symlink,
                    has_worktree: false,
                    locked: false,
                    protection: None,
                });
            } else if !is_symlink {
                let mut subdirs = children(&dir, &mut reader, &mut center);
                subdirs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                stack.extend(
                    subdirs
                        .into_iter()
                        .rev()
                        .map(|(name, meta)| (dir.join(name), meta)),
                );
            }
        }
    }
    if let Some(scan) = scan {
        scan.center = center;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::{CACHEDIR_TAG_SIGNATURE, scan_center};
    use crate::{Repo, measure, project};
    use aigit_test_kit::TestRepo;

    #[test]
    fn combined_center_matches_separate_totals_and_each_removal() {
        let lab = TestRepo::scratch("aigit-disk", "center-totals");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let data = &repo.data_dir;
        let a = data.join("test/one");
        let b = data.join("other/nested/two");
        for path in [&a, &b, &repo.state_dir] {
            fs::create_dir_all(path.join("child")).unwrap();
            fs::write(path.join("CACHEDIR.TAG"), CACHEDIR_TAG_SIGNATURE).unwrap();
            fs::write(path.join("child/data"), [1; 8192]).unwrap();
        }
        let fixed = data.join("test/kept");
        fs::write(&fixed, [1; 12_288]).unwrap();
        fs::hard_link(&fixed, a.join("also-kept")).unwrap();
        fs::hard_link(&fixed, lab.repo.join("outside")).unwrap();
        fs::hard_link(a.join("child/data"), b.join("shared")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&a, data.join("alias")).unwrap();
            std::os::unix::fs::symlink("gone", data.join("dangling")).unwrap();
        }
        let mut sample = Scan::for_du();
        let found = scan(data, Some(&mut sample));
        assert_eq!(found, scan_center(data));
        assert_eq!(found.iter().filter(|c| !c.is_symlink).count(), 2);
        let paths = || found.iter().map(|c| &c.path);
        for cache in &found {
            measure::measure_accounted(cache.clone(), Some(&mut sample), |_, _| {}).unwrap();
        }
        // 清理器会在发现和统计之间清空上次的回收目录。
        fs::remove_file(repo.state_dir.join("child/data")).unwrap();
        let roots = [&lab.repo];
        let mut merged = sample.finish(&repo, roots.into_iter(), paths()).unwrap();
        let mut separate = project::measure(&repo, roots.into_iter(), paths()).unwrap();
        let center = measure::measure_path_excluding(data, &[]);
        assert_eq!(merged.center_bytes, Some(center.bytes));
        assert_eq!(merged.bytes, separate.bytes);
        for cache in [&b, &a, &a] {
            assert_eq!(merged.exclusive(cache), separate.exclusive(cache));
            merged.removed(cache);
            separate.removed(cache);
            assert_eq!(merged.bytes, separate.bytes);
        }
    }

    #[test]
    fn changed_boundaries_discard_the_center_sample() {
        let lab = TestRepo::scratch("aigit-disk", "center-changed");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let data = &repo.data_dir;
        let cache = data.join("test/cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("CACHEDIR.TAG"), CACHEDIR_TAG_SIGNATURE).unwrap();
        let check = |sample: Scan, roots: &[&std::path::PathBuf]| {
            let paths = [&cache];
            let merged = sample
                .finish(&repo, roots.iter().copied(), paths.into_iter())
                .unwrap();
            let separate =
                project::measure(&repo, roots.iter().copied(), paths.into_iter()).unwrap();
            assert_eq!(merged.center_bytes, None);
            assert_eq!(merged.bytes, separate.bytes);
        };
        let mut sample = Scan::for_du();
        scan(data, Some(&mut sample));
        let nested = data.join("test/worktree");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("extra"), [1; 16_384]).unwrap();
        check(sample, &[&lab.repo, &nested]);
        let mut sample = Scan::for_du();
        scan(data, Some(&mut sample));
        fs::rename(&cache, lab.root.join("old")).unwrap();
        fs::write(&cache, [2; 32_768]).unwrap();
        check(sample, &[&lab.repo]);
        let mut sample = Scan::for_du();
        scan(data, Some(&mut sample));
        fs::rename(data, lab.root.join("old-center")).unwrap();
        fs::create_dir(data).unwrap();
        check(sample, &[&lab.repo]);
    }
}
