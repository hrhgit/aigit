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

#[derive(Default)]
struct Reader {
    process: Option<Batch>,
    objects: HashMap<String, Object>,
}
#[derive(Default)]
struct Object {
    oid: String,
    kind: String,
    body: Option<Vec<u8>>,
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
                self.objects.insert((*name).to_owned(), obj);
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
                    let obj = r.objects.entry((*name).to_owned()).or_default();
                    obj.body = Some(bytes);
                    if commits {
                        obj.kind = "commit".into();
                    }
                }
            }
        } else {
            r.fetch(dir, &need, true)?;
        }
    }
    Ok(names
        .iter()
        .map(|name| {
            let obj = r.objects.get(*name)?;
            if commits && obj.kind != "commit" {
                return None;
            }
            obj.body.clone()
        })
        .collect())
}

pub(super) fn tree(dir: &Path, spec: &str) -> Result<Option<String>> {
    let slot = reader(dir);
    let mut r = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !r.objects.contains_key(spec) {
        if let Some(oid) = IN_PROCESS.get().and_then(|lib| (lib.verify)(dir, spec)) {
            r.objects.insert(
                spec.into(),
                Object {
                    oid,
                    kind: "tree".into(),
                    body: None,
                },
            );
        } else {
            r.fetch(dir, &[spec], false)?;
        }
    }
    Ok(r.objects.get(spec).map(|obj| obj.oid.clone()))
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
    Ok(ids
        .iter()
        .filter(|id| r.objects.get(*id).is_none_or(|o| o.kind != "commit"))
        .cloned()
        .collect())
}
