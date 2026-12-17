//! 第一版并行状态引擎。
//!
//! 这里保存改动和视图，不进入内核的 `state.db`。写入按资源分片，每个分片
//! 只有自己的追加日志和锁。视图生成读取各分片后并行计算，再发布一个不可变
//! 视图文件和一个很小的命名视图指针。

use aigit_plugin_kit::fsutil::{lock_exclusive_checked, lock_shared_checked, write_atomic};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::hash::sha256_hex;
use aigit_plugin_kit::{Error, Result, err, now};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const NAME: &str = "parallel";
const FORMAT: u32 = 7;
const DEFAULT_SHARDS: usize = 32;

mod frames;
mod view;

#[derive(Clone)]
pub struct Engine {
    root: PathBuf,
    shards: usize,
}

/// 一个中心级波次中的一个目录批次。
///
/// 波次接收会把多个这样的批次合并到一次锁和日志操作中，但每个批次
/// 仍然生成自己的 change，owner 也仍按资源分别核对。
#[derive(Clone, Debug)]
pub struct PublishFiles {
    pub cwd: PathBuf,
    pub resources: Vec<PathBuf>,
    pub owner: String,
}

struct PreparedBatch {
    items: Vec<(String, Vec<u8>)>,
    operations: Vec<Operation>,
    change: String,
    owner: String,
    object_pack: String,
    base: Option<String>,
}

type PreparedInput = (Vec<(String, Vec<u8>)>, String);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Config {
    format: u32,
    shards: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Operation {
    change: String,
    resource: String,
    owner: String,
    blob: String,
    kind: String,
    created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Change {
    id: String,
    base: Option<String>,
    resources: Vec<String>,
    owner: String,
    object_pack: String,
    created: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FrontierRecord {
    change: String,
    shards: Vec<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Owner {
    resource: String,
    owner: String,
    claimed: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ViewFile {
    id: String,
    frontier: Vec<String>,
    state_parts: Vec<String>,
    resource_count: usize,
    conflicts: BTreeMap<String, Vec<String>>,
    owner_count: usize,
    shard_offsets: Vec<u64>,
    frontier_offsets: Vec<u64>,
    owner_offset: u64,
    generated: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StatePart {
    states: BTreeMap<String, ResourceState>,
    owners: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MainPointer {
    view: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ResourceState {
    values: BTreeSet<String>,
    latest: Option<String>,
}

impl Engine {
    pub fn shard_count(&self) -> usize {
        self.shards
    }

    pub fn init(git: &Git, shards: Option<usize>) -> Result<Self> {
        let root = git.data_dir.join("parallel");
        let count = shards.unwrap_or(DEFAULT_SHARDS).max(1);
        fs::create_dir_all(root.join("shards"))?;
        fs::create_dir_all(root.join("objects"))?;
        fs::create_dir_all(root.join("changes"))?;
        fs::create_dir_all(root.join("visible"))?;
        fs::create_dir_all(root.join("owners"))?;
        fs::create_dir_all(root.join("views"))?;
        fs::create_dir_all(root.join("frontiers"))?;
        fs::create_dir_all(root.join("frontier-locks"))?;
        fs::create_dir_all(root.join("view-states"))?;
        fs::create_dir_all(root.join("view-locks"))?;
        let config = root.join("config.json");
        if !config.exists() {
            write_atomic(
                &config,
                &serde_json::to_vec_pretty(&Config {
                    format: FORMAT,
                    shards: count,
                })?,
                false,
                false,
            )?;
        }
        let actual: Config = read_json(&config)?;
        if actual.format != FORMAT || actual.shards == 0 {
            return err("format", "并行引擎的数据格式不受支持");
        }
        Ok(Self {
            root,
            shards: actual.shards,
        })
    }

    pub fn open(git: &Git) -> Result<Self> {
        let root = git.data_dir.join("parallel");
        let config: Config = read_json(&root.join("config.json"))?;
        if config.format != FORMAT || config.shards == 0 {
            return err("format", "并行引擎的数据格式不受支持");
        }
        Ok(Self {
            root,
            shards: config.shards,
        })
    }

    pub fn claim(&self, resource: &str, owner: &str) -> Result<Value> {
        let resource = resource_key(resource)?;
        let _index_lock = lock_exclusive_checked(&self.owner_index_lock_path())?;
        let path = self.owner_path(&resource);
        if path.exists() {
            let current: Owner = read_json(&path)?;
            if current.owner != owner {
                return Err(Error::new(
                    "owned",
                    format!("资源 {} 已由 {} 占用", resource, current.owner),
                ));
            }
            return Ok(json!({"ok": true, "resource": resource, "owner": owner, "claimed": false}));
        }
        let record = Owner {
            resource: resource.clone(),
            owner: owner.to_string(),
            claimed: now(),
        };
        write_new_json(&path, &record)?;
        write_immutable(&self.owner_active_path(), b"")?;
        let _event_lock = lock_exclusive_checked(&self.owner_events_lock())?;
        append_owner_event(&self.owner_events_path(), &resource)?;
        Ok(json!({"ok": true, "resource": resource, "owner": owner, "claimed": true}))
    }

    pub fn release(&self, resource: &str, owner: &str) -> Result<Value> {
        let resource = resource_key(resource)?;
        let _index_lock = lock_exclusive_checked(&self.owner_index_lock_path())?;
        let path = self.owner_path(&resource);
        if !path.exists() {
            return Ok(json!({"ok": true, "resource": resource, "released": false}));
        }
        let current: Owner = read_json(&path)?;
        if current.owner != owner {
            return Err(Error::new(
                "owned",
                format!("资源 {} 由 {} 占用", resource, current.owner),
            ));
        }
        fs::remove_file(path)?;
        if !self.has_owner_records()? {
            let _ = fs::remove_file(self.owner_active_path());
        }
        let _event_lock = lock_exclusive_checked(&self.owner_events_lock())?;
        append_owner_event(&self.owner_events_path(), &resource)?;
        Ok(json!({"ok": true, "resource": resource, "released": true}))
    }

    pub fn publish_file(&self, cwd: &Path, resource: &str, owner: &str) -> Result<Value> {
        let resource = resource_key(resource)?;
        let path = cwd.join(&resource);
        let mut bytes = Vec::new();
        File::open(&path)?.read_to_end(&mut bytes)?;
        self.publish_batch_bytes(vec![(resource, bytes)], owner)
    }

    pub fn publish_bytes(&self, resource: &str, owner: &str, bytes: &[u8]) -> Result<Value> {
        self.publish_batch_bytes(vec![(resource.to_string(), bytes.to_vec())], owner)
    }

    pub fn publish_batch_files(
        &self,
        cwd: &Path,
        resources: &[PathBuf],
        owner: &str,
    ) -> Result<Value> {
        self.publish_batch_files_multi(vec![PublishFiles {
            cwd: cwd.to_path_buf(),
            resources: resources.to_vec(),
            owner: owner.to_string(),
        }])
    }

    pub fn publish_batch_files_multi(&self, batches: Vec<PublishFiles>) -> Result<Value> {
        let mut normalized = Vec::with_capacity(batches.len());
        for batch in batches {
            let mut items = Vec::with_capacity(batch.resources.len());
            for resource in batch.resources {
                let key = resource_key(&resource.to_string_lossy())?;
                let mut bytes = Vec::new();
                File::open(batch.cwd.join(&resource))?.read_to_end(&mut bytes)?;
                items.push((key, bytes));
            }
            normalized.push((items, batch.owner));
        }
        self.publish_batches_bytes(normalized)
    }

    pub fn publish_batch_bytes(&self, items: Vec<(String, Vec<u8>)>, owner: &str) -> Result<Value> {
        self.publish_batches_bytes(vec![(items, owner.to_string())])
    }

    fn publish_batches_bytes(&self, batches: Vec<PreparedInput>) -> Result<Value> {
        if batches.is_empty() {
            return err("resource", "批量改动不能为空");
        }
        let base = self.read_main_view()?.map(|view| view.id);
        let mut prepared = Vec::with_capacity(batches.len());
        for (items, owner) in batches {
            prepared.push(prepare_batch(items, owner, base.clone())?);
        }

        let _owner_index_lock = lock_shared_checked(&self.owner_index_lock_path())?;
        if self.owner_active_path().exists() {
            for batch in &prepared {
                for operation in &batch.operations {
                    if let Some(current) = self.read_owner_unlocked(&operation.resource)?
                        && current.owner != operation.owner
                    {
                        return Err(Error::new(
                            "owned",
                            format!("资源 {} 已由 {} 占用", operation.resource, current.owner),
                        ));
                    }
                }
            }
        }

        let wave = unique_id(
            &prepared
                .iter()
                .map(|batch| batch.change.as_str())
                .collect::<Vec<_>>()
                .join("\0"),
        );
        let object_pack = format!("{wave}.pack");
        for batch in &mut prepared {
            batch.object_pack = object_pack.clone();
        }
        write_object_pack(&self.root.join("objects").join(&object_pack), &prepared)?;

        let mut by_shard: BTreeMap<usize, Vec<&Operation>> = BTreeMap::new();
        for batch in &prepared {
            for operation in &batch.operations {
                by_shard
                    .entry(self.shard(&operation.resource))
                    .or_default()
                    .push(operation);
            }
        }
        for (shard, operations) in &by_shard {
            let _lock = lock_exclusive_checked(&self.shard_lock(*shard))?;
            frames::append_operations(&self.shard_log(*shard), operations)?;
        }

        let records = prepared
            .iter()
            .map(|batch| Change {
                id: batch.change.clone(),
                base: batch.base.clone(),
                resources: batch
                    .operations
                    .iter()
                    .map(|operation| operation.resource.clone())
                    .collect(),
                owner: batch.owner.clone(),
                object_pack: batch.object_pack.clone(),
                created: now(),
            })
            .collect::<Vec<_>>();
        write_change_manifest(&self.root, &wave, &records)?;

        let mut by_frontier: BTreeMap<usize, Vec<FrontierRecord>> = BTreeMap::new();
        for batch in &prepared {
            let shards = batch
                .operations
                .iter()
                .map(|operation| self.shard(&operation.resource))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            by_frontier
                .entry(self.frontier_shard(&batch.change))
                .or_default()
                .push(FrontierRecord {
                    change: batch.change.clone(),
                    shards,
                });
        }
        for (shard, changes) in &by_frontier {
            let _lock = lock_exclusive_checked(&self.frontier_lock(*shard))?;
            append_frontier_many(&self.frontier_path(*shard), changes)?;
        }

        let changes = prepared
            .iter()
            .map(|batch| batch.change.clone())
            .collect::<Vec<_>>();
        let resources = prepared
            .iter()
            .map(|batch| batch.operations.len())
            .sum::<usize>();
        let batch_results = prepared
            .iter()
            .map(|batch| {
                json!({
                    "change": batch.change,
                    "resources": batch.operations.len(),
                    "owner": batch.owner,
                    "shards": batch
                        .operations
                        .iter()
                        .map(|operation| self.shard(&operation.resource))
                        .collect::<BTreeSet<_>>()
                        .len(),
                })
            })
            .collect::<Vec<_>>();
        let mut result = json!({
            "ok": true,
            "batches": prepared.len(),
            "changes": changes,
            "manifest": wave,
            "batch_results": batch_results,
            "resources": resources,
            "shards": by_shard.len(),
        });
        if prepared.len() == 1 {
            result["change"] = json!(prepared[0].change);
            result["owner"] = json!(prepared[0].owner);
        }
        Ok(result)
    }

    fn read_owner_unlocked(&self, resource: &str) -> Result<Option<Owner>> {
        let path = self.owner_path(resource);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(read_json(&path)?))
    }

    fn shard(&self, resource: &str) -> usize {
        (u64::from_str_radix(&digest(resource.as_bytes())[..16], 16).unwrap_or(0) as usize)
            % self.shards
    }

    fn shard_log(&self, shard: usize) -> PathBuf {
        self.root.join("shards").join(format!("{shard:04}.log"))
    }

    fn shard_lock(&self, shard: usize) -> PathBuf {
        self.root.join("shards").join(format!("{shard:04}.lock"))
    }

    fn frontier_path(&self, shard: usize) -> PathBuf {
        self.root.join("frontiers").join(format!("{shard:04}.log"))
    }

    fn frontier_lock(&self, shard: usize) -> PathBuf {
        self.root
            .join("frontier-locks")
            .join(format!("{shard:04}.lock"))
    }

    fn frontier_shard(&self, change: &str) -> usize {
        self.shard(change)
    }

    fn owner_events_path(&self) -> PathBuf {
        self.root.join("owners.log")
    }

    fn owner_events_lock(&self) -> PathBuf {
        self.root.join("owners.log.lock")
    }

    fn read_owner_event_suffix(&self, offset: u64) -> Result<(Vec<String>, u64)> {
        let _lock = lock_shared_checked(&self.owner_events_lock())?;
        let path = self.owner_events_path();
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((Vec::new(), offset));
            }
            Err(error) => return Err(error.into()),
        };
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(offset))?;
        let mut resources = Vec::new();
        let mut position = offset;
        let mut line = String::new();
        loop {
            line.clear();
            let count = reader.read_line(&mut line)?;
            if count == 0 {
                break;
            }
            let resource = line.trim_end_matches(['\r', '\n']);
            if !resource.is_empty() {
                resources.push(resource.to_string());
            }
            position += count as u64;
        }
        Ok((resources, position))
    }

    fn owner_path(&self, resource: &str) -> PathBuf {
        self.root
            .join("owners")
            .join(format!("{}.json", digest(resource.as_bytes())))
    }

    fn owner_index_lock_path(&self) -> PathBuf {
        self.root.join("owners").join("index.lock")
    }

    fn owner_active_path(&self) -> PathBuf {
        self.root.join("owners").join("active")
    }

    fn has_owner_records(&self) -> Result<bool> {
        for entry in fs::read_dir(self.root.join("owners"))? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn prepare_batch(
    items: Vec<(String, Vec<u8>)>,
    owner: String,
    base: Option<String>,
) -> Result<PreparedBatch> {
    if items.is_empty() {
        return err("resource", "批量改动不能为空");
    }
    let mut normalized = items
        .into_iter()
        .map(|(resource, bytes)| resource_key(&resource).map(|resource| (resource, bytes)))
        .collect::<Result<Vec<_>>>()?;
    normalized.sort_by(|a, b| a.0.cmp(&b.0));
    if normalized.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return err("resource", "一个批次不能重复接收同一资源");
    }
    let change = unique_id(
        &normalized
            .iter()
            .map(|(resource, _)| resource.as_str())
            .collect::<Vec<_>>()
            .join("\0"),
    );
    let operations = normalized
        .iter()
        .map(|(resource, bytes)| Operation {
            change: change.clone(),
            resource: resource.clone(),
            owner: owner.clone(),
            blob: digest(bytes),
            kind: "put".to_string(),
            created: now(),
        })
        .collect::<Vec<_>>();
    Ok(PreparedBatch {
        items: normalized,
        operations,
        change: change.clone(),
        owner,
        object_pack: format!("{change}.pack"),
        base,
    })
}

fn write_change_manifest(root: &Path, wave: &str, records: &[Change]) -> Result<()> {
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, record)?;
        bytes.push(b'\n');
    }
    write_immutable(&root.join("changes").join(format!("{wave}.jsonl")), &bytes)
}

fn resource_key(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.contains(['\0', '\n', '\r']) {
        return err("resource", "资源名不能为空或包含控制字符");
    }
    let key = raw.replace('\\', "/");
    if key.starts_with('/') || key.split('/').any(|part| part == ".." || part.is_empty()) {
        return err("resource", format!("资源路径无效：{raw}"));
    }
    Ok(key)
}

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_new_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_immutable(path, &serde_json::to_vec(value)?)
}

fn write_immutable(path: &Path, bytes: &[u8]) -> Result<()> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(bytes)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[derive(Serialize)]
struct PackEntry<'a> {
    blob: &'a str,
    resource: &'a str,
    size: usize,
}

fn write_object_pack(path: &Path, batches: &[PreparedBatch]) -> Result<()> {
    let mut capacity = b"AIGIT-PARALLEL-PACK-1\n".len();
    for batch in batches {
        for ((_, bytes), operation) in batch.items.iter().zip(&batch.operations) {
            capacity += 8 + operation.resource.len() + operation.blob.len() + 32 + bytes.len();
        }
    }
    let mut packed = Vec::with_capacity(capacity);
    packed.extend_from_slice(b"AIGIT-PARALLEL-PACK-1\n");
    for batch in batches {
        for ((resource, bytes), operation) in batch.items.iter().zip(&batch.operations) {
            let header = serde_json::to_vec(&PackEntry {
                blob: &operation.blob,
                resource,
                size: bytes.len(),
            })?;
            packed.extend_from_slice(&(header.len() as u64).to_le_bytes());
            packed.extend_from_slice(&header);
            packed.extend_from_slice(bytes);
        }
    }
    write_immutable(path, &packed)
}

fn append_frontier_many(path: &Path, records: &[FrontierRecord]) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, record)?;
        bytes.push(b'\n');
    }
    file.write_all(&bytes)?;
    Ok(())
}

fn append_owner_event(path: &Path, resource: &str) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(resource.as_bytes())?;
    file.write_all(b"\n")?;
    Ok(())
}

fn materialize_summary(
    states: &BTreeMap<String, ResourceState>,
    owners: &BTreeMap<String, String>,
) -> (usize, BTreeMap<String, Vec<String>>) {
    let mut resource_count = 0;
    let mut conflicts = BTreeMap::new();
    for (resource, state) in states {
        if owners.contains_key(resource) {
            if state.latest.is_some() {
                resource_count += 1;
            }
        } else if state.values.len() == 1 {
            resource_count += 1;
        } else if !state.values.is_empty() {
            conflicts.insert(resource.clone(), state.values.iter().cloned().collect());
        }
    }
    (resource_count, conflicts)
}

fn unique_id(resource: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let seed = format!(
        "{resource}:{nanos}:{}:{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    digest(seed.as_bytes())
}

fn digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

#[cfg(test)]
mod tests {
    use super::{Engine, digest};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn disjoint_resources_are_visible_and_shared_same_resource_is_conflict() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(4)).unwrap();
        engine.publish_bytes("a.txt", "a", b"a").unwrap();
        engine.publish_bytes("b.txt", "b", b"b").unwrap();
        engine.publish_bytes("same.txt", "a", b"a").unwrap();
        engine.publish_bytes("same.txt", "b", b"b").unwrap();
        let view = engine.view().unwrap();
        assert_eq!(view["resources"], 2);
        assert_eq!(view["conflicts"]["same.txt"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn owned_resource_uses_latest_value_without_conflict() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(2)).unwrap();
        engine.claim("same.txt", "one").unwrap();
        engine.publish_bytes("same.txt", "one", b"first").unwrap();
        engine.publish_bytes("same.txt", "one", b"second").unwrap();
        let view = engine.view().unwrap();
        assert_eq!(view["resources"], 1);
        assert!(view["conflicts"]["same.txt"].is_null());
        assert_eq!(view["owners"], 1);
    }

    #[test]
    fn ownership_is_idempotent_and_rejects_other_owner() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(2)).unwrap();
        assert_eq!(engine.claim("a.txt", "one").unwrap()["claimed"], true);
        assert_eq!(engine.claim("a.txt", "one").unwrap()["claimed"], false);
        assert_eq!(engine.claim("a.txt", "two").unwrap_err().code, "owned");
    }

    #[test]
    fn owner_release_is_visible_without_a_new_operation() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(2)).unwrap();
        engine.claim("a.txt", "one").unwrap();
        engine.publish_bytes("a.txt", "one", b"value").unwrap();
        assert_eq!(engine.view().unwrap()["owners"], 1);
        engine.release("a.txt", "one").unwrap();
        let view = engine.view().unwrap();
        assert_eq!(view["owners"], 0);
        assert_eq!(view["resources"], 1);
    }

    fn fake_git(root: &std::path::Path) -> aigit_plugin_kit::git::Git {
        let common = root.join(".git");
        fs::create_dir_all(&common).unwrap();
        aigit_plugin_kit::git::Git {
            common_dir: common.clone(),
            data_dir: common.join("aigit"),
            config_error: Some("config"),
        }
    }

    #[test]
    fn digest_is_stable_and_nonempty() {
        assert_eq!(digest(b"a"), digest(b"a"));
        assert_ne!(digest(b"a"), digest(b"b"));
        assert_eq!(digest(b"a").len(), 64);
    }

    #[test]
    fn concurrent_disjoint_publishes_are_all_visible() {
        use std::sync::Arc;

        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Arc::new(Engine::init(&git, Some(8)).unwrap());
        let mut handles = Vec::new();
        for index in 0..32 {
            let engine = Arc::clone(&engine);
            handles.push(std::thread::spawn(move || {
                engine
                    .publish_bytes(
                        &format!("resource-{index}.txt"),
                        &format!("owner-{index}"),
                        format!("value-{index}").as_bytes(),
                    )
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let view = engine.view().unwrap();
        assert_eq!(view["resources"], 32);
        assert_eq!(view["frontier"].as_array().unwrap().len(), 32);
        assert_eq!(view["conflicts"], serde_json::json!({}));
    }

    #[test]
    fn batch_publish_creates_one_change_and_incremental_view_keeps_history() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(4)).unwrap();
        let first = engine
            .publish_batch_bytes(
                vec![
                    ("a.txt".to_string(), b"a".to_vec()),
                    ("b.txt".to_string(), b"b".to_vec()),
                    ("c.txt".to_string(), b"c".to_vec()),
                ],
                "batch",
            )
            .unwrap();
        assert_eq!(first["resources"], 3);
        let first_view = engine.view().unwrap();
        assert_eq!(first_view["frontier"].as_array().unwrap().len(), 1);
        assert_eq!(first_view["resources"], 3);
        let second = engine
            .publish_batch_bytes(
                vec![
                    ("d.txt".to_string(), b"d".to_vec()),
                    ("e.txt".to_string(), b"e".to_vec()),
                ],
                "batch",
            )
            .unwrap();
        assert_ne!(first["change"], second["change"]);
        let second_view = engine.view().unwrap();
        assert_eq!(second_view["frontier"].as_array().unwrap().len(), 2);
        assert_eq!(second_view["resources"], 5);
        assert!(second_view["conflicts"].as_object().unwrap().is_empty());

        let objects = fs::read_dir(root.path().join(".git/aigit/parallel/objects"))
            .unwrap()
            .count();
        assert_eq!(objects, 2, "每个批次只应有一个不可变对象包");
        let view_states = fs::read_dir(root.path().join(".git/aigit/parallel/view-states"))
            .unwrap()
            .count();
        assert!(view_states >= 2, "两个批次应留下可复用的状态分片");
    }

    #[test]
    fn multi_batch_publish_keeps_each_change_and_shares_locks() {
        let root = tempdir().unwrap();
        let git = fake_git(root.path());
        let engine = Engine::init(&git, Some(4)).unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(first.join("a.txt"), b"a").unwrap();
        fs::write(second.join("b.txt"), b"b").unwrap();
        let result = engine
            .publish_batch_files_multi(vec![
                super::PublishFiles {
                    cwd: first,
                    resources: vec!["a.txt".into()],
                    owner: "first".to_string(),
                },
                super::PublishFiles {
                    cwd: second,
                    resources: vec!["b.txt".into()],
                    owner: "second".to_string(),
                },
            ])
            .unwrap();
        assert_eq!(result["batches"], 2);
        assert_eq!(result["changes"].as_array().unwrap().len(), 2);
        assert_eq!(result["resources"], 2);
        assert_eq!(
            fs::read_dir(root.path().join(".git/aigit/parallel/objects"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            fs::read_dir(root.path().join(".git/aigit/parallel/changes"))
                .unwrap()
                .count(),
            1
        );
        let view = engine.view().unwrap();
        assert_eq!(view["frontier"].as_array().unwrap().len(), 2);
        assert_eq!(view["resources"], 2);
    }
}
