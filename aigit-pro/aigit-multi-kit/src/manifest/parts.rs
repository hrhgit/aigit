//! 每一块都是固定身份、固定时间的无父提交。只共享 blob，Git 对互不相干的
//! 两次提交仍会整份打包。让两张单子共享块提交，Git 才能从共同祖先处停止。
use super::{Manifest, Repo, Result};
use crate::{Error, err, versions::Offer};
use gix::bstr::ByteSlice;
use gix::{
    ObjectId, Repository,
    objs::{Commit, Tree, tree},
};
use std::collections::BTreeSet;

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
    // 最后还原 %，以免把原文中的 %00 等再次解码。
    let bytes = payload
        .replace(b"%0A", b"\n")
        .replace(b"%0D", b"\r")
        .replace(b"%00", b"\0")
        .replace(b"%25", b"%");
    data.extend_from_slice(&bytes);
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

fn join(db: &Repository, parts: &[String]) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    for part in parts {
        append(
            &db.find_commit(object_id(part)?).map_err(git)?.data,
            &mut data,
        )?;
    }
    Ok(data)
}

pub(super) fn read_versions(repo: &Repo, parts: &[String]) -> Result<Vec<u8>> {
    let db = gix::open(&repo.common_dir).map_err(git)?;
    join(&db, parts)
}

impl Manifest {
    /// 只读站点直接取字节。组装结果必须与提供方原始 Git 对象号一致。
    pub fn read_fact(&self, repo: &Repo, name: &str) -> Result<Vec<u8>> {
        let db = gix::open(&repo.common_dir).map_err(git)?;
        let bytes = join(&db, self.part_ids(name)?)?;
        let oid = gix::objs::compute_hash(db.object_hash(), gix::objs::Kind::Blob, &bytes)
            .map_err(git)?;
        self.verify(name, &oid.to_string())?;
        Ok(bytes)
    }

    fn part_ids(&self, name: &str) -> Result<&[String]> {
        self.parts
            .fact_parts
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::new("manifest", format!("缺少事实 {name} 的分块")))
    }

    fn verify(&self, name: &str, oid: &str) -> Result<()> {
        if self.facts.get(name).map(String::as_str) != Some(oid) {
            return err("manifest", format!("事实 {name} 的内容与对象号不一致"));
        }
        Ok(())
    }

    /// 本机插件仍按完整对象号读。整份对象是缓存，Git 清扫后可从当前单子重建。
    pub fn restore_facts(&self, repo: &Repo) -> Result<()> {
        if self.facts.is_empty() {
            return Ok(());
        }
        let db = gix::open(&repo.common_dir).map_err(git)?;
        for (name, oid) in &self.facts {
            if !db.has_object(object_id(oid)?) {
                // 整份事实由 Git 一批解包、一次压缩并给出对象号，避免重复计算。
                let bytes = read_parts_with(repo.command(), self.part_ids(name)?)?;
                let actual = repo
                    .run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?
                    .checked(|| format!("还原事实 {name}"))?
                    .text();
                self.verify(name, &actual)?;
            }
        }
        Ok(())
    }
}
