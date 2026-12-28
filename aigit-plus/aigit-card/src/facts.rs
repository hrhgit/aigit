use crate::{
    assign,
    card::{Card, Cards},
    history::History,
};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, now};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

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
            let history = History::read(work);
            history.collect(git, work, &mut cards)?;
            let result = publish(git, &cards, &history)?;
            drop(lock);
            assign::notify(git, work, &cards)?;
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
    let mut local = cards
        .items
        .iter()
        .filter(|c| c.machine.is_none() && (!c.ended() || !c.auto && c.last >= cutoff))
        .collect::<Vec<_>>();
    local.sort_by_key(|c| (std::cmp::Reverse(c.last), std::cmp::Reverse(c.start), &c.id));
    let rows = local
        .into_iter()
        .take(200)
        .map(|card| {
            let mut row = history.detail(card);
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
            // 要在别的机器上开工的卡，那边照它写提示，不能截断。
            if !(card.queued() && card.plan.on.is_some()) {
                limit(&mut row);
            }
            row
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&json!({"format":1,"cards":rows}))?;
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
struct Snapshot {
    format: u32,
    cards: Vec<Remote>,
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
    pending: Vec<String>,
    result_from: Option<String>,
}

fn parse(bytes: &[u8], machine: &str) -> Result<Vec<Card>> {
    let snapshot: Snapshot = serde_json::from_slice(bytes)?;
    if snapshot.format != 1 {
        return err("format", "不支持的任务卡事实格式");
    }
    snapshot
        .cards
        .into_iter()
        .map(|row| {
            let mut card = row.card;
            if card.format != 1
                || card.id.len() != 8
                || !card.id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return err("format", "任务卡格式或卡号有误");
            }
            card.machine = Some(machine.into());
            card.auto = row.auto;
            card.last = row.last;
            card.actual = row.actual;
            card.actual_total = row.actual_total;
            card.landed = row.landed;
            card.pending = row.pending;
            card.from_reply = row.result_from.as_deref() == Some("reply");
            Ok(card)
        })
        .collect()
}

fn receive(git: &Git, dir: &Path, sources: &BTreeMap<String, String>) -> Result<Value> {
    fs::create_dir_all(dir)?;
    let mut errors = vec![];
    for (machine, oid) in sources {
        let result = (|| -> Result<()> {
            if machine.len() != 32 || !machine.bytes().all(|b| b.is_ascii_hexdigit()) {
                return err("machine", "机器号有误");
            }
            let data = git.checked(&["cat-file", "blob", oid])?.stdout;
            parse(&data, machine)?;
            fsutil::write_atomic(&dir.join(format!("{machine}.json")), &data, false, false)?;
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(format!("{machine}：{error}"))
        }
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(id) = path.file_stem().and_then(|s| s.to_str())
            && !sources.contains_key(id)
        {
            fs::remove_file(path)?;
        }
    }
    if !errors.is_empty() {
        return err("fact", errors.join("\n"));
    }
    Ok(json!({"sources":sources.len()}))
}

pub fn load(root: &Path, cards: &mut Cards) -> Result<()> {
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
            Ok(rows) => cards.items.extend(rows),
            Err(error) => {
                let report = format!("{id}：{error}");
                eprintln!("{report}");
                cards.errors.push(report);
            }
        }
    }
    Ok(())
}
