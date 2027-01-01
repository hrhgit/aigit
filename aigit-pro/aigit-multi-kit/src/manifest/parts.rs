//! 每一块都是固定身份、固定时间的无父提交。只共享 blob，Git 对互不相干的
//! 两次提交仍会整份打包。让两张单子共享块提交，Git 才能从共同祖先处停止。
use super::{Manifest, Repo, Result};
use crate::{Error, err, versions::Offer};
use gix::bstr::ByteSlice;
use gix::{
    ObjectId, Repository,
    objs::{Commit, Kind, Tree, Write as _, tree},
};
use std::collections::{BTreeSet, HashMap};

fn git(error: impl std::fmt::Display) -> Error {
    Error::new("git", format!("现状单对象读写失败：{error}"))
}

fn object_id(hex: &str) -> Result<ObjectId> {
    ObjectId::from_hex(hex.as_bytes()).map_err(git)
}

// Gear 滚动指纹。高位只取决于最近 64 字节，插入或删除后可以重新对齐。
// 4–12 KiB 一块，避免一条消息一个提交，也让一次局部编辑只换少量字节。
const GEAR: [u64; 256] = {
    let mut table = [0; 256];
    let mut value = 1u64;
    let mut i = 0;
    while i < table.len() {
        value = value.wrapping_mul(6364136223846793005).wrapping_add(1);
        table[i] = value;
        i += 1;
    }
    table
};

fn chunks(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let mut hash = 0u64;
        let mut end = data.len().min(12 * 1024);
        for (i, byte) in data[..end].iter().enumerate().skip(4096 - 64) {
            hash = (hash << 1).wrapping_add(GEAR[*byte as usize]);
            if i + 1 >= 4096 && hash >> 52 == 0 {
                end = i + 1;
                break;
            }
        }
        let (chunk, rest) = data.split_at(end);
        data = rest;
        Some(chunk)
    })
}

fn commit(tree: ObjectId, time: i64, message: &str) -> Commit {
    let author = gix::actor::Signature {
        name: "aigit-multi".into(),
        email: "aigit-multi@aigit.local".into(),
        time: gix::date::Time::new(time, 0),
    };
    Commit {
        tree,
        parents: Default::default(),
        author: author.clone(),
        committer: author,
        encoding: None,
        message: message.into(),
        extra_headers: Vec::new(),
    }
}

fn snapshot(
    db: &Repository,
    json: &[u8],
    time: i64,
    parents: BTreeSet<ObjectId>,
) -> Result<String> {
    let file = tree::Entry {
        mode: tree::EntryKind::Blob.into(),
        filename: "manifest.json".into(),
        oid: db.write_blob(json).map_err(git)?.detach(),
    };
    let tree = db
        .write_object(Tree {
            entries: vec![file],
        })
        .map_err(git)?;
    let mut sheet = commit(tree.detach(), time, "aigit-multi manifest\n");
    sheet.parents = parents.into_iter().collect();
    Ok(db.write_object(sheet).map_err(git)?.to_string())
}

// 每块只增加一个对象。块共用空树，任意字节编码为单行提交头，日志中只显示固定标题。
fn split(db: &Repository, data: &[u8], parents: &mut BTreeSet<ObjectId>) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    let tree = db.write_object(Tree::empty()).map_err(git)?.detach();
    for bytes in chunks(data) {
        let mut part = commit(tree, 0, "aigit-multi part\n");
        // 只转义提交头的分隔字节和 % 自身，JSON 等文本仍能直接被 Git 压缩。
        let value = bytes
            .replace(b"%", b"%25")
            .replace(b"\0", b"%00")
            .replace(b"\r", b"%0D")
            .replace(b"\n", b"%0A");
        part.extra_headers.push(("aigit-part".into(), value.into()));
        let id = db.write_object(part).map_err(git)?.detach();
        parents.insert(id);
        parts.push(id.to_string());
    }
    Ok(parts)
}

fn reuse(parts: &[String], parents: &mut BTreeSet<ObjectId>) -> Result<Vec<String>> {
    for id in parts {
        parents.insert(object_id(id)?);
    }
    Ok(parts.to_vec())
}

/// 只重切内容变化的事实。旧单只提供块号，不把旧单提交接到新单上。
pub fn write_active_commit(
    repo: &Repo,
    manifest: &Manifest,
    previous: Option<&Manifest>,
) -> Result<String> {
    let db = gix::open(&repo.common_dir).map_err(git)?;
    let mut parents = BTreeSet::new();
    let mut header = manifest.clone();
    header.parts = Default::default();
    for (name, oid) in &manifest.facts {
        let parts = if let Some(old) = previous.filter(|old| old.facts.get(name) == Some(oid)) {
            reuse(&old.parts.fact_parts[name], &mut parents)?
        } else {
            let blob = db.find_blob(object_id(oid)?).map_err(git)?;
            split(&db, &blob.data, &mut parents)?
        };
        header.parts.fact_parts.insert(name.clone(), parts);
    }
    let versions = Offer {
        changes: std::mem::take(&mut header.changes),
        landed: std::mem::take(&mut header.landed),
        pins: header.pins.take().map(|pins| *pins).unwrap_or_default(),
    };
    if let Some(old) = previous.filter(|m| m.same_versions(manifest)) {
        header.parts.versions = reuse(&old.parts.versions, &mut parents)?;
    } else if !versions.changes.is_empty()
        || !versions.landed.is_empty()
        || !versions.pins.is_empty()
    {
        header.parts.versions = split(&db, &serde_json::to_vec(&versions)?, &mut parents)?;
    }
    let mut json = serde_json::to_value(header)?;
    let fields = json
        .as_object_mut()
        .expect("Manifest serializes as an object");
    fields.remove("changes");
    fields.remove("landed");
    snapshot(&db, &serde_json::to_vec(&json)?, manifest.written, parents)
}

pub fn write_forgotten_commit(repo: &Repo, manifest: &super::ForgottenManifest) -> Result<String> {
    let db = gix::open(&repo.common_dir).map_err(git)?;
    snapshot(
        &db,
        &serde_json::to_vec(manifest)?,
        manifest.written,
        BTreeSet::new(),
    )
}

#[cfg(test)]
pub(crate) fn decode_part_into(bytes: &[u8], data: &mut Vec<u8>) -> Result<()> {
    append(bytes, data)
}

fn append(bytes: &[u8], data: &mut Vec<u8>) -> Result<()> {
    let payload = bytes
        .split(|b| *b == b'\n')
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix(b"aigit-part "))
        .ok_or_else(|| Error::new("manifest", "现状单分块缺少 aigit-part"))?;
    let mut rest = payload;
    while let Some(i) = rest.find_byte(b'%') {
        let escaped = &rest[i..];
        let byte = match escaped.get(..3) {
            Some(b"%0A") => b'\n',
            Some(b"%0D") => b'\r',
            Some(b"%00") => b'\0',
            Some(b"%25") => b'%',
            _ => {
                data.extend_from_slice(&rest[..=i]);
                rest = &rest[i + 1..];
                continue;
            }
        };
        data.extend_from_slice(&rest[..i]);
        data.push(byte);
        rest = &escaped[3..];
    }
    data.extend_from_slice(rest);
    Ok(())
}

pub fn read_parts_with(command: std::process::Command, parts: &[String]) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut specs = Vec::new();
    for part in parts {
        object_id(part)?;
        specs.push(part.as_str());
    }
    for raw in aigit_plugin_kit::git::cat_file_batch_cmd(command, &specs)? {
        append(
            &raw.ok_or_else(|| Error::new("manifest", "缺少现状单分块"))?,
            &mut data,
        )?;
    }
    Ok(data)
}

struct SharedPart {
    remaining: usize,
    decoded: Option<Result<Vec<u8>>>,
}

pub(super) struct PartReader<'repo> {
    repo: &'repo Repo,
    db: Option<Result<Repository>>,
    shared: HashMap<ObjectId, SharedPart>,
}

impl<'repo> PartReader<'repo> {
    pub(super) fn new<'plan>(
        repo: &'repo Repo,
        lists: impl IntoIterator<Item = &'plan [String]>,
    ) -> Self {
        let mut reader = Self {
            repo,
            db: None,
            shared: HashMap::new(),
        };
        reader.plan(lists);
        reader
    }

    fn plan<'plan>(&mut self, lists: impl IntoIterator<Item = &'plan [String]>) {
        for id in lists
            .into_iter()
            .flatten()
            .filter_map(|id| object_id(id).ok())
        {
            self.shared
                .entry(id)
                .or_insert(SharedPart {
                    remaining: 0,
                    decoded: None,
                })
                .remaining += 1;
        }
        self.shared.retain(|_, part| part.remaining > 1);
    }

    fn db(&mut self) -> Result<&Repository> {
        self.db
            .get_or_insert_with(|| gix::open(&self.repo.common_dir).map_err(git))
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(super) fn join(&mut self, parts: &[String]) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.db()?;
        let db = self
            .db
            .as_ref()
            .expect("opened object database")
            .as_ref()
            .map_err(Clone::clone)?;
        for id in parts {
            let id = object_id(id)?;
            if let Some(part) = self.shared.get_mut(&id) {
                let decoded = part.decoded.get_or_insert_with(|| {
                    let mut bytes = Vec::new();
                    read_chunk(db, id, &mut bytes)?;
                    Ok(bytes)
                });
                let result = decoded
                    .as_ref()
                    .map(|bytes| data.extend_from_slice(bytes))
                    .map_err(Clone::clone);
                part.remaining -= 1;
                if part.remaining == 0 {
                    self.shared.remove(&id);
                }
                result?;
            } else {
                read_chunk(db, id, &mut data)?;
            }
        }
        Ok(data)
    }
}

fn read_chunk(db: &Repository, id: ObjectId, data: &mut Vec<u8>) -> Result<()> {
    let part = db.find_commit(id).map_err(git)?;
    append(&part.data, data)
}

pub(super) fn read_versions(repo: &Repo, parts: &[String]) -> Result<Vec<u8>> {
    PartReader::new(repo, [parts]).join(parts)
}

/// 一次验收、接收或查询共用对象库。只缓存会重复用到的块，用完释放。
pub struct FactReader<'repo> {
    parts: PartReader<'repo>,
    present: HashMap<ObjectId, bool>,
}

impl<'repo> FactReader<'repo> {
    pub fn for_read<'plan>(
        repo: &'repo Repo,
        facts: impl IntoIterator<Item = (&'plan Manifest, &'plan str)>,
    ) -> Self {
        Self {
            parts: PartReader::new(
                repo,
                facts.into_iter().filter_map(|(record, name)| {
                    record.parts.fact_parts.get(name).map(Vec::as_slice)
                }),
            ),
            present: HashMap::new(),
        }
    }

    pub fn for_restore<'plan>(
        repo: &'repo Repo,
        facts: impl IntoIterator<Item = (&'plan Manifest, &'plan str)>,
    ) -> Self {
        let mut reader = Self::for_read(repo, []);
        let mut missing = Vec::new();
        for (record, name) in facts {
            if let Some(oid) = record.facts.get(name)
                && let Ok(oid) = object_id(oid)
                && matches!(reader.has_blob(oid), Ok(false))
                && let Some(parts) = record.parts.fact_parts.get(name)
            {
                missing.push(parts.as_slice());
            }
        }
        reader.parts.plan(missing);
        reader
    }

    fn has_blob(&mut self, oid: ObjectId) -> Result<bool> {
        let db = self.parts.db()?;
        Ok(*self
            .present
            .entry(oid)
            .or_insert_with(|| db.has_object(oid)))
    }

    pub fn for_manifests<'plan>(
        repo: &'repo Repo,
        records: impl IntoIterator<Item = &'plan Manifest>,
    ) -> Self {
        Self::for_restore(repo, records.into_iter().flat_map(Manifest::fact_entries))
    }

    /// 从原始块读并核对；即使同号整份对象已存在，也验证这份块清单。
    pub fn read(&mut self, record: &Manifest, name: &str) -> Result<Vec<u8>> {
        self.checked_bytes(record, name).map(|(bytes, _)| bytes)
    }

    fn checked_bytes(&mut self, record: &Manifest, name: &str) -> Result<(Vec<u8>, ObjectId)> {
        let bytes = self.parts.join(record.part_ids(name)?)?;
        let oid = gix::objs::compute_hash(self.parts.db()?.object_hash(), Kind::Blob, &bytes)
            .map_err(git)?;
        if record.facts.get(name).map(String::as_str) != Some(oid.to_string().as_str()) {
            return err("manifest", format!("事实 {name} 的内容与对象号不一致"));
        }
        Ok((bytes, oid))
    }

    /// 本机插件仍按完整对象号读。只写缺失的对象，并且在核对通过后才写入。
    pub fn restore(&mut self, record: &Manifest, name: &str) -> Result<()> {
        let oid = record
            .facts
            .get(name)
            .ok_or_else(|| Error::new("manifest", format!("缺少事实 {name} 的对象号")))?;
        let oid = object_id(oid)?;
        if !self.has_blob(oid)? {
            let (bytes, oid) = self.checked_bytes(record, name)?;
            self.parts
                .db()?
                .write_buf_with_known_id(Kind::Blob, &bytes, oid)
                .map_err(git)?;
            self.present.insert(oid, true);
        }
        Ok(())
    }

    pub fn restore_all(&mut self, record: &Manifest) -> Result<()> {
        for name in record.facts.keys() {
            self.restore(record, name)?;
        }
        Ok(())
    }
}

impl Manifest {
    pub fn fact_entries(&self) -> impl Iterator<Item = (&Self, &str)> {
        self.facts.keys().map(move |name| (self, name.as_str()))
    }

    pub fn read_fact(&self, repo: &Repo, name: &str) -> Result<Vec<u8>> {
        FactReader::for_read(repo, [(self, name)]).read(self, name)
    }

    fn part_ids(&self, name: &str) -> Result<&[String]> {
        self.parts
            .fact_parts
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::new("manifest", format!("缺少事实 {name} 的分块")))
    }

    /// 本机插件仍按完整对象号读。整份对象是缓存，Git 清扫后可从当前单子重建。
    pub fn restore_facts(&self, repo: &Repo) -> Result<()> {
        FactReader::for_manifests(repo, [self]).restore_all(self)
    }
}
