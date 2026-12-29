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
            let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            let mut cards = Cards::load(root)?;
            load(root, &mut cards)?;
            cards.finish_manual(root, work)?;
            assign::follow(root, &mut cards)?;
            cards.settle(root)?;
            let history = History::read(work);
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
            let result = publish(git, &cards, &history)?;
            drop(lock);
            assign::notify(git, work, &cards, &dropped)?;
            result
        }
        "receive" => {
            let received = receive(git, &root.join("received"), &request.sources);
            if let Some(me) = &request.machine {
                assign::exchange(git, work, root, me)?;
            }
            received?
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
            let mut row = history.detail(card);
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
            for key in ["requests", "reply", "turns_available", "machine"] {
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
    let mail = relay::Outbox::read(&git.data_dir.join("card"))?.snapshot();
    let bytes = serde_json::to_vec(&json!({"format":FORMAT,"cards":rows,"relay":mail}))?;
    let oid = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?
        .checked(|| "写任务卡事实".into())?
        .text();
    let changed = git.read_ref(REF)?.as_deref() != Some(&oid);
    if changed {
        git.update_ref(REF, &oid)?
    }
    Ok(json!({"oid":oid,"changed":changed,"count":rows.len()}))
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

fn parse(bytes: &[u8], machine: &str) -> Result<(Vec<Card>, relay::Mail)> {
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
    Ok((rows, mail))
}

// 同一机器的旧快照也属于旧数据。替换和注销都先核对磁盘格式。
fn check_snapshot(path: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct Header {
        format: u32,
    }
    if path.try_exists()? && serde_json::from_slice::<Header>(&fs::read(path)?)?.format != FORMAT {
        return err(
            "format",
            format!("任务卡快照需要格式 {FORMAT}，已保留 {}", path.display()),
        );
    }
    Ok(())
}

fn receive(git: &Git, dir: &Path, sources: &BTreeMap<String, String>) -> Result<Value> {
    fs::create_dir_all(dir)?;
    let mut errors = vec![];
    for (machine, oid) in sources {
        if machine.len() != 32 || !machine.bytes().all(|b| b.is_ascii_hexdigit()) {
            return err("machine", "机器号有误");
        }
        let result = (|| -> Result<()> {
            let data = git.checked(&["cat-file", "blob", oid])?.stdout;
            parse(&data, machine)?;
            let path = dir.join(format!("{machine}.json"));
            check_snapshot(&path)?;
            fsutil::write_atomic(&path, &data, false, false)?;
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(json!({"machine":machine,"error":error.code,"text":error.message}))
        }
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
            && !sources.contains_key(id)
        {
            match check_snapshot(&path) {
                Ok(()) => fs::remove_file(path)?,
                Err(error) => {
                    errors.push(json!({"machine":id,"error":error.code,"text":error.message}))
                }
            }
        }
    }
    Ok(json!({"sources":sources.len(),"peer_errors":errors}))
}

pub fn load(root: &Path, cards: &mut Cards) -> Result<()> {
    cards.outgoing = relay::Outbox::read(root)?;
    let dir = root.join("received");
    if !dir.exists() {
        return Ok(());
    }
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
            Ok((rows, mail)) => {
                cards.items.extend(rows);
                cards.mail.insert(id.to_string(), mail);
            }
            Err(error) => {
                let report = format!("{id}：{error}");
                eprintln!("{report}");
                cards.errors.push(report);
            }
        }
    }
    Ok(())
}
