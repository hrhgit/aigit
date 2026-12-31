//! 一次运行、同一对象库共用一个 cat-file。只记完整对象号的成功回答。
use super::{command, discover::is_oid, read::IN_PROCESS};
use crate::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

type Slot = Arc<Mutex<Reader>>;
static READERS: LazyLock<Mutex<HashMap<PathBuf, Slot>>> = LazyLock::new(|| {
    crate::platform::at_exit(close);
    Mutex::default()
});
extern "C" fn close() {
    if let Ok(mut slots) = READERS.try_lock() {
        slots.clear()
    }
}
fn reader(dir: &Path) -> Slot {
    let mut slots = READERS.lock().unwrap_or_else(|e| e.into_inner());
    slots.entry(dir.to_owned()).or_default().clone()
}

// 每个对象库只限制批次结束后留下的数据，不限制一次能读多少。
const CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct Reader {
    process: Option<Batch>,
    objects: HashMap<String, Object>,
    retained: usize,
}
#[derive(Default)]
struct Object {
    oid: String,
    kind: String,
    body: Option<Vec<u8>>,
}
impl Object {
    fn bytes(&self) -> usize {
        self.oid.capacity() + self.kind.capacity() + self.body.as_ref().map_or(0, Vec::capacity)
    }
}
struct Batch {
    child: Child,
    output: BufReader<ChildStdout>,
}
impl Drop for Batch {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}
impl Batch {
    fn open(dir: &Path) -> io::Result<Self> {
        let mut child = command(dir)
            .env("GIT_DIR", dir)
            .args(["cat-file", "--batch-command", "--buffer"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, output })
    }
    fn ask(&mut self, names: &[&str], contents: bool) -> io::Result<Vec<Option<Object>>> {
        let op = if contents { "contents" } else { "info" };
        let mut lines = String::new();
        for name in names {
            lines.push_str(op);
            lines.push(' ');
            lines.push_str(name);
            lines.push('\n')
        }
        lines.push_str("flush\n");
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(lines.as_bytes())?;
        names.iter().map(|_| self.read(contents)).collect()
    }
    fn read(&mut self, contents: bool) -> io::Result<Option<Object>> {
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        if line.ends_with(" missing\n") || line.ends_with(" ambiguous\n") {
            return Ok(None);
        }
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "git cat-file 输出不完整");
        let mut fields = line.split_whitespace();
        let oid = fields
            .next()
            .filter(|id| is_oid(id))
            .ok_or_else(invalid)?
            .to_owned();
        let kind = fields.next().ok_or_else(invalid)?.to_owned();
        let size = fields
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(invalid)?;
        let body = if contents {
            let mut bytes = vec![0; size];
            self.output.read_exact(&mut bytes)?;
            let mut end = [0];
            self.output.read_exact(&mut end)?;
            if end != [b'\n'] {
                return Err(invalid());
            }
            Some(bytes)
        } else {
            None
        };
        Ok(Some(Object { oid, kind, body }))
    }
}

pub(super) fn fixed(spec: &str) -> bool {
    let (oid, path) = spec.split_once(':').unwrap_or((spec, ""));
    is_oid(oid)
        && !path.starts_with("./")
        && !path.starts_with("../")
        && !path.contains(['\n', '\0'])
}

impl Reader {
    fn update(&mut self, name: &str, write: impl FnOnce(&mut Object)) {
        let obj = self.objects.entry(name.to_owned()).or_insert_with(|| {
            self.retained += name.len() + size_of::<(String, Object)>();
            Object::default()
        });
        self.retained -= obj.bytes();
        write(obj);
        self.retained += obj.bytes();
    }

    // 整批答案组好后才换表。能装下时保留刚查的这一批，继续复用 cat-file。
    fn finish_batch(&mut self, names: &[impl AsRef<str>]) {
        if self.retained <= CACHE_BYTES {
            return;
        }
        let mut old = std::mem::take(&mut self.objects);
        self.retained = 0;
        for name in names {
            let name = name.as_ref();
            if let Some(object) = old.remove(name) {
                self.update(name, |slot| *slot = object);
                if self.retained > CACHE_BYTES {
                    self.objects = HashMap::new();
                    self.retained = 0;
                    break;
                }
            }
        }
    }

    fn fetch(&mut self, dir: &Path, names: &[&str], contents: bool) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        if self.process.is_none() {
            self.process = Some(Batch::open(dir)?)
        }
        let proc = self.process.as_mut().unwrap();
        let rows = match proc.ask(names, contents) {
            Ok(rows) => rows,
            Err(e) => {
                let _ = proc.child.kill();
                self.process = None;
                return Err(Error::new("git", format!("git cat-file 失败：{e}")));
            }
        };
        for (name, row) in names.iter().zip(rows) {
            if let Some(obj) = row {
                self.update(name, |slot| *slot = obj);
            }
        }
        Ok(())
    }
}

pub(super) fn bodies(dir: &Path, names: &[&str], commits: bool) -> Result<Vec<Option<Vec<u8>>>> {
    let slot = reader(dir);
    let mut r = slot.lock().unwrap_or_else(|e| e.into_inner());
    let mut seen = HashSet::new();
    let need: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| {
            seen.insert(*name)
                && r.objects
                    .get(*name)
                    .is_none_or(|obj| obj.body.is_none() || commits && obj.kind.is_empty())
        })
        .collect();
    if !need.is_empty() {
        if let Some(rows) = IN_PROCESS
            .get()
            .and_then(|lib| (lib.objects)(dir, &need, commits))
        {
            for (name, body) in need.iter().zip(rows) {
                if let Some(bytes) = body {
                    r.update(name, |obj| {
                        obj.body = Some(bytes);
                        if commits {
                            obj.kind = "commit".into();
                        }
                    });
                }
            }
        } else {
            r.fetch(dir, &need, true)?;
        }
    }
    let result = names
        .iter()
        .map(|name| {
            let obj = r.objects.get(*name)?;
            if commits && obj.kind != "commit" {
                return None;
            }
            obj.body.clone()
        })
        .collect();
    r.finish_batch(names);
    Ok(result)
}

pub(super) fn tree(dir: &Path, spec: &str) -> Result<Option<String>> {
    let slot = reader(dir);
    let mut r = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !r.objects.contains_key(spec) {
        if let Some(oid) = IN_PROCESS.get().and_then(|lib| (lib.verify)(dir, spec)) {
            r.update(spec, |obj| {
                obj.oid = oid;
                obj.kind = "tree".into();
            });
        } else {
            r.fetch(dir, &[spec], false)?;
        }
    }
    let result = r.objects.get(spec).map(|obj| obj.oid.clone());
    r.finish_batch(&[spec]);
    Ok(result)
}

pub(super) fn missing_commits(dir: &Path, ids: &[String]) -> Result<Vec<String>> {
    let slot = reader(dir);
    let mut r = slot.lock().unwrap_or_else(|e| e.into_inner());
    let mut seen = HashSet::new();
    let need: Vec<_> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| seen.insert(*id) && !r.objects.contains_key(*id))
        .collect();
    r.fetch(dir, &need, false)?;
    let result = ids
        .iter()
        .filter(|id| r.objects.get(*id).is_none_or(|o| o.kind != "commit"))
        .cloned()
        .collect();
    r.finish_batch(ids);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{Git, cat_file_batch, output};

    #[test]
    fn repeated_object_reads_have_bounded_storage() {
        // 切换进程内 Git 会影响同一个测试程序里的其他用例。
        #[cfg(feature = "git-lib")]
        {
            const CHILD: &str = "AIGIT_KIT_OBJECT_CACHE_CHILD";
            if std::env::var_os(CHILD).is_none() {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "git::objects::tests::repeated_object_reads_have_bounded_storage",
                        "--exact",
                        "--nocapture",
                    ])
                    .env(CHILD, "1")
                    .status()
                    .unwrap();
                assert!(status.success());
            } else {
                crate::git::enable_git_lib();
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let init = output(command(dir.path()).args(["init", "-q"]), None).unwrap();
        assert_eq!(init.code, 0);
        let git = Git::discover(dir.path(), false).unwrap();
        let slot = reader(&git.common_dir);
        let mut peak = 0;
        let mut child = None;
        let mut ids = Vec::new();
        for round in 0..40 {
            let data = vec![round; 512 * 1024];
            let oid = git
                .run_input(&["hash-object", "-w", "--stdin"], Some(&data))
                .unwrap()
                .text();
            let rows = cat_file_batch(dir.path(), &[&oid, &oid]).unwrap();
            assert_eq!(rows[0].as_deref(), Some(data.as_slice()));
            assert_eq!(rows[1], rows[0]);
            let r = slot.lock().unwrap();
            assert_eq!(r.objects[&oid].body, rows[0]);
            ids.push(oid);
            if let Some(process) = &r.process {
                assert_eq!(*child.get_or_insert(process.child.id()), process.child.id());
            }
            let bytes: usize = r
                .objects
                .values()
                .filter_map(|o| o.body.as_ref())
                .map(Vec::len)
                .sum();
            peak = peak.max(bytes);
        }
        eprintln!("peak retained object bytes: {peak}");
        assert!(peak <= CACHE_BYTES);

        // 单次请求超过上限，混合已缓存和已淘汰的对象，也要完整、按序返回。
        let specs: Vec<_> = ids.iter().map(String::as_str).collect();
        let rows = cat_file_batch(dir.path(), &specs).unwrap();
        assert_eq!(rows.len(), ids.len());
        for (round, row) in rows.into_iter().enumerate() {
            assert_eq!(row.unwrap(), vec![round as u8; 512 * 1024]);
        }
        assert!(slot.lock().unwrap().objects.is_empty());
        READERS.lock().unwrap().remove(&git.common_dir);
    }
}
