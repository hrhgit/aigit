//! 用 Git 库回答可以明确对应到 Git 命令的只读查询。
use super::open;
use gix::{Object, ObjectId, bstr::ByteSlice, objs::Kind};
use std::{collections::BTreeMap, path::Path};

pub(in crate::git) fn verify(dir: &Path, spec: &str) -> Option<String> {
    let repo = open(dir)?;
    resolve(&repo, spec).map(|id| id.to_string())
}

pub(super) fn resolve(repo: &gix::Repository, spec: &str) -> Option<ObjectId> {
    let (name, kind) = if let Some(name) = spec.strip_suffix("^{commit}") {
        (name, Some(Kind::Commit))
    } else if let Some(name) = spec.strip_suffix("^{tree}") {
        (name, Some(Kind::Tree))
    } else {
        (spec, None)
    };
    // 完整对象号无需消歧，可跳过通用解析器对包索引的扫描。
    let id = if name.len() == 40
        && let Ok(id) = ObjectId::from_hex(name.as_bytes())
    {
        id
    } else {
        if name != "HEAD"
            && (!name.starts_with("refs/") || gix::refs::FullName::try_from(name).is_err())
        {
            return None;
        }
        let mut reference = repo.find_reference(name).ok()?;
        if reference.name().as_bstr() != name {
            return None;
        }
        reference.follow_to_object().ok()?.detach()
    };
    match kind {
        Some(kind) => {
            let object = peel(repo, id, kind)?;
            Some(object.id)
        }
        None => Some(id),
    }
}

fn peel(repo: &gix::Repository, id: ObjectId, kind: Kind) -> Option<Object<'_>> {
    let mut object = repo.find_object(id).ok()?.peel_tags_to_end().ok()?;
    if kind == Kind::Tree && object.kind == Kind::Commit {
        let tree = object.try_to_commit_ref_iter()?.tree_id().ok()?;
        object = repo.find_object(tree).ok()?;
    }
    (object.kind == kind).then_some(object)
}

pub(in crate::git) fn refs(dir: &Path, prefixes: &[&str]) -> Option<BTreeMap<String, String>> {
    if prefixes
        .iter()
        .any(|p| !p.starts_with("refs/") || p.contains(['*', '?', '[', '\\']))
    {
        return None;
    }
    let repo = open(dir)?;
    let platform = repo.references().ok()?;
    let mut refs = BTreeMap::new();
    for prefix in prefixes {
        for reference in platform.prefixed(*prefix).ok()? {
            let mut reference = reference.ok()?;
            let name = reference.name().as_bstr().to_str().ok()?.to_owned();
            let matches = name == *prefix
                || name
                    .strip_prefix(*prefix)
                    .is_some_and(|suffix| prefix.ends_with('/') || suffix.starts_with('/'));
            if matches {
                let oid = match reference.try_id() {
                    Some(id) => id.detach(),
                    None => reference.follow_to_object().ok()?.detach(),
                };
                refs.insert(name, oid.to_string());
            }
        }
    }
    Some(refs)
}

pub(in crate::git) fn objects(
    dir: &Path,
    specs: &[&str],
    commit_only: bool,
) -> Option<Vec<Option<Vec<u8>>>> {
    if specs.is_empty() {
        return Some(Vec::new());
    }
    if specs.iter().any(|spec| spec.contains(['\n', '\0'])) {
        return None;
    }
    let repo = open(dir)?;
    specs
        .iter()
        .map(|spec| {
            let oid = if let Some((name, path)) = spec.split_once(':') {
                if path.is_empty() || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
                    return None;
                }
                let oid = resolve(&repo, name)?;
                let tree = peel(&repo, oid, Kind::Tree)?.into_tree();
                tree.lookup_entry(path.split('/').map(str::as_bytes))
                    .ok()??
                    .object_id()
            } else {
                resolve(&repo, spec)?
            };
            let object = repo.find_object(oid).ok()?;
            Some((!commit_only || object.kind == Kind::Commit).then(|| object.detach().data))
        })
        .collect()
}

pub(in crate::git) fn commit_types(dir: &Path, oids: &[String]) -> Option<Vec<String>> {
    let repo = open(dir)?;
    let mut wrong_type = Vec::new();
    for oid in oids {
        let id = ObjectId::from_hex(oid.as_bytes()).ok()?;
        let header = repo.try_find_header(id).ok()??;
        if header.kind() != Kind::Commit {
            wrong_type.push(oid.clone());
        }
    }
    Some(wrong_type)
}
