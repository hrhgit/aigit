//! 白名单（whiteout）：上层记下“下层的这个路径已经删了”。和系统无关。
//!
//! 一个路径记在这里，下层在它和它下面的东西就都看不见了；上层在同一个路径上新建的照样
//! 看得见（删掉一个目录再建一个同名的，新目录里看不到下层原来的东西）。只记删除这一种：
//! 新建的落在上层，本来就盖住下层。
//!
//! 存在层目录里的 `whiteouts` 文件，一行一个路径，只往后追加；挂上时读一遍、去掉被上面的
//! 目录盖住的，重写一份。和 git 一样不等每次落盘：断电可能丢最后几条，丢了的那几个删掉的
//! 文件会重新露出来（下层的样子），不会变成别的内容。

use crate::imp;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Whiteouts {
    set: Mutex<BTreeSet<PathBuf>>,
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

    /// 读 `path`（没有就是空的），整理后重写，之后往后追加。
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let set: BTreeSet<PathBuf> = Self::read(path)?.into_iter().collect();
        let mut text = Vec::new();
        for p in &set {
            text.extend(escape(&imp::path_bytes(p)));
            text.push(b'\n');
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &text)?;
        std::fs::rename(&tmp, path)?;
        let journal = OpenOptions::new().append(true).open(path)?;
        Ok(Self {
            set: Mutex::new(set),
            journal: Mutex::new(journal),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<PathBuf>> {
        self.set.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `rel` 或它上面的某个目录记过：下层在 `rel` 的东西看不见。
    pub fn covers(&self, rel: &Path) -> bool {
        let set = self.lock();
        if set.is_empty() {
            return false;
        }
        rel.ancestors()
            .filter(|a| !a.as_os_str().is_empty())
            .any(|a| set.contains(a))
    }

    /// 记下 `rel`：它下面原来记的都被它盖住，一起去掉。
    pub fn add(&self, rel: &Path) -> std::io::Result<()> {
        let mut set = self.lock();
        add_to(&mut set, rel.to_path_buf());
        let mut line = escape(&imp::path_bytes(rel));
        line.push(b'\n');
        // 拿着 `set` 的锁写，文件里的先后和内存里一样。
        let mut journal = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        journal.write_all(&line)
    }
}

fn parse_into(set: &mut BTreeSet<PathBuf>, bytes: &[u8]) {
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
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
}
