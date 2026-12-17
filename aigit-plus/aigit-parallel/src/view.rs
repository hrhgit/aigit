use super::{
    Engine, FrontierRecord, MainPointer, Operation, Owner, StatePart, ViewFile, digest, frames,
    materialize_summary, read_json, write_atomic, write_immutable, write_new_json,
};
use aigit_plugin_kit::fsutil::{lock_exclusive_checked, lock_shared_checked};
use aigit_plugin_kit::{Error, Result, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::sync::Arc;
use std::thread;

impl Engine {
    pub fn view(&self) -> Result<Value> {
        let previous = self.read_main_view()?;
        let previous_state_parts = previous
            .as_ref()
            .map(|view| view.state_parts.clone())
            .unwrap_or_default();
        let previous_frontier = previous
            .as_ref()
            .map(|view| view.frontier.clone())
            .unwrap_or_default();
        let previous_frontier_offsets = previous
            .as_ref()
            .map(|view| view.frontier_offsets.clone())
            .unwrap_or_else(|| vec![0; self.shards]);
        let previous_offsets = previous
            .as_ref()
            .map(|view| view.shard_offsets.clone())
            .unwrap_or_else(|| vec![0; self.shards]);
        let previous_owner_offset = previous.as_ref().map_or(0, |view| view.owner_offset);
        let _owner_index_lock = lock_shared_checked(&self.owner_index_lock_path())?;
        let (new_frontier, frontier_offsets, mut changed_shards) =
            self.read_frontier_suffixes(&previous_frontier_offsets)?;
        let (owner_events, owner_offset) = self.read_owner_event_suffix(previous_owner_offset)?;
        if new_frontier.is_empty()
            && owner_events.is_empty()
            && let Some(view) = previous.as_ref()
        {
            return Ok(self.view_result(view));
        }
        let mut frontier_set: BTreeSet<String> = previous_frontier.into_iter().collect();
        frontier_set.extend(new_frontier);
        let frontier: Arc<BTreeSet<_>> = Arc::new(frontier_set);
        let owner_event_resources = owner_events.into_iter().collect::<BTreeSet<_>>();
        changed_shards.extend(
            owner_event_resources
                .iter()
                .map(|resource| self.shard(resource)),
        );
        let mut operations = Vec::new();
        let mut shard_offsets = previous_offsets.clone();
        if changed_shards.len() < 4 {
            for shard in changed_shards.iter().copied() {
                let offset = previous_offsets.get(shard).copied().unwrap_or(0);
                let (part, offset) = self.read_shard_suffix(shard, offset, frontier.as_ref())?;
                operations.extend(part);
                shard_offsets[shard] = offset;
            }
        } else {
            let mut handles = Vec::with_capacity(changed_shards.len());
            for shard in changed_shards.iter().copied() {
                let offset = previous_offsets.get(shard).copied().unwrap_or(0);
                let engine = self.clone();
                let frontier = Arc::clone(&frontier);
                handles.push(thread::spawn(move || {
                    (
                        shard,
                        engine.read_shard_suffix(shard, offset, frontier.as_ref()),
                    )
                }));
            }
            for handle in handles {
                let (shard, result) = handle
                    .join()
                    .map_err(|_| Error::new("view", "视图分片计算失败"))?;
                let (part, offset) = result?;
                operations.extend(part);
                shard_offsets[shard] = offset;
            }
        }
        let mut shard_operations = vec![Vec::new(); self.shards];
        for operation in operations {
            if frontier.contains(&operation.change) {
                shard_operations[self.shard(&operation.resource)].push(operation);
            }
        }
        let operation_shards = shard_operations
            .iter()
            .enumerate()
            .filter_map(|(shard, operations)| (!operations.is_empty()).then_some(shard))
            .collect::<BTreeSet<_>>();
        changed_shards.extend(operation_shards);
        let mut state_parts = previous_state_parts.clone();
        state_parts.resize(self.shards, String::new());
        let mut resource_count = previous.as_ref().map_or(0, |view| view.resource_count);
        let mut conflicts = previous
            .as_ref()
            .map_or_else(BTreeMap::new, |view| view.conflicts.clone());
        let mut owner_count = previous.as_ref().map_or(0, |view| view.owner_count);
        for shard in changed_shards.iter().copied() {
            let old = self.read_state_part(state_parts[shard].clone())?;
            let (old_resources, old_conflicts) = materialize_summary(&old.states, &old.owners);
            resource_count = resource_count.saturating_sub(old_resources);
            owner_count = owner_count.saturating_sub(old.owners.len());
            for resource in old_conflicts.keys() {
                conflicts.remove(resource);
            }
            let mut part = old;
            let mut owners_by_resource: BTreeMap<String, Option<Owner>> = BTreeMap::new();
            for operation in &shard_operations[shard] {
                let owner = match owners_by_resource.entry(operation.resource.clone()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let owner = self.read_owner_unlocked(&operation.resource)?;
                        entry.insert(owner.clone());
                        owner
                    }
                };
                if let Some(owner) = owner {
                    part.owners.insert(operation.resource.clone(), owner.owner);
                    let state = part.states.entry(operation.resource.clone()).or_default();
                    state.values.clear();
                    state.values.insert(operation.blob.clone());
                    state.latest = Some(operation.blob.clone());
                } else {
                    let state = part.states.entry(operation.resource.clone()).or_default();
                    state.values.insert(operation.blob.clone());
                    state.latest = Some(operation.blob.clone());
                }
            }
            for resource in owner_event_resources
                .iter()
                .filter(|resource| self.shard(resource) == shard)
            {
                match self.read_owner_unlocked(resource)? {
                    Some(owner) => {
                        part.owners.insert(resource.clone(), owner.owner);
                    }
                    None => {
                        part.owners.remove(resource);
                    }
                }
            }
            let (new_resources, new_conflicts) = materialize_summary(&part.states, &part.owners);
            resource_count += new_resources;
            owner_count += part.owners.len();
            conflicts.extend(new_conflicts);
            state_parts[shard] = self.write_state_part(&part)?;
        }
        let frontier: Vec<_> = frontier.iter().cloned().collect();
        let identity = json!({"frontier": frontier, "state_parts": state_parts});
        let id = digest(&serde_json::to_vec(&identity)?);
        let view = ViewFile {
            id: id.clone(),
            frontier,
            state_parts,
            resource_count,
            conflicts,
            owner_count,
            shard_offsets,
            frontier_offsets,
            owner_offset,
            generated: now(),
        };
        write_new_json(&self.root.join("views").join(format!("{id}.json")), &view)?;
        let _view_lock = lock_exclusive_checked(&self.root.join("view-locks/main.lock"))?;
        let published = match self.read_main_view()? {
            Some(current)
                if current.frontier.len() > view.frontier.len()
                    && view
                        .frontier
                        .iter()
                        .all(|change| current.frontier.contains(change)) =>
            {
                current
            }
            _ => {
                write_atomic(
                    &self.root.join("views").join("main.json"),
                    &serde_json::to_vec(&MainPointer {
                        view: view.id.clone(),
                    })?,
                    false,
                    false,
                )?;
                view
            }
        };
        Ok(self.view_result(&published))
    }

    pub fn status(&self) -> Result<Value> {
        let view = self.read_main_view()?;
        Ok(match view {
            Some(view) => {
                json!({"ok": true, "initialized": true, "view": view.id, "resources": view.resource_count, "conflicts": view.conflicts, "owners": view.owner_count})
            }
            None => {
                json!({"ok": true, "initialized": true, "view": null, "resources": 0, "conflicts": {}, "owners": 0})
            }
        })
    }

    fn view_result(&self, view: &ViewFile) -> Value {
        json!({
            "ok": true,
            "view": view.id,
            "frontier": view.frontier,
            "resources": view.resource_count,
            "conflicts": view.conflicts,
            "owners": view.owner_count,
            "shards": self.shards,
        })
    }

    fn read_state_part(&self, part_id: String) -> Result<StatePart> {
        if part_id.is_empty() {
            return Ok(StatePart::default());
        }
        read_json(
            &self
                .root
                .join("view-states")
                .join(format!("{part_id}.json")),
        )
    }

    fn write_state_part(&self, part: &StatePart) -> Result<String> {
        if part.states.is_empty() && part.owners.is_empty() {
            return Ok(String::new());
        }
        let bytes = serde_json::to_vec(part)?;
        let part_id = digest(&bytes);
        write_immutable(
            &self
                .root
                .join("view-states")
                .join(format!("{part_id}.json")),
            &bytes,
        )?;
        Ok(part_id)
    }

    fn read_shard_suffix(
        &self,
        shard: usize,
        offset: u64,
        visible: &BTreeSet<String>,
    ) -> Result<(Vec<Operation>, u64)> {
        let _lock = lock_shared_checked(&self.shard_lock(shard))?;
        let path = self.shard_log(shard);
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((Vec::new(), offset));
            }
            Err(error) => return Err(error.into()),
        };
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(offset))?;
        let mut result = Vec::new();
        let mut position = offset;
        while let Some((size, operation)) = frames::read_operation_frame(&mut reader)? {
            if !visible.contains(&operation.change) {
                break;
            }
            result.push(operation);
            position += size;
        }
        Ok((result, position))
    }

    pub(super) fn read_main_view(&self) -> Result<Option<ViewFile>> {
        let pointer_path = self.root.join("views").join("main.json");
        if !pointer_path.exists() {
            return Ok(None);
        }
        let pointer: MainPointer = read_json(&pointer_path)?;
        Ok(Some(read_json(
            &self
                .root
                .join("views")
                .join(format!("{}.json", pointer.view)),
        )?))
    }

    fn read_frontier_suffixes(
        &self,
        offsets: &[u64],
    ) -> Result<(Vec<String>, Vec<u64>, BTreeSet<usize>)> {
        let mut changes = Vec::new();
        let mut changed_shards = BTreeSet::new();
        let mut new_offsets = Vec::with_capacity(self.shards);
        for shard in 0..self.shards {
            let offset = offsets.get(shard).copied().unwrap_or(0);
            let _lock = lock_shared_checked(&self.frontier_lock(shard))?;
            let path = self.frontier_path(shard);
            let file = match File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    new_offsets.push(offset);
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let mut reader = BufReader::new(file);
            reader.seek(SeekFrom::Start(offset))?;
            let mut position = offset;
            let mut line = String::new();
            loop {
                line.clear();
                let count = reader.read_line(&mut line)?;
                if count == 0 {
                    break;
                }
                let record: FrontierRecord =
                    serde_json::from_str(line.trim_end_matches(['\r', '\n']))?;
                changes.push(record.change);
                changed_shards.extend(record.shards);
                position += count as u64;
            }
            new_offsets.push(position);
        }
        Ok((changes, new_offsets, changed_shards))
    }
}
