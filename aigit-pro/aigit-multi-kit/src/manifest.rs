//! 现状单：格式、读、按内容分块、比新旧。

mod parts;
use crate::refs;
use crate::{Error, MANIFEST_FORMAT, Repo, Result, err};
#[cfg(test)]
pub(crate) use parts::decode_part_into;
pub use parts::{FactReader, read_parts_with, write_active_commit, write_forgotten_commit};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// 现状单里改动的目录信息（不含 `machine`，机器号在现状单顶层）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestDir {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl ManifestDir {
    pub fn is_empty(&self) -> bool {
        self.path.is_none() && self.git_dir.is_none() && self.id.is_none()
    }

    /// 从中心 `changes` 回答的 `dir` 对象提取，去掉 `machine`、`attached`、`gone`。
    pub fn from_center_dir(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let pick = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let d = Self {
            path: pick("path"),
            git_dir: pick("git_dir"),
            id: pick("id"),
        };
        (!d.is_empty()).then_some(d)
    }

    /// 拼回发给 `op: "publish"` 的 `dir` 对象（总是带上对面的 `machine`，即使 `dir` 为 `None`）。
    pub fn to_publish_dir(dir: Option<&Self>, machine: &str) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("machine".into(), Value::String(machine.to_string()));
        if let Some(d) = dir {
            if let Some(path) = &d.path {
                map.insert("path".into(), Value::String(path.clone()));
            }
            if let Some(git_dir) = &d.git_dir {
                map.insert("git_dir".into(), Value::String(git_dir.clone()));
            }
            if let Some(id) = &d.id {
                map.insert("id".into(), Value::String(id.clone()));
            }
        }
        Value::Object(map)
    }
}

/// 现状单 `changes` 中的一项（只列开着的改动，不含 `landing`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<ManifestDir>,
}

/// 现状单 `landed` 中的一项：按落地提交号索引，记录改动号与落的那一版提交。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandedEntry {
    pub change: String,
    pub commit: String,
}

/// 仅供传输使用。重复的块在各自列表中保留，提交的父列表只引用一次。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestParts {
    pub versions: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fact_parts: BTreeMap<String, Vec<String>>,
}

/// 正常（未注销）的现状单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// 仍需传送的确切版本。保留 Git 对象，不作为打开的改动导入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<Box<BTreeSet<String>>>,
    pub format: u32,
    pub machine: String,
    pub name: String,
    pub site: String,
    pub written: i64,
    pub seq: i64,
    pub branch: String,
    pub main: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_shared: Option<String>,
    pub merge_rules: String,
    #[serde(default)]
    pub changes: BTreeMap<String, ChangeEntry>,
    #[serde(default)]
    pub landed: BTreeMap<String, LandedEntry>,
    /// 提供方原始 blob 的对象号。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, String>,
    #[serde(flatten)]
    pub parts: ManifestParts,
    /// 暂停草稿时没有声明开关的变化，不能按空清单关掉所有改动。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drafts_paused: bool,
}

impl Manifest {
    /// 除 `written` 与 `seq` 之外的实质内容是否完全一致（决定要不要重写现状单）。
    pub fn same_content(&self, other: &Self) -> bool {
        self.same_except_facts(other) && self.facts == other.facts
    }

    /// 前后都是同一机器的完整快照。事实提供方可以更新内容，不能消失。
    pub fn supersedes_facts(&self, previous: &Self) -> bool {
        self.seq > previous.seq
            && !previous.facts.is_empty()
            && previous
                .facts
                .keys()
                .all(|name| self.facts.contains_key(name))
            && self.same_except_facts(previous)
    }

    fn same_except_facts(&self, other: &Self) -> bool {
        self.format == other.format
            && self.machine == other.machine
            && self.name == other.name
            && self.site == other.site
            && self.branch == other.branch
            && self.main == other.main
            && self.synced_shared == other.synced_shared
            && self.merge_rules == other.merge_rules
            && self.same_versions(other)
            && self.drafts_paused == other.drafts_paused
    }

    fn same_versions(&self, other: &Self) -> bool {
        self.changes == other.changes && self.landed == other.landed && self.pins == other.pins
    }

    pub fn pinned_versions(&self) -> impl Iterator<Item = &String> {
        self.pins.iter().flat_map(|pins| pins.iter())
    }

    /// 这份现状单声明本机在远端保留的最新、已落地和固定版本引用。
    pub fn desired_version_refs(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for (cid, entry) in &self.changes {
            if let Some(commit) = &entry.latest {
                out.insert(refs::version_ref(cid, commit));
            }
        }
        for entry in self.landed.values() {
            out.insert(refs::version_ref(&entry.change, &entry.commit));
        }
        let pin_group = refs::pin_group(&self.machine);
        for commit in self.pinned_versions() {
            out.insert(refs::version_ref(&pin_group, commit));
        }
        out
    }
}

/// 已注销的现状单（可选带注销前的机器名，便于中断后按原名重跑 `forget` 与统一 JSON 输出）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgottenManifest {
    pub format: u32,
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub forgotten: bool,
    pub written: i64,
    pub seq: i64,
}

impl ForgottenManifest {
    pub fn new(machine: String, name: Option<String>, written: i64, seq: i64) -> Self {
        Self {
            format: MANIFEST_FORMAT,
            machine,
            name,
            forgotten: true,
            written,
            seq,
        }
    }
}

/// 读出来的现状单：正常、已注销、或格式号不受支持。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedManifest {
    Active(Box<Manifest>),
    Forgotten(ForgottenManifest),
    UnsupportedFormat {
        format: u32,
        machine: Option<String>,
        written: i64,
        seq: Option<i64>,
    },
}

impl ParsedManifest {
    pub fn seq(&self) -> Option<i64> {
        match self {
            Self::Active(m) => Some(m.seq),
            Self::Forgotten(f) => Some(f.seq),
            Self::UnsupportedFormat { seq, .. } => *seq,
        }
    }

    pub fn written(&self) -> i64 {
        match self {
            Self::Active(m) => m.written,
            Self::Forgotten(f) => f.written,
            Self::UnsupportedFormat { written, .. } => *written,
        }
    }

    pub fn format(&self) -> u32 {
        match self {
            Self::Active(m) => m.format,
            Self::Forgotten(f) => f.format,
            Self::UnsupportedFormat { format, .. } => *format,
        }
    }

    pub fn is_forgotten(&self) -> bool {
        matches!(self, Self::Forgotten(_))
    }
}

/// 解析现状单 JSON；遇到不支持的格式号不报错，返回 `UnsupportedFormat` 以便出 `format` 警报。
pub fn parse(
    bytes: &[u8],
    read_parts: impl FnOnce(&[String]) -> Result<Vec<u8>>,
) -> Result<ParsedManifest> {
    let mut parsed = parse_header(bytes)?;
    if let ParsedManifest::Active(record) = &mut parsed {
        fill_versions(record, read_parts)?;
    }
    Ok(parsed)
}

fn parse_header(bytes: &[u8]) -> Result<ParsedManifest> {
    let val: Value = serde_json::from_slice(bytes)?;
    let Some(obj) = val.as_object() else {
        return err("manifest", "现状单不是 JSON 对象");
    };
    let fmt = obj
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new("manifest", "现状单缺少整数 format 字段"))?;
    let format = u32::try_from(fmt).unwrap_or(u32::MAX);
    if format != MANIFEST_FORMAT {
        return Ok(ParsedManifest::UnsupportedFormat {
            format,
            machine: obj
                .get("machine")
                .and_then(Value::as_str)
                .map(str::to_string),
            written: obj.get("written").and_then(Value::as_i64).unwrap_or(0),
            seq: obj.get("seq").and_then(Value::as_i64),
        });
    }
    if obj.get("forgotten").and_then(Value::as_bool) == Some(true) {
        let f: ForgottenManifest = serde_json::from_value(val)?;
        return Ok(ParsedManifest::Forgotten(f));
    }
    let m: Manifest = serde_json::from_value(val)?;
    if m.facts.keys().ne(m.parts.fact_parts.keys()) {
        return err("manifest", "事实与分块清单不一致");
    }
    Ok(ParsedManifest::Active(Box::new(m)))
}

fn fill_versions(
    record: &mut Manifest,
    read_parts: impl FnOnce(&[String]) -> Result<Vec<u8>>,
) -> Result<()> {
    let offer = if record.parts.versions.is_empty() {
        crate::versions::Offer::default()
    } else {
        serde_json::from_slice(&read_parts(&record.parts.versions)?)?
    };
    set_versions(record, offer);
    Ok(())
}

fn set_versions(record: &mut Manifest, offer: crate::versions::Offer) {
    record.changes = offer.changes;
    record.landed = offer.landed;
    record.pins = (!offer.pins.is_empty()).then(|| Box::new(offer.pins));
}

/// 比新旧：别的机器的现状单只认 `seq` 严格大于手里收下那份的（旧的后到不盖新的）。
/// 格式另行判断。没有序号就无法判为过期。
pub fn is_newer(incoming: &ParsedManifest, current: Option<&ParsedManifest>) -> bool {
    let Some(cur) = current else {
        return true;
    };
    match (incoming.seq(), cur.seq()) {
        (Some(inc), Some(c)) => inc > c,
        (None, _) | (Some(_), None) => true,
    }
}

/// 计算本机（或注销目标机）下一份现状单的 `seq`：
/// 取现在的时间（Unix 秒）与手里见过上一份的 `seq + 1` 中较大者（至少 1）。
pub fn next_seq(now_secs: i64, prev_seq: Option<i64>) -> i64 {
    match prev_seq {
        Some(p) => now_secs.max(p.saturating_add(1)),
        None => now_secs.max(1),
    }
}

/// 从一个提交对象读出并解析 `manifest.json`。
pub fn read_commit(repo: &Repo, commit: &str) -> Result<ParsedManifest> {
    let spec = format!("{commit}:manifest.json");
    let out = repo.run(&["cat-file", "-p", &spec])?;
    if out.code != 0 {
        return err(
            "manifest",
            format!("读现状单 {commit} 失败：{}", out.stderr.trim()),
        );
    }
    parse(&out.stdout, |ids| parts::read_versions(repo, ids))
}

/// 读本地引用里的现状单（引用不存在返回 `Ok(None)`）。
pub fn read_ref(repo: &Repo, refname: &str) -> Result<Option<(String, ParsedManifest)>> {
    let Some(oid) = repo.read_ref(refname)? else {
        return Ok(None);
    };
    let parsed = read_commit(repo, &oid)?;
    Ok(Some((oid, parsed)))
}

/// 一次 `git cat-file --batch` 批量读出并解析多个现状单提交，结果与 `oids` 一一对应。
pub fn read_commits_batch(repo: &Repo, oids: &[&str]) -> Result<Vec<Result<ParsedManifest>>> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let specs: Vec<String> = oids
        .iter()
        .map(|oid| format!("{oid}:manifest.json"))
        .collect();
    let spec_refs: Vec<&str> = specs.iter().map(String::as_str).collect();
    let blobs = aigit_plugin_kit::git::cat_file_batch(&repo.common_dir, &spec_refs)?;
    let mut headers: Vec<_> = oids
        .iter()
        .zip(blobs)
        .map(|(oid, blob)| match blob {
            Some(bytes) => parse_header(&bytes),
            None => err(
                "manifest",
                format!("读现状单 {oid} 失败：缺少 manifest.json"),
            ),
        })
        .collect();
    let mut reader = parts::PartReader::new(
        repo,
        headers.iter().filter_map(|parsed| match parsed {
            Ok(ParsedManifest::Active(record)) => Some(record.parts.versions.as_slice()),
            _ => None,
        }),
    );
    for parsed in &mut headers {
        if let Ok(ParsedManifest::Active(record)) = parsed
            && let Err(error) = fill_versions(record, |ids| reader.join(ids))
        {
            *parsed = Err(error);
        }
    }
    Ok(headers)
}

/// 批量去重读取多个现状单提交，返回 `oid -> Result<ParsedManifest>` 映射。
pub fn read_commits_map(
    repo: &Repo,
    oids: &[String],
) -> Result<BTreeMap<String, Result<ParsedManifest>>> {
    let unique: BTreeSet<&str> = oids.iter().map(String::as_str).collect();
    if unique.is_empty() {
        return Ok(BTreeMap::new());
    }
    let list: Vec<&str> = unique.into_iter().collect();
    let results = read_commits_batch(repo, &list)?;
    Ok(list.into_iter().map(str::to_string).zip(results).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: &[u8]) -> Result<ParsedManifest> {
        super::parse(bytes, |_| unreachable!())
    }

    fn sample_manifest(seq: i64, commit: &str) -> Box<Manifest> {
        let mut changes = BTreeMap::new();
        changes.insert(
            "aaaaaaaa".into(),
            ChangeEntry {
                latest: Some(commit.into()),
                head: Some("1234".into()),
                dir: Some(ManifestDir {
                    path: Some("/work/demo/a".into()),
                    git_dir: Some("worktrees/a".into()),
                    id: Some("d1".into()),
                }),
            },
        );
        let mut landed = BTreeMap::new();
        landed.insert(
            "dddd".into(),
            LandedEntry {
                change: "bbbbbbbb".into(),
                commit: "cccc".into(),
            },
        );
        Box::new(Manifest {
            pins: None,
            format: MANIFEST_FORMAT,
            machine: "m1".into(),
            name: "laptop".into(),
            site: "laptop:/work/demo".into(),
            written: 1_700_000_000,
            seq,
            branch: "main".into(),
            main: "0000".into(),
            synced_shared: Some("0000".into()),
            merge_rules: "0123456789abcdef".into(),
            changes,
            landed,
            drafts_paused: false,
            facts: BTreeMap::new(),
            parts: Default::default(),
        })
    }

    #[test]
    fn only_newer_complete_fact_snapshots_replace_one_another() {
        let mut first = sample_manifest(2, "v1");
        first.facts.insert("cards".into(), "a".into());
        let mut next = first.clone();
        next.seq = 3;
        next.facts.insert("cards".into(), "b".into());
        assert!(next.supersedes_facts(&first));
        assert!(!next.same_content(&first));
        assert!(!first.supersedes_facts(&next));
        assert!(!next.supersedes_facts(&next));
        for edit in [
            |m: &mut Manifest| m.machine.push('2'),
            |m: &mut Manifest| m.main.push('1'),
            |m: &mut Manifest| m.drafts_paused = true,
            |m: &mut Manifest| m.changes.clear(),
            |m: &mut Manifest| m.landed.clear(),
            |m: &mut Manifest| m.pins = Some(Box::new(["fixed".into()].into())),
            |m: &mut Manifest| m.facts.clear(),
        ] {
            let mut changed = next.clone();
            edit(&mut changed);
            assert!(!changed.supersedes_facts(&first));
        }
    }

    #[test]
    fn roundtrip_active_forgotten_and_future_format() {
        let mut m = sample_manifest(10, "v1");
        m.parts.versions.push("part".into());
        let versions = serde_json::to_vec(&crate::versions::Offer {
            changes: m.changes.clone(),
            landed: m.landed.clone(),
            pins: BTreeSet::new(),
        })
        .unwrap();
        let mut header = serde_json::to_value(&m).unwrap();
        let obj = header.as_object_mut().unwrap();
        obj.remove("changes");
        obj.remove("landed");
        let bytes = serde_json::to_vec(&header).unwrap();
        let parsed = super::parse(&bytes, |ids| {
            assert_eq!(ids, ["part"]);
            Ok(versions)
        })
        .unwrap();
        assert_eq!(parsed, ParsedManifest::Active(m.clone()));

        let refs = m.desired_version_refs();
        assert!(refs.contains("refs/aigit/v/aaaaaaaa/v1"));
        assert!(refs.contains("refs/aigit/v/bbbbbbbb/cccc"));
        assert_eq!(refs.len(), 2);

        let f = ForgottenManifest::new("m1".into(), Some("laptop".into()), 1_700_000_100, 11);
        let fbytes = serde_json::to_vec(&f).unwrap();
        assert_eq!(parse(&fbytes).unwrap(), ParsedManifest::Forgotten(f));

        let future = br#"{"format": 99, "machine": "m2", "written": 123, "seq": 5, "extra": true}"#;
        assert_eq!(
            parse(future).unwrap(),
            ParsedManifest::UnsupportedFormat {
                format: 99,
                machine: Some("m2".into()),
                written: 123,
                seq: Some(5),
            }
        );

        let future_no_seq = br#"{"format": 99, "machine": "m2", "written": 123}"#;
        let parsed_no_seq = parse(future_no_seq).unwrap();
        assert!(is_newer(&parsed_no_seq, Some(&ParsedManifest::Active(m))));

        let legacy_no_branch = br#"{
            "format": 2, "machine": "m1", "name": "box", "site": "box:/r",
            "written": 100, "seq": 100, "main": "0000", "merge_rules": "1111", "versions": []
        }"#;
        assert!(parse(legacy_no_branch).is_err());
    }

    #[test]
    fn pinned_versions_alone_change_the_sheet() {
        let mut empty = sample_manifest(10, "v1");
        empty.changes.clear();
        empty.landed.clear();
        let mut header = empty.clone();
        header.parts.versions.push("part".into());
        let parsed = super::parse(&serde_json::to_vec(&header).unwrap(), |_| {
            Ok(br#"{"changes":{},"landed":{},"pins":["fixed"]}"#.to_vec())
        })
        .unwrap();
        let ParsedManifest::Active(sheet) = parsed else {
            panic!("{parsed:?}");
        };
        assert!(!sheet.same_content(&empty));
        assert_eq!(
            sheet.desired_version_refs(),
            BTreeSet::from(["refs/aigit/v/pin-m1/fixed".into()])
        );
    }

    #[test]
    fn stale_manifest_does_not_overwrite_newer() {
        let newer = ParsedManifest::Active(sample_manifest(10, "v2"));
        let older = ParsedManifest::Active(sample_manifest(9, "v1"));
        let same = ParsedManifest::Active(sample_manifest(10, "v1"));
        let newest = ParsedManifest::Active(sample_manifest(11, "v3"));

        assert!(is_newer(&older, None));
        assert!(!is_newer(&older, Some(&newer)));
        assert!(!is_newer(&same, Some(&newer)));
        assert!(is_newer(&newest, Some(&newer)));
    }

    #[test]
    fn next_seq_uses_max_of_now_and_prev_plus_one() {
        assert_eq!(next_seq(0, None), 1);
        assert_eq!(next_seq(1_700_000_000, None), 1_700_000_000);
        assert_eq!(next_seq(1_700_000_000, Some(1_700_000_005)), 1_700_000_006);
        assert_eq!(next_seq(1_700_000_050, Some(1_700_000_005)), 1_700_000_050);
    }
}
