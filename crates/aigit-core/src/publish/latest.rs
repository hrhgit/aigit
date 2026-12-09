//! `latest`: the newest version of many changes in one read, like
//! `git cat-file --batch`. What plugins that look at every change ask,
//! instead of one `show` each.
use super::query::{
    change_from_row, conflicts_of, last_landed_of, resolve, version_from_row, with_opened,
};
use crate::error::{Result, err};
use crate::names::Who;
use crate::queue;
use crate::store::{Store, column, meta_get, origin_json};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Value, json};

/// The most ids one `latest` request takes.
pub const LATEST_MAX: usize = 1000;

/// What a `latest` request asks for: the changes named in `ids`, or every
/// open change (`open`); with `conflicts`, what each is in conflict with;
/// with `queue`, each change's `queue` (`last_entry`) and `last_landed`.
pub struct LatestAsk {
    /// `None`: every open change.
    ids: Option<Vec<Value>>,
    conflicts: bool,
    queue: bool,
}

impl LatestAsk {
    /// Read from a request. `ids` (a list of at most `LATEST_MAX`) or
    /// `open: true`, one of the two.
    pub fn of(req: &Value) -> Result<Self> {
        let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
        let open = flag("open");
        let ids = match req.get("ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(ids)) => Some(ids.clone()),
            Some(_) => return err("usage", "请求的 ids 要是改动号的列表"),
        };
        match (&ids, open) {
            (None, false) => return err("usage", "请求要写 ids（改动号的列表）或者 open: true"),
            (Some(_), true) => return err("usage", "ids 和 open: true 只能写一个"),
            _ => {}
        }
        if let Some(ids) = &ids
            && ids.len() > LATEST_MAX
        {
            let text = format!("一次最多问 {LATEST_MAX} 个改动，这次是 {} 个", ids.len());
            return err("usage", text);
        }
        Ok(Self {
            ids,
            conflicts: flag("conflicts"),
            queue: flag("queue"),
        })
    }
}

/// The newest version of each change asked for, in the order asked (open
/// changes: oldest first), one item per id; an id that names no change is
/// said so in its own item (`ok` false, `error`, `message`) without failing
/// the others. An item that is found has what `show` has of it but the
/// history: `change` (with `opened_seq`), `version` (the newest),
/// `versions` (how many), `dir`; and `latest_landed` (the newest version
/// is on main and not reverted), `first_base` (the base of its first
/// version), and with `conflicts` asked, `conflicts` as `status` has them.
/// `main` is main as all of them were read: one read, one moment.
pub fn latest(store: &Store, ask: &LatestAsk) -> Result<Value> {
    let tx = store
        .db
        .is_autocommit()
        .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
        .transpose()?;
    let db: &Connection = tx.as_deref().unwrap_or(&store.db);
    let main = meta_get(db, "last_main")?;
    let ids = match &ask.ids {
        Some(ids) => ids.clone(),
        None => {
            let sql = "SELECT id FROM changes WHERE state='open' ORDER BY created, id";
            let open = column::<String>(db, sql, [])?;
            open.into_iter().map(Value::String).collect()
        }
    };
    let mut items = Vec::with_capacity(ids.len());
    for id in &ids {
        items.push(item(db, id, ask.conflicts, ask.queue)?);
    }
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(json!({"changes": items, "main": main}))
}

/// One item of `latest`, for the id asked.
fn item(db: &Connection, id: &Value, conflicts: bool, include_queue: bool) -> Result<Value> {
    let found = match id.as_str() {
        Some(text) => resolve(db, text),
        None => err("usage", "ids 里要写字符串"),
    };
    let change = match found {
        Ok(change) => change,
        Err(e) => return Ok(json!({"id": id, "ok": false, "error": e.code, "message": e.message})),
    };
    let sql = "SELECT c.id, c.title, c.name, c.state, c.created, c.closed, c.close_reason,
                      o.machine, o.path, o.git_dir, o.dir_id,
                      (SELECT COUNT(*) FROM versions WHERE change_id=c.id),
                      v.commit_sha, v.change_id, v.seq, v.tree, v.base, v.name, v.email,
                      v.title, v.labels, v.created, v.machine, v.machine_id, v.agent, v.head,
                      EXISTS(SELECT 1 FROM landings l
                             WHERE l.change_id=c.id AND l.version=v.commit_sha
                               AND NOT EXISTS(SELECT 1 FROM reverted r
                                              WHERE r.landing=l.main_commit)),
                      (SELECT base FROM versions WHERE change_id=c.id ORDER BY seq LIMIT 1)
               FROM changes c
               LEFT JOIN origins o ON o.change_id=c.id
               LEFT JOIN versions v ON v.change_id=c.id
                 AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
               WHERE c.id=?1";
    let row = db
        .prepare_cached(sql)?
        .query_row([&change], |r| {
            let dir = origin_json(r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?);
            let count: i64 = r.get(11)?;
            let has_version = r.get::<_, Option<String>>(12)?.is_some();
            let ver = if has_version {
                Some(version_from_row(r, 12)?)
            } else {
                None
            };
            let name: String = r.get(2)?;
            let who = match &ver {
                Some(v) => v.who.clone(),
                None => Who {
                    name,
                    ..Who::default()
                }
                .to_json(),
            };
            let change_val = change_from_row(r, who)?;
            Ok(json!({
                "id": id, "ok": true,
                "change": change_val,
                "version": ver.map(|v| v.json),
                "versions": count,
                "dir": dir,
                "latest_landed": r.get::<_, bool>(26)?,
                "first_base": r.get::<_, Option<String>>(27)?,
            }))
        })
        .optional()?;
    let Some(mut item) = row else {
        return Ok(json!({
            "id": id, "ok": true, "change": Value::Null,
            "version": Value::Null, "versions": 0, "dir": Value::Null,
            "latest_landed": false, "first_base": Value::Null,
        }));
    };
    item["change"] = with_opened(db, item["change"].take())?;
    if conflicts {
        item["conflicts"] = json!(conflicts_of(db, &change)?);
    }
    if include_queue {
        let last_entry = queue::last_entry(db, &change)?;
        let last_entry_state = last_entry
            .as_ref()
            .and_then(|e| e["state"].as_str())
            .map(str::to_string);
        item["queue"] = json!(last_entry);
        item["last_entry_state"] = json!(last_entry_state);
        item["last_landed"] = last_landed_of(db, &change)?;
    }
    Ok(item)
}
