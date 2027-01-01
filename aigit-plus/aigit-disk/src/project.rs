//! 整仓预算按登记的工作目录和 Git 公共目录核算。缓存只是其中允许回收的一部分。
use crate::{Repo, Result, format_bytes};
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub(crate) struct Usage {
    pub bytes: u64,
    caches: HashMap<PathBuf, u64>,
    shared: Vec<(u64, HashSet<PathBuf>)>,
}

impl Usage {
    // 跨块硬链接只有最后一份从项目中消失时才能扣减。
    pub fn removed(&mut self, path: &Path) {
        let mut freed = self.caches.remove(path).unwrap_or_default();
        for (bytes, owners) in &mut self.shared {
            if owners.remove(path) && owners.is_empty() {
                freed += *bytes;
            }
        }
        self.bytes = self.bytes.saturating_sub(freed);
    }
}

pub(crate) fn measure<'a>(
    repo: &'a Repo,
    worktrees: impl Iterator<Item = &'a PathBuf>,
    caches: impl Iterator<Item = &'a PathBuf>,
) -> Result<Usage> {
    let mut roots = HashSet::new();
    for root in worktrees.chain(std::iter::once(&repo.common_dir)) {
        if fs::symlink_metadata(root)?.is_dir() {
            roots.insert(fs::canonicalize(root)?);
        }
    }
    let caches: HashMap<_, _> = caches
        .map(|path| (crate::prune_guard::lexical_with_canon_parent(path), path))
        .collect();
    let mut usage = Usage::default();
    for path in caches.values() {
        usage.caches.insert(path.to_path_buf(), 0);
    }
    let mut links = HashMap::new();
    // 嵌套的工作目录和 .git 从各自根部开始，父目录遇到它们就跳过。
    for root in &roots {
        let info = platform::file_disk_info(&fs::symlink_metadata(root)?);
        usage.bytes += info.disk_bytes;
        let mut stack = vec![(root.clone(), None)];
        while let Some((dir, owner)) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                other => other?,
            };
            for entry in entries {
                let entry = entry?;
                let meta = match entry.metadata() {
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    other => other?,
                };
                let file = platform::file_disk_info(&meta);
                let mut block = owner;
                if meta.is_dir() {
                    let path = entry.path();
                    if roots.contains(&path)
                        || crate::measure::is_different_fs(info.fs_id, file.fs_id)
                    {
                        continue;
                    }
                    block = caches.get(path.as_path()).copied().or(owner);
                    stack.push((path, block));
                } else if let Some((dev, ino, count)) = file.hardlink
                    && count > 1
                {
                    let (_, owners) = links
                        .entry((dev, ino))
                        .or_insert_with(|| (file.disk_bytes, HashSet::new()));
                    owners.insert(block);
                    continue;
                }
                usage.bytes += file.disk_bytes;
                if let Some(path) = block {
                    *usage.caches.get_mut(path).expect("registered cache") += file.disk_bytes;
                }
            }
        }
    }
    for (bytes, owners) in links.into_values() {
        usage.bytes += bytes;
        if !owners.contains(&None) {
            usage
                .shared
                .push((bytes, owners.into_iter().flatten().cloned().collect()));
        }
    }
    Ok(usage)
}

pub(crate) fn report(bytes: Option<u64>, limit: Option<u64>) -> Value {
    if bytes.is_none() && limit.is_none() {
        return Value::Null;
    }
    json!({
        "bytes": bytes, "limit": limit,
        "over": bytes.zip(limit).map(|(used, max)| used.saturating_sub(max)),
        "remaining": bytes.zip(limit).map(|(used, max)| max.saturating_sub(used)),
    })
}

pub(crate) fn render(project: &Value) -> Option<String> {
    if project.is_null() {
        return None;
    }
    let used = project["bytes"]
        .as_u64()
        .map(format_bytes)
        .unwrap_or_else(|| "尚未统计".into());
    let mut line = format!("项目合计 {used}");
    if let Some(limit) = project["limit"].as_u64() {
        line.push_str(&format!("，上限 {}", format_bytes(limit)));
    }
    if let Some(over) = project["over"].as_u64().filter(|v| *v > 0) {
        line.push_str(&format!("，超出 {}", format_bytes(over)));
    } else if let Some(remaining) = project["remaining"].as_u64() {
        line.push_str(&format!("，额度还剩 {}", format_bytes(remaining)));
    }
    Some(line)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use aigit_test_kit::TestRepo;

    #[test]
    fn nested_roots_shared_files_and_external_links() {
        let lab = TestRepo::scratch("aigit-disk", "project-links");
        fs::create_dir_all(&lab.repo).unwrap();
        lab.git(&lab.repo, &["init", "-q"]);
        let repo = Repo::discover(&lab.repo).unwrap();
        let nested = lab.repo.join("nested");
        let first = lab.repo.join("target");
        let second = nested.join("target");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let outside = lab.root.join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, nested.join("link")).unwrap();
        let count = |roots: Vec<&PathBuf>| {
            measure(&repo, roots.into_iter(), [&first, &second].into_iter()).unwrap()
        };
        let before = count(vec![&lab.repo]).bytes;
        fs::write(outside.join("external"), vec![1; 1024 * 1024]).unwrap();
        assert_eq!(count(vec![&lab.repo, &nested]).bytes, before);
        fs::write(first.join("a"), vec![2; 1024 * 1024]).unwrap();
        fs::hard_link(first.join("a"), second.join("b")).unwrap();
        let mut usage = count(vec![&lab.repo, &nested]);
        let size = platform::file_disk_info(&fs::metadata(first.join("a")).unwrap()).disk_bytes;
        assert_eq!(usage.bytes, count(vec![&lab.repo]).bytes);
        assert!(usage.bytes >= before + size && usage.bytes < before + size * 2);
        usage.removed(&first);
        assert!(usage.bytes >= size);
        usage.removed(&second);
        assert!(usage.bytes < size);
    }
}
