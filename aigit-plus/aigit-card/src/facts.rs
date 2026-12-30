use crate::{
    assign,
    card::{Card, Cards, FORMAT},
    history::History,
    relay,
};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, now};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const REF: &str = "refs/aigit/facts/card";

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    op: String,
    machine: Option<String>,
    #[serde(default)]
    sources: BTreeMap<String, String>,
}

pub fn serve(git: &Git, work: &Path, root: &Path) -> Result<Value> {
    let request: Request = serde_json::from_reader(std::io::stdin().lock())?;
    if request.protocol != 1 {
        return err("protocol", "需要 multi-facts v1");
    }
    let result = match request.op.as_str() {
        "refresh" => {
            fs::create_dir_all(root)?;
            let history = History::read(git, work);
            let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            let mut cards = Cards::load(root)?;
            load(root, &mut cards)?;
            cards.finish_manual(root, work, &history)?;
            history.collect(git, work, &mut cards)?;
            let me = request.machine.clone().or_else(|| {
                aigit_plugin_kit::center::request(work, &json!({"op":"main"}))
                    .ok()
                    .and_then(|v| v["machine"].as_str().map(str::to_owned))
            });
            let dropped = if let Some(me) = me.as_deref() {
                relay::receive(git, work, root, &mut cards, me, &history)?.0
            } else {
                relay::acknowledge(root, &mut cards)?;
                vec![]
            };
            assign::follow(root, &mut cards)?;
            cards.settle(root, Some(&history))?;
            let result = publish(git, &cards, &history)?;
            drop(lock);
            assign::notify(git, work, &cards, &dropped)?;
            result
        }
        "receive" => {
            fs::create_dir_all(root)?;
            let received = receive(git, root, &request.sources)?;
            if let Some(me) = &request.machine {
                assign::exchange(git, work, root, me)?;
            }
            received
        }
        _ => return err("protocol", "需要 refresh 或 receive"),
    };
    Ok(json!({"ok":true,"protocol":1,"op":request.op,"result":result}))
}

fn limit(value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Some((end, _)) = s.char_indices().nth(1000) {
                s.truncate(end)
            }
        }
        Value::Array(a) => a.iter_mut().for_each(limit),
        Value::Object(o) => o.values_mut().for_each(limit),
        _ => {}
    }
}

pub fn publish(git: &Git, cards: &Cards, history: &History) -> Result<Value> {
    let cutoff = now() - 14 * 86400;
    let needed: BTreeSet<_> = cards
        .items
        .iter()
        .filter(|c| !c.closed())
        .flat_map(|c| c.plan.after.iter())
        .collect();
    let mut local = cards
        .items
        .iter()
        .filter(|c| {
            c.machine.is_none()
                && (!c.closed()
                    || c.plan.to.is_some()
                    || needed.contains(&c.id)
                    || c.last >= cutoff)
        })
        .collect::<Vec<_>>();
    local.sort_by_key(|c| (std::cmp::Reverse(c.last), std::cmp::Reverse(c.start), &c.id));
    let rows = local
        .into_iter()
        .map(|card| {
            let mut row = history.summary(card);
            if card.here() && !card.closed() {
                row["running"] = json!(
                    fsutil::probe_lock_busy(
                        &git.data_dir
                            .join("dispatch")
                            .join(format!("{}.lock", card.id))
                    )
                    .ok()
                );
            }
            let fields = row.as_object_mut().unwrap();
            for key in ["machine", "dispatch_revision"] {
                fields.remove(key);
            }
            fields
                .get_mut("actual")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .truncate(100);
            // 要在别的机器上做的卡，那边照它写提示，不能截断。
            if card.plan.to.is_none() {
                limit(&mut row);
            }
            row
        })
        .collect::<Vec<_>>();
    let mail = cards.outgoing.snapshot();
    let count = rows.len();
    let mut snapshot = json!({"format":FORMAT,"relay":mail,"session_append":true});
    snapshot["cards"] = Value::Array(rows);
    let sequence_file = git.data_dir.join("card/published-revision");
    let reserved: u64 = match fs::read(&sequence_file) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    let mut revision = reserved;
    if let Some(previous) = git.read_ref(REF)? {
        let bytes = git.checked(&["cat-file", "blob", &previous])?.stdout;
        let mut old: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let previous_revision = old
            .as_object_mut()
            .and_then(|fields| fields.remove("revision"))
            .and_then(|revision| revision.as_u64())
            .unwrap_or_default();
        revision = revision.max(previous_revision);
        if previous_revision > 0 && previous_revision == revision && old == snapshot {
            return Ok(json!({"oid":previous,"changed":false,"count":count}));
        }
    }
    let revision = revision
        .checked_add(1)
        .ok_or_else(|| Error::new("format", "任务卡快照序号已用尽"))?;
    snapshot["revision"] = json!(revision);
    let bytes = serde_json::to_vec(&snapshot)?;
    let oid = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?
        .checked(|| "写任务卡事实".into())?
        .text();
    // 先留序号。事实引用被替换或回退时也可以继续递增。
    fsutil::write_atomic(
        &sequence_file,
        &serde_json::to_vec(&revision)?,
        false,
        false,
    )?;
    git.update_ref(REF, &oid)?;
    Ok(json!({"oid":oid,"changed":true,"count":count}))
}

#[derive(Deserialize)]
struct Remote {
    #[serde(flatten)]
    card: Card,
    auto: bool,
    last: i64,
    actual: Vec<String>,
    actual_total: usize,
    landed: Vec<String>,
    live_landings: Vec<String>,
    pending: Vec<String>,
    result_from: Option<String>,
    running: Option<bool>,
}

struct Snapshot {
    session_append: bool,
    revision: u64,
    rows: Vec<Card>,
    mail: relay::Mail,
}

fn parse(bytes: &[u8], machine: &str) -> Result<Snapshot> {
    let mut snapshot: Value = serde_json::from_slice(bytes)?;
    if snapshot["format"] != FORMAT {
        return err("format", "不支持的任务卡事实格式");
    }
    let mail = if snapshot["relay"].is_null() {
        relay::Mail::default()
    } else {
        serde_json::from_value(snapshot["relay"].take())?
    };
    let rows = serde_json::from_value::<Vec<Remote>>(snapshot["cards"].take())?
        .into_iter()
        .map(|row| {
            let mut card = row.card;
            if card.format != FORMAT
                || card.id.len() != 8
                || !card.id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return err("format", "任务卡格式或卡号有误");
            }
            card.machine = Some(machine.into());
            card.auto = row.auto;
            card.last = row.last;
            card.running = row.running;
            card.actual = row.actual;
            card.actual_total = row.actual_total;
            card.landed = row.landed;
            card.live_landings = row.live_landings;
            card.pending = row.pending;
            card.from_reply = row.result_from.as_deref() == Some("reply");
            Ok(card)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Snapshot {
        session_append: snapshot["session_append"] == true,
        revision: snapshot["revision"].as_u64().unwrap_or_default(),
        rows,
        mail,
    })
}

// 缺席的来源也留下最后见过的事实，供下次核对快照顺序和执行去向。
fn receive(git: &Git, root: &Path, sources: &BTreeMap<String, String>) -> Result<Value> {
    if sources
        .keys()
        .any(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return err("machine", "机器号有误");
    }
    // Immutable blobs can be read together before taking the card lock. Keep
    // revision checks and replacement of the local copies under that lock.
    let ids: BTreeSet<_> = sources
        .values()
        .map(String::as_str)
        .filter(|oid| !oid.contains(['\r', '\n']))
        .collect();
    let ids: Vec<_> = ids.into_iter().collect();
    let data = aigit_plugin_kit::git::cat_file_batch_cmd(git.command(), &ids)?;
    let blobs: BTreeMap<_, _> = ids.into_iter().zip(data).collect();
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let dir = root.join("received");
    fs::create_dir_all(&dir)?;
    let mut errors = vec![];
    for (machine, oid) in sources {
        let result = (|| -> Result<()> {
            let data = blobs
                .get(oid.as_str())
                .and_then(Option::as_deref)
                .ok_or_else(|| Error::new("git", format!("找不到任务卡快照 {oid}")))?;
            let incoming = parse(data, machine)?;
            if incoming.revision == 0 {
                return err("format", "任务卡快照缺少有效的 revision");
            }
            let path = dir.join(format!("{machine}.json"));
            if path.try_exists()? {
                let previous = fs::read(&path)?;
                if previous == data {
                    return Ok(());
                }
                let current = parse(&previous, machine)?;
                if current.revision > 0 && incoming.revision <= current.revision {
                    return err("stale_snapshot", "任务卡快照早于或重复使用了已收到的版本号");
                }
            }
            fsutil::write_atomic(&path, data, false, false)?;
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(json!({"machine":machine,"error":error.code,"text":error.message}))
        }
    }
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(machine) = path.file_stem().and_then(|s| s.to_str())
            && !sources.contains_key(machine)
            && let Err(error) = fs::read(&path)
                .map_err(Error::from)
                .and_then(|bytes| parse(&bytes, machine))
        {
            errors.push(json!({"machine":machine,"error":error.code,"text":error.message}));
        }
    }
    let path = dir.join("present");
    let present = serde_json::to_vec(&sources.keys().collect::<Vec<_>>())?;
    if fs::read(&path).ok().as_deref() != Some(present.as_slice()) {
        fsutil::write_atomic(&path, &present, false, false)?;
    }
    Ok(json!({"sources":sources.len(),"peer_errors":errors}))
}

pub fn load(root: &Path, cards: &mut Cards) -> Result<()> {
    cards.outgoing = relay::Outbox::read(root)?;
    let dir = root.join("received");
    if !dir.exists() {
        return Ok(());
    }
    let present: Option<BTreeSet<String>> = match fs::read(dir.join("present")) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let id = path.file_stem().unwrap_or_default().to_string_lossy();
        match fs::read(&path)
            .map_err(Error::from)
            .and_then(|bytes| parse(&bytes, &id))
        {
            Ok(snapshot) => {
                if present
                    .as_ref()
                    .is_none_or(|present| present.contains(id.as_ref()))
                {
                    if snapshot.session_append {
                        cards.append_workers.insert(id.to_string());
                    }
                    cards.items.extend(snapshot.rows);
                    cards.mail.insert(id.to_string(), snapshot.mail);
                } else {
                    cards.items.extend(
                        snapshot
                            .rows
                            .into_iter()
                            .filter(|card| card.plan.to.is_some())
                            .map(|mut card| {
                                card.unavailable = true;
                                card.running = None;
                                card
                            }),
                    );
                }
            }
            Err(error) => {
                let report = format!("{id}：{error}");
                aigit_plugin_kit::warn!("{report}");
                cards.errors.push(report);
            }
        }
    }
    Ok(())
}
