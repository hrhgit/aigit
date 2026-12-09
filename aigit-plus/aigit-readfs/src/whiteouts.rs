//! 白名单（whiteout）：上层记下“下层的这个路径已经删了”。和系统无关。
//!
//! 一个路径记在这里，下层在它和它下面的东西就都看不见了；上层在同一个路径上新建的照样
//! 看得见（删掉一个目录再建一个同名的，新目录里看不到下层原来的东西）。只记删除这一种：
//! 新建的落在上层，本来就盖住下层。
//!
//! 存在层目录里的 `whiteouts` 文件，一行一个路径，只往后追加；每次新增先写入并 `sync_data`
//! 落盘再更新内存集合，写失败不产生内存/磁盘分叉。挂上时整理重写并落盘。未以换行结尾的
//! 残缺尾行在读取时丢弃。

use crate::imp;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

pub struct Whiteouts {
    path: PathBuf,
    set: RwLock<BTreeSet<PathBuf>>,
    journal: Mutex<File>,
}

impl Whiteouts {
    /// 只读出记着的路径（已经去掉被盖住的），不动文件：挂着的时候也能看。
    pub fn read(path: &Path) -> std::io::Result<Vec<PathBuf>> {
        let mut set = BTreeSet::new();
        match std::fs::read(path) {
            Ok(bytes) => parse_into(&mut set, &bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(set.into_iter().collect())
    }

    /// 读 `path`（没有就是空的），整理后原子重写并落盘，之后往后追加。
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let set: BTreeSet<PathBuf> = Self::read(path)?.into_iter().collect();
        let journal = rewrite(path, &set)?;
        Ok(Self {
            path: path.to_path_buf(),
            set: RwLock::new(set),
            journal: Mutex::new(journal),
        })
    }

    /// 正好记着 `rel` 这一条（不看上面的目录）。
    pub fn contains(&self, rel: &Path) -> bool {
        let set = self.set.read().unwrap_or_else(|e| e.into_inner());
        set.contains(rel)
    }

    /// 去掉这几条（换下层时用：下层原来没有、新下层有了的路径，旧的白名单不该再盖住它）。
    /// 整理后原子重写并落盘，成功后再改内存；失败时内存不变。
    pub fn remove_many(&self, rels: &[&Path]) -> std::io::Result<()> {
        let mut set = self.set.write().unwrap_or_else(|e| e.into_inner());
        if !rels.iter().any(|rel| set.contains(*rel)) {
            return Ok(());
        }
        let mut next = set.clone();
        for rel in rels {
            next.remove(*rel);
        }
        let mut journal = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        *journal = rewrite(&self.path, &next)?;
        *set = next;
        Ok(())
    }

    /// 事务准备阶段：若 `rels` 中有条目在当前白名单里，写一份整理后的临时文件并 `sync_all`，
    /// 尚未改名生效；供 `swap_lower` 两阶段提交用。
    pub fn prepare_remove_many(
        &self,
        rels: &[&Path],
    ) -> std::io::Result<Option<(PathBuf, BTreeSet<PathBuf>)>> {
        let set = self.set.read().unwrap_or_else(|e| e.into_inner());
        if !rels.iter().any(|rel| set.contains(*rel)) {
            return Ok(None);
        }
        let mut next = set.clone();
        for rel in rels {
            next.remove(*rel);
        }
        let tmp = write_temp(&self.path, &next)?;
        Ok(Some((tmp, next)))
    }

    /// 事务提交阶段：把 [`prepare_remove_many`] 准备好的临时文件改名覆盖并切换内存与日志句柄。
    pub fn commit_prepared(&self, tmp: &Path, next: BTreeSet<PathBuf>) -> std::io::Result<()> {
        let mut set = self.set.write().unwrap_or_else(|e| e.into_inner());
        let mut journal = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        aigit_plugin_kit::fsutil::rename_with_retry(tmp, &self.path)?;
        *journal = OpenOptions::new().append(true).open(&self.path)?;
        *set = next;
        Ok(())
    }

    /// `rel` 或它上面的某个目录记过：下层在 `rel` 的东西看不见。
    pub fn covers(&self, rel: &Path) -> bool {
        let set = self.set.read().unwrap_or_else(|e| e.into_inner());
        if set.is_empty() {
            return false;
        }
        rel.ancestors()
            .filter(|a| !a.as_os_str().is_empty())
            .any(|a| set.contains(a))
    }

    /// 记下 `rel`：先写入并落盘再更新内存集合；写失败时不改内存。
    pub fn add(&self, rel: &Path) -> std::io::Result<()> {
        self.add_many(&[rel])
    }

    /// 批量记下多条路径：只写尚未被覆盖的路径，一次写盘并 `sync_data`，成功后再更新内存。
    pub fn add_many(&self, rels: &[&Path]) -> std::io::Result<()> {
        if rels.is_empty() {
            return Ok(());
        }
        let mut set = self.set.write().unwrap_or_else(|e| e.into_inner());
        let mut fresh: Vec<&Path> = Vec::new();
        for &rel in rels {
            if rel.as_os_str().is_empty() {
                continue;
            }
            let covered = rel
                .ancestors()
                .filter(|a| !a.as_os_str().is_empty())
                .any(|a| set.contains(a));
            if !covered && !fresh.contains(&rel) {
                fresh.push(rel);
            }
        }
        if fresh.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for &rel in &fresh {
            buf.extend(escape(&imp::path_bytes(rel)));
            buf.push(b'\n');
        }
        let mut journal = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let prev_len = journal.metadata()?.len();
        if let Err(e) = journal.write_all(&buf).and_then(|()| journal.sync_data()) {
            let _ = journal.set_len(prev_len);
            return Err(e);
        }
        for rel in fresh {
            add_to(&mut set, rel.to_path_buf());
        }
        Ok(())
    }
}

fn encode_set(set: &BTreeSet<PathBuf>) -> Vec<u8> {
    let mut text = Vec::new();
    for p in set {
        text.extend(escape(&imp::path_bytes(p)));
        text.push(b'\n');
    }
    text
}

fn write_temp(path: &Path, set: &BTreeSet<PathBuf>) -> std::io::Result<PathBuf> {
    let text = encode_set(set);
    let tmp = aigit_plugin_kit::fsutil::temp_path(path);
    let mut f = aigit_plugin_kit::platform::create_private_file(&tmp)?;
    let res = f.write_all(&text).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// 把 `set` 原子写成 `path`（先写临时文件、落盘、改名、落盘目录），返回往后追加用的句柄。
fn rewrite(path: &Path, set: &BTreeSet<PathBuf>) -> std::io::Result<File> {
    let text = encode_set(set);
    aigit_plugin_kit::fsutil::write_private_atomic(path, &text, true, true)?;
    OpenOptions::new().append(true).open(path)
}

fn parse_into(set: &mut BTreeSet<PathBuf>, bytes: &[u8]) {
    // 完整记录必然以 `\n` 结尾；断电截断的残缺尾行丢弃，避免造出不存在的白名单。
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
        return;
    };
    for line in bytes[..end]
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
    {
        add_to(set, imp::path_from_bytes(&unescape(line)));
    }
}

fn add_to(set: &mut BTreeSet<PathBuf>, rel: PathBuf) {
    if rel.ancestors().skip(1).any(|a| set.contains(a)) {
        return;
    }
    let below: Vec<PathBuf> = set
        .range(rel.clone()..)
        .take_while(|p| p.starts_with(&rel))
        .cloned()
        .collect();
    for p in below {
        set.remove(&p);
    }
    set.insert(rel);
}

/// 一行一个路径：`\` 写成 `\\`，换行写成 `\n`。
fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.extend(b"\\\\"),
            b'\n' => out.extend(b"\\n"),
            _ => out.push(b),
        }
    }
    out
}

fn unescape(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut it = line.iter();
    while let Some(&b) = it.next() {
        match (b, it.as_slice().first()) {
            (b'\\', Some(b'n')) => {
                out.push(b'\n');
                it.next();
            }
            (b'\\', Some(b'\\')) => {
                out.push(b'\\');
                it.next();
            }
            _ => out.push(b),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_round_trip() {
        let raw = b"a\\b\nc\\n".to_vec();
        assert_eq!(unescape(&escape(&raw)), raw);
        assert!(!escape(&raw).contains(&b'\n'));
    }

    #[test]
    fn parent_covers_children_and_replaces_them() {
        let mut set = BTreeSet::new();
        add_to(&mut set, "d/a".into());
        add_to(&mut set, "d/b/c".into());
        add_to(&mut set, "dd".into());
        add_to(&mut set, "d".into());
        assert_eq!(set.len(), 2, "{set:?}");
        add_to(&mut set, "d/x".into());
        assert_eq!(set.len(), 2, "{set:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn journal_survives_reload_compacted() {
        let dir = std::env::temp_dir().join(format!("aigit-readfs-wo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("whiteouts");
        let w = Whiteouts::load(&path).unwrap();
        w.add(Path::new("d/a")).unwrap();
        w.add(Path::new("odd\nname")).unwrap();
        w.add(Path::new("d")).unwrap();
        assert!(w.covers(Path::new("d/a/deep")));
        assert!(!w.covers(Path::new("dd")));
        drop(w);
        let w = Whiteouts::load(&path).unwrap();
        assert_eq!(
            Whiteouts::read(&path).unwrap(),
            vec![PathBuf::from("d"), PathBuf::from("odd\nname")]
        );
        assert!(w.covers(Path::new("d")));
        assert_eq!(std::fs::read(&path).unwrap(), b"d\nodd\\nname\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn torn_tail_is_ignored_and_write_error_does_not_mutate_memory() {
        let dir = std::env::temp_dir().join(format!("aigit-readfs-wo-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("whiteouts");
        std::fs::write(&path, b"good.txt\ntorn_without_newline").unwrap();
        assert_eq!(
            Whiteouts::read(&path).unwrap(),
            vec![PathBuf::from("good.txt")]
        );

        // 只读打开 journal 模拟写入失败：内存集合绝不能提前插入。
        let ro = File::open(&path).unwrap();
        let w = Whiteouts {
            path: path.clone(),
            set: RwLock::new(BTreeSet::from([PathBuf::from("good.txt")])),
            journal: Mutex::new(ro),
        };
        assert!(w.add(Path::new("fail.txt")).is_err());
        assert!(!w.covers(Path::new("fail.txt")));
        assert!(w.covers(Path::new("good.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
