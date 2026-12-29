//! 可重复合并的 JSON 事实。插件分别决定格式、校验和合并规则，状态文件和锁按名字分开。
//!
//! 适用于合并和本机更新只会增加记录、或用更新的记录取代旧记录的事实。
//! 已合并过的对象再次到来时，可以只核对它还在。按来源撤销记录的事实不能用这个规则。

use crate::{Error, Result, err, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, path::Path};

pub struct FactStore<S> {
    pub name: &'static str,
    pub decode: fn(&[u8]) -> Result<S>,
    pub validate: fn(&S) -> std::result::Result<(), String>,
    pub merge: fn(&mut S, S) -> std::result::Result<(), String>,
}

/// 只在状态和引用都写好后才更新。丢了、坏了、状态文件被还原时，重新合并本轮所有来源。
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Received {
    digest: String,
    published: String,
    sources: BTreeSet<String>,
}

impl Received {
    fn load(path: &Path, state: Option<&[u8]>) -> Option<Self> {
        let cache: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (sha256_hex(state?) == cache.digest).then_some(cache)
    }
}

impl<S: Serialize + Default> FactStore<S> {
    fn load(&self, git: &Git) -> Result<(S, Option<Vec<u8>>)> {
        let path = git.data_dir.join(self.name).join("state.json");
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((S::default(), None));
            }
            Err(error) => return Err(error.into()),
        };
        let state = (self.decode)(&bytes)?;
        (self.validate)(&state).map_err(|message| Error::new("format", message))?;
        Ok((state, Some(bytes)))
    }

    pub fn read(&self, git: &Git) -> Result<S> {
        Ok(self.load(git)?.0)
    }

    pub fn update<T>(&self, git: &Git, change: impl FnOnce(&mut S) -> Result<T>) -> Result<T> {
        Ok(self.apply(git, None, change)?.1)
    }

    pub fn receive(&self, git: &Git, sources: BTreeSet<String>) -> Result<S> {
        Ok(self.apply(git, Some(sources), |_| Ok(()))?.0)
    }

    fn apply<T>(
        &self,
        git: &Git,
        incoming: Option<BTreeSet<String>>,
        change: impl FnOnce(&mut S) -> Result<T>,
    ) -> Result<(S, T)> {
        let lock =
            fsutil::common_file_lock_path(&git.common_dir, &format!("aigit-{}-state", self.name))?;
        let _lock = fsutil::lock_exclusive_checked(&lock)?;
        let dir = git.data_dir.join(self.name);
        let reference = format!("refs/aigit/facts/{}", self.name);
        let cache_path = dir.join("received-cache.json");
        let (mut state, previous) = self.load(git)?;
        let cached = Received::load(&cache_path, previous.as_deref());
        let mut published = None;
        let mut merged = false;
        if let Some(sources) = &incoming {
            published = read_sources(git, &reference, sources, cached.as_ref(), |blob| {
                let other = (self.decode)(blob)?;
                (self.merge)(&mut state, other).map_err(|message| Error::new("format", message))?;
                merged = true;
                Ok(())
            })?;
        }
        let result = change(&mut state)?;
        // 纯接收且来源已合并过时，直接沿用本机字节，无需再次编码。
        let encoded = if incoming.is_some() && !merged && cached.is_some() {
            None
        } else {
            Some(serde_json::to_vec(&state)?)
        };
        let bytes = encoded
            .as_deref()
            .or(previous.as_deref())
            .expect("existing or encoded state");
        let changed = previous.as_deref() != Some(bytes);
        if changed {
            fsutil::write_atomic(&dir.join("state.json"), bytes, false, false)?;
            published = None;
        } else if incoming.is_none()
            && let Some(cache) = &cached
        {
            // 本机刷新内容没变也要补发中断的引用更新。
            published = read_sources(git, &reference, &BTreeSet::new(), Some(cache), |_| Ok(()))?;
        }
        let oid = match published {
            Some(oid) => oid,
            None => publish(git, &reference, bytes)?,
        };
        let received = Received {
            digest: cached
                .as_ref()
                .filter(|_| !changed)
                .map_or_else(|| sha256_hex(bytes), |cache| cache.digest.clone()),
            published: oid,
            sources: incoming.unwrap_or_else(|| {
                cached
                    .as_ref()
                    .map(|cache| cache.sources.clone())
                    .unwrap_or_default()
            }),
        };
        if Some(&received) != cached.as_ref() {
            let _ =
                fsutil::write_atomic(&cache_path, &serde_json::to_vec(&received)?, false, false);
        }
        Ok((state, result))
    }
}

fn publish(git: &Git, reference: &str, bytes: &[u8]) -> Result<String> {
    let oid = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(bytes))?
        .checked(|| "写入共享事实".into())?
        .text();
    if !valid_oid(&oid) {
        return err("git", "Git 没有返回共享事实对象号");
    }
    git.update_ref(reference, &oid)?;
    Ok(oid)
}

pub fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 一次 git 同时核对本机发布、已合并的对象和需要读取的对象。只为新对象传回正文。
fn read_sources(
    git: &Git,
    reference: &str,
    sources: &BTreeSet<String>,
    cached: Option<&Received>,
    mut merge: impl FnMut(&[u8]) -> Result<()>,
) -> Result<Option<String>> {
    let mut input = String::new();
    if cached.is_some() {
        input.push_str(&format!("info {reference}\n"));
    }
    let known = |oid: &String| cached.is_some_and(|cache| cache.sources.contains(oid));
    for oid in sources {
        if !valid_oid(oid) {
            return err("protocol", "共享数据引用不是有效的 Git 对象号");
        }
        let op = if known(oid) { "info" } else { "contents" };
        input.push_str(&format!("{op} {oid}\n"));
    }
    if input.is_empty() {
        return Ok(None);
    }
    let output = git
        .run_input(&["cat-file", "--batch-command"], Some(input.as_bytes()))?
        .checked(|| "批量读取共享事实".into())?;
    let mut bytes = output.stdout.as_slice();
    let mut published = None;
    if let Some(cache) = cached {
        let header = read_header(&mut bytes)?;
        if header.starts_with(&format!("{} blob ", cache.published)) {
            published = Some(cache.published.clone());
        }
    }
    for oid in sources {
        if let Some(blob) = read_blob(&mut bytes, oid, known(oid))? {
            merge(blob)?;
        }
    }
    if !bytes.is_empty() {
        return err("protocol", "Git 批量事实响应有多余内容");
    }
    Ok(published)
}

fn read_header<'a>(bytes: &mut &'a [u8]) -> Result<&'a str> {
    let end = bytes
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| Error::new("protocol", "Git 批量事实响应缺少对象头"))?;
    let (header, rest) = bytes.split_at(end);
    *bytes = &rest[1..];
    std::str::from_utf8(header).map_err(|error| Error::new("protocol", error.to_string()))
}

fn read_blob<'a>(bytes: &mut &'a [u8], expected: &str, known: bool) -> Result<Option<&'a [u8]>> {
    let header = read_header(bytes)?;
    let mut fields = header.split_ascii_whitespace();
    if fields.next() != Some(expected) || fields.next() != Some("blob") {
        return err("protocol", "Git 批量事实响应与来源对象不匹配");
    }
    let size = fields
        .next()
        .and_then(|size| size.parse::<usize>().ok())
        .ok_or_else(|| Error::new("protocol", "Git 批量事实响应缺少长度"))?;
    if fields.next().is_some() {
        return err("protocol", "Git 批量事实响应与来源对象不匹配");
    }
    if known {
        return Ok(None);
    }
    if bytes.get(size) != Some(&b'\n') {
        return err("protocol", "Git 批量事实响应内容不完整");
    }
    let (blob, rest) = bytes.split_at(size);
    *bytes = &rest[1..];
    Ok(Some(blob))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_update_keeps_receipts_and_only_changed_objects_merge_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static MERGED: AtomicUsize = AtomicUsize::new(0);
        let repo = tempfile::tempdir().unwrap();
        let init = crate::git::output(crate::git::command(repo.path()).args(["init", "-q"]), None)
            .unwrap();
        assert_eq!(init.code, 0, "{}", init.stderr);
        let git = Git::discover(repo.path(), false).unwrap();
        let store = FactStore::<BTreeSet<u32>> {
            name: "test-merge",
            decode: |blob| Ok(serde_json::from_slice(blob)?),
            validate: |_| Ok(()),
            merge: |state, delta| {
                MERGED.fetch_add(1, Ordering::Relaxed);
                state.extend(delta);
                Ok(())
            },
        };
        let blob = |bytes: &[u8]| {
            git.run_input(&["hash-object", "-w", "--stdin"], Some(bytes))
                .unwrap()
                .text()
        };
        let a = blob(b"[1]");
        let b = blob(b"[2]");
        let both = BTreeSet::from([a.clone(), b]);
        store.receive(&git, both.clone()).unwrap();
        assert_eq!(MERGED.load(Ordering::Relaxed), 2);
        store.update(&git, |state| Ok(state.insert(3))).unwrap();
        store.receive(&git, both).unwrap();
        assert_eq!(MERGED.load(Ordering::Relaxed), 2);
        let changed = BTreeSet::from([a, blob(b"[2,4]")]);
        let state = store.receive(&git, changed.clone()).unwrap();
        assert_eq!(state, BTreeSet::from([1, 2, 3, 4]));
        assert_eq!(MERGED.load(Ordering::Relaxed), 3);

        fs::write(
            git.data_dir.join("test-merge/received-cache.json"),
            b"broken",
        )
        .unwrap();
        assert_eq!(store.receive(&git, changed).unwrap(), state);
        assert_eq!(MERGED.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn batch_reader_uses_object_lengths_instead_of_line_splitting() {
        let first = "a".repeat(40);
        let second = "b".repeat(40);
        let raw = format!("{first} blob 5\nhe\nlo\n{second} blob 0\n\n");
        let mut bytes = raw.as_bytes();
        assert_eq!(
            read_blob(&mut bytes, &first, false).unwrap(),
            Some(&b"he\nlo"[..])
        );
        assert_eq!(
            read_blob(&mut bytes, &second, false).unwrap(),
            Some(&b""[..])
        );
        assert!(bytes.is_empty());
    }

    #[test]
    fn batch_reader_rejects_a_response_for_another_object() {
        let raw = format!("{} blob 5\nhello\n", "b".repeat(40));
        assert!(read_blob(&mut raw.as_bytes(), &"a".repeat(40), false).is_err());
    }
}
