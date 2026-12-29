//! Compact projection of change history. A repeated publish can move an open
//! change to a different directory without emitting a new version event. Get
//! those paths with the event cursor and fetch details only for changed IDs.
use super::{Change, Directory, History};
use aigit_plugin_kit::{Result, center::Stream, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    rc::Rc,
};

const FIELDS: &[&str] = &["dir", "versions", "landings"];
const EVENT_PAGE: usize = 1000;
const EVENTS: &[&str] = &[
    "opened",
    "version",
    "closed",
    "landed",
    "reverted",
    "main_advanced",
];

pub(crate) fn cached<T: DeserializeOwned>(git: &Git, name: &str) -> Option<T> {
    let bytes = fs::read(git.data_dir.join("card/cache").join(name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn save(git: &Git, name: &str, data: &impl Serialize) {
    let root = git.data_dir.join("card/cache");
    if let Ok(bytes) = serde_json::to_vec(data)
        && fs::create_dir_all(&root).is_ok()
    {
        let _ = fsutil::write_private_atomic(&root.join(name), &bytes, false, false);
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub(super) main: Option<String>,
    pub(super) last_event: i64,
    // 排队、提醒等无关事件只推进读取位置，不能让网页把所有卡再取一次。
    #[serde(default)]
    relevant_event: Option<i64>,
    pub(super) changes: Vec<Change>,
}

pub(crate) struct Probe {
    // 这段位置之间只有已核对过的无关事件，详单读到其中任一点都能接着用。
    relevant: i64,
    since: i64,
    head: Value,
    stream: Stream,
}

fn request(since: i64) -> Value {
    json!({"op":"changes", "open":true, "with":["dir"], "events":{"since":since, "kinds":EVENTS, "limit":EVENT_PAGE}})
}

fn open_paths(head: &Value) -> Result<BTreeMap<String, Option<Directory>>> {
    let mut paths = BTreeMap::new();
    for row in head["changes"]
        .as_array()
        .ok_or_else(|| aigit_plugin_kit::Error::new("protocol", "中心未返回开放改动"))?
    {
        paths.insert(
            serde_json::from_value(row["id"].clone())?,
            serde_json::from_value(row["dir"].clone())?,
        );
    }
    Ok(paths)
}

impl Probe {
    pub fn read(dir: &Path, relevant: i64, since: i64) -> Result<Self> {
        let mut stream = Stream::open(dir)?;
        let head = stream.ask(&request(since))?;
        Ok(Self {
            relevant,
            since,
            head,
            stream,
        })
    }

    pub fn unchanged_through(&self, revision: &str) -> Result<Option<i64>> {
        let end = serde_json::from_value::<i64>(self.head["last_event"].clone())?;
        if end < self.since || self.head["events"] != json!([]) {
            return Ok(None);
        }
        let paths = open_paths(&self.head)?;
        let digest = sha256_hex(&serde_json::to_vec(&(&self.head["main"], paths))?);
        Ok((digest == revision).then_some(end))
    }
}

impl History {
    pub(super) fn snapshot(&self, git: &Git, dir: &Path) -> Result<Rc<Snapshot>> {
        if let Some(snapshot) = self.snapshot.borrow().as_ref() {
            return Ok(Rc::clone(snapshot));
        }
        let snapshot = if let Some(mut probe) = self.probe.take() {
            Snapshot::read(git, |req| {
                if req["open"] == true
                    && req["events"]["since"]
                        .as_i64()
                        .is_some_and(|n| (probe.relevant..=probe.since).contains(&n))
                    && !probe.head.is_null()
                {
                    return Ok(probe.head.take());
                }
                probe.stream.ask(&req)
            })?
        } else {
            let mut stream = Stream::open(dir)?;
            Snapshot::read(git, |req| stream.ask(&req))?
        };
        let snapshot = Rc::new(snapshot);
        self.snapshot.replace(Some(Rc::clone(&snapshot)));
        Ok(snapshot)
    }

    pub fn changes_revision(&self, git: &Git, dir: &Path) -> Result<(i64, i64, String)> {
        let snapshot = self.snapshot(git, dir)?;
        let open = snapshot
            .changes
            .iter()
            .filter(|c| c.state == "open")
            .map(|c| (&c.id, &c.dir))
            .collect::<BTreeMap<_, _>>();
        Ok((
            snapshot.last_event,
            snapshot.relevant_event.unwrap_or(snapshot.last_event),
            sha256_hex(&serde_json::to_vec(&(&snapshot.main, open))?),
        ))
    }

    /// A record check or a write can itself publish a new version.
    pub fn invalidate_changes(&self) {
        self.snapshot.take();
        self.probe.take();
    }
}

impl Snapshot {
    fn read(git: &Git, mut ask: impl FnMut(Value) -> Result<Value>) -> Result<Self> {
        if let Some(mut snapshot) = cached::<Self>(git, "changes") {
            let previous = snapshot.last_event;
            if let Some(changed) = snapshot.update(&mut ask)? {
                if changed || previous != snapshot.last_event {
                    save(git, "changes", &snapshot);
                }
                return Ok(snapshot);
            }
        }
        // Cold start, a rewritten trunk, or a concurrent write between pages.
        // In each case a single kernel snapshot supplies a coherent baseline.
        let snapshot =
            serde_json::from_value(ask(json!({"op":"changes", "all":true, "with":FIELDS}))?)?;
        save(git, "changes", &snapshot);
        Ok(snapshot)
    }

    fn update(&mut self, ask: &mut impl FnMut(Value) -> Result<Value>) -> Result<Option<bool>> {
        let mut head = ask(request(self.last_event))?;
        let end = serde_json::from_value::<i64>(head["last_event"].take())?;
        let main: Option<String> = serde_json::from_value(head["main"].take())?;
        if end < self.last_event {
            return Ok(None);
        }
        let mut paths = open_paths(&head)?;
        let mut ids = BTreeSet::new();
        let mut changed = false;
        for change in self.changes.iter_mut().filter(|c| c.state == "open") {
            if let Some(dir) = paths.remove(&change.id) {
                if dir != change.dir {
                    change.dir = dir;
                    changed = true;
                }
            } else {
                ids.insert(change.id.clone());
            }
        }
        ids.extend(paths.into_keys());
        let mut cursor = self.last_event;
        let mut relevant = self.relevant_event.unwrap_or(cursor);
        while cursor < end {
            let events = serde_json::from_value::<Vec<Value>>(head["events"].take())?;
            let complete = events.len() < EVENT_PAGE;
            for event in events {
                relevant = event["seq"].as_i64().unwrap_or(end);
                if event["kind"] == "main_advanced" {
                    if event["data"]["rewritten"] == true
                        || event["data"]["from"] != json!(self.main)
                    {
                        return Ok(None);
                    }
                    self.main = serde_json::from_value(event["data"]["to"].clone())?;
                } else if let Some(id) = event["change"].as_str() {
                    ids.insert(id.to_owned());
                }
            }
            let next: i64 = serde_json::from_value(head["next"].take())?;
            if next > end || (!complete && next <= cursor) {
                return Ok(None);
            }
            // 同一快照中未满一页已包含全部匹配项，next 可能只到上一次落盘的位置。
            cursor = if complete { end } else { next };
            if cursor < end {
                head = ask(
                    json!({"op":"events", "since":cursor, "kinds":EVENTS, "limit":EVENT_PAGE}),
                )?;
            }
        }
        if self.main != main {
            return Ok(None);
        }
        self.last_event = end;
        self.relevant_event = Some(relevant);
        if ids.is_empty() {
            return Ok(Some(changed));
        }
        self.changes.retain(|c| !ids.contains(&c.id));
        // Kernel changes.ids accepts at most 1000 IDs per request.
        let ids: Vec<_> = ids.into_iter().collect();
        for page in ids.chunks(1000) {
            let mut answer = ask(json!({"op":"changes", "ids":page,"with":FIELDS}))?;
            if answer["last_event"] != end || answer["main"] != json!(main) {
                return Ok(None);
            }
            let rows: Vec<Change> = serde_json::from_value(answer["changes"].take())?;
            if !rows.iter().map(|c| &c.id).eq(page) {
                return Ok(None);
            }
            self.changes.extend(rows);
        }
        self.changes
            .sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        Ok(Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        serde_json::from_value(json!({"main":"base", "last_event":12,"changes":[
            {"id":"earlier","state":"closed","versions":[],"created":1},
            {"id":"active","state":"open","versions":[],"created":2,"dir":{"path":"old"}}
        ]}))
        .unwrap()
    }

    #[test]
    fn unchanged_event_cursor_needs_only_open_directories_even_when_moved() {
        let mut snapshot = snapshot();
        let mut calls = 0;
        for expected in [true, false] {
            let changed = snapshot
                .update(&mut |request| {
                    calls += 1;
                    assert_eq!(request["open"], true);
                    assert_eq!(request["with"], json!(["dir"]));
                    assert_eq!(request["events"]["since"], 12);
                    Ok(json!({"main":"base", "last_event":12,"next":12,"events":[],
                    "changes":[{"id":"active", "dir":{"path":"new"}}]}))
                })
                .unwrap();
            assert_eq!(changed, Some(expected));
        }
        assert_eq!(calls, 2);
        assert_eq!(
            snapshot.changes[1].dir.as_ref().unwrap().path.as_deref(),
            Some("new")
        );
    }

    #[test]
    fn queue_events_advance_the_cursor_without_expiring_card_data() {
        let mut snapshot = snapshot();
        let changed = snapshot
            .update(&mut |_| {
                Ok(json!({"main":"base","last_event":19,"next":12,
            "events":[],"changes":[{"id":"active","dir":{"path":"old"}}]}))
            })
            .unwrap();
        assert_eq!(changed, Some(false));
        assert_eq!(snapshot.last_event, 19);
        assert_eq!(snapshot.relevant_event, Some(12));
    }

    #[test]
    fn multiple_events_only_fetch_one_changed_id_and_reject_mixed_snapshots() {
        for last in [15, 16] {
            let mut snapshot = snapshot();
            let mut calls = 0;
            let updated = snapshot
                .update(&mut |request| {
                    calls += 1;
                    if request["open"] == true {
                        return Ok(
                            json!({"main":"next", "last_event":15,"next":15,"changes":[],"events":[
                                {"kind":"landed","change":"active"},
                                {"kind":"closed","change":"active"},
                                {"kind":"main_advanced","data":{"from":"base","to":"next"}}
                            ]}),
                        );
                    }
                    assert_eq!(request["ids"], json!(["active"]));
                    Ok(json!({"main":"next","last_event":last,"changes":[
                        {"id":"active","state":"closed","versions":[],"created":2}
                    ]}))
                })
                .unwrap();
            assert_eq!(calls, 2);
            assert_eq!(updated, (last == 15).then_some(true));
            if updated.is_some() {
                assert_eq!(snapshot.changes[0].id, "earlier");
                assert_eq!(snapshot.changes[1].state, "closed");
            }
        }
    }
}
