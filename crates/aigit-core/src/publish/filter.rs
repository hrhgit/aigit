//! Parsing and SQL filter building for `op: "changes"`.
use crate::error::{Result, err};
use crate::request::kinds;
use rusqlite::types::Value as SqlValue;
use serde_json::Value;
use std::collections::HashSet;

/// Maximum number of change ids accepted in one `ids` request.
pub(crate) const CHANGES_MAX: usize = 1000;
/// Maximum bind variables inlined into one `IN (...)` clause before chunking.
pub(crate) const HEADS_CHUNK: usize = 500;

const ALLOWED_KEYS: &[&str] = &[
    "op", "protocol", "ids", "open", "all", "attached", "dir_id", "heads", "with", "events",
    "on_disk",
];

/// Optional sections requested via `with`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct With {
    pub versions: bool,
    pub conflicts: bool,
    pub landings: bool,
    pub queue: bool,
    pub dir: bool,
}

impl With {
    /// Sections returned by `publish` and `close` (matching the former `status` scope).
    pub(crate) fn status_like() -> Self {
        Self {
            versions: false,
            conflicts: true,
            landings: true,
            queue: true,
            dir: false,
        }
    }

    fn parse(req: &Value) -> Result<Self> {
        let arr = match req.get("with") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Array(arr)) => arr,
            Some(_) => return err("usage", "请求的 with 要是字符串列表"),
        };
        let mut out = Self::default();
        for item in arr {
            let Some(name) = item.as_str() else {
                return err("usage", "with 里要写字符串");
            };
            match name {
                "versions" => out.versions = true,
                "conflicts" => out.conflicts = true,
                "landings" => out.landings = true,
                "queue" => out.queue = true,
                "dir" => out.dir = true,
                other => {
                    return err(
                        "usage",
                        format!(
                            "with 不认识 {other}（只认 versions、conflicts、landings、queue、dir）"
                        ),
                    );
                }
            }
        }
        Ok(out)
    }
}

pub(super) enum Select {
    Ids(Vec<Value>),
    Query { only_open: bool },
}

pub(super) struct EventsOpt {
    pub raw: Value,
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub top_on_disk: bool,
}

/// Additional SQL filters on `op: "changes"` (`attached`, `dir_id`, `heads`).
#[derive(Default)]
pub(super) struct ChangesFilter {
    pub attached: bool,
    pub dir_id: Option<String>,
    pub heads: Option<Vec<String>>,
}

impl ChangesFilter {
    pub(super) fn is_empty(&self) -> bool {
        !self.attached && self.dir_id.is_none() && self.heads.is_none()
    }
}

/// Validated parameters for `op: "changes"`.
pub(crate) struct ChangesAsk {
    pub(super) select: Select,
    pub(super) filter: ChangesFilter,
    pub(super) with: With,
    pub(super) events: Option<EventsOpt>,
}

fn true_only_flag(req: &Value, key: &str) -> Result<bool> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(true)) => Ok(true),
        Some(Value::Bool(false)) => err("usage", format!("changes 的 {key} 只认 true")),
        Some(_) => err("usage", format!("请求的 {key} 要是布尔值")),
    }
}

fn opt_flag(req: &Value, key: &str) -> Result<bool> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => err("usage", format!("请求的 {key} 要是布尔值")),
    }
}

fn parse_heads(req: &Value) -> Result<Option<Vec<String>>> {
    let arr = match req.get("heads") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(arr)) => arr,
        Some(_) => return err("usage", "请求的 heads 要是提交号的字符串列表"),
    };
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return err("usage", "请求的 heads 要是提交号的字符串列表");
        };
        if s.is_empty() {
            return err("usage", "请求的 heads 里不能有空字符串");
        }
        if seen.insert(s) {
            out.push(s.to_string());
        }
    }
    Ok(Some(out))
}

impl ChangesAsk {
    /// Parse `req`: at most one of `ids`, `open: true`, `all: true`; optional
    /// filters `attached: true`, `dir_id`, `heads` (combinable with each other
    /// and with scope selectors, meaning AND); at least one selector or filter
    /// is required; unknown keys are rejected with `usage`.
    pub(crate) fn of(req: &Value) -> Result<Self> {
        if let Some(obj) = req.as_object() {
            for key in obj.keys() {
                if !ALLOWED_KEYS.contains(&key.as_str()) {
                    return err("usage", format!("changes 请求没有这个参数：{key}"));
                }
            }
        }
        let open = true_only_flag(req, "open")?;
        let all = true_only_flag(req, "all")?;
        let attached = true_only_flag(req, "attached")?;
        let ids = match req.get("ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(ids)) => Some(ids.clone()),
            Some(_) => return err("usage", "请求的 ids 要是改动号的列表"),
        };
        let dir_id = match req.get("dir_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(_) => return err("usage", "请求的 dir_id 要是非空字符串"),
        };
        let heads = parse_heads(req)?;

        let scopes = usize::from(ids.is_some()) + usize::from(open) + usize::from(all);
        if scopes > 1 {
            return err("usage", "ids、open: true、all: true 只能写一个");
        }
        let filter = ChangesFilter {
            attached,
            dir_id,
            heads,
        };
        if scopes == 0 && filter.is_empty() {
            return err(
                "usage",
                "请求要写 ids、open: true、all: true 或筛选条件中的一个",
            );
        }
        let select = match ids {
            Some(ids) => {
                if ids.len() > CHANGES_MAX {
                    let text = format!("一次最多问 {CHANGES_MAX} 个改动，这次是 {} 个", ids.len());
                    return err("usage", text);
                }
                Select::Ids(ids)
            }
            None => Select::Query { only_open: open },
        };
        let with = With::parse(req)?;
        let top_on_disk = opt_flag(req, "on_disk")?;
        let events = match req.get("events") {
            None | Some(Value::Null) => None,
            Some(ask) if ask.is_object() => Some(EventsOpt {
                only: kinds(ask, "kinds")?,
                skip: kinds(ask, "exclude")?,
                raw: ask.clone(),
                top_on_disk,
            }),
            Some(_) => return err("usage", "请求的 events 要是一个 JSON 对象"),
        };
        Ok(Self {
            select,
            filter,
            with,
            events,
        })
    }
}

/// Build the SQL `WHERE ... [ORDER BY ...]` suffix and bound values for a
/// `changes` query. `inline_heads` / `id_subset` are mutually exclusive:
/// small `heads` lists inline a covering-index subquery, while large `heads`
/// lists pre-resolve matching `change_id`s in chunks and pass `id_subset`.
pub(super) fn build_where(
    exact_id: Option<&str>,
    only_open: bool,
    filter: &ChangesFilter,
    machine: Option<&str>,
    inline_heads: Option<&[String]>,
    id_subset: Option<&[String]>,
    ordered: bool,
) -> (String, Vec<SqlValue>) {
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    if let Some(id) = exact_id {
        conds.push("c.id=?".into());
        params.push(SqlValue::Text(id.to_string()));
    }
    if filter.attached {
        conds.push("c.attached=1".into());
        conds.push("c.machine=?".into());
        params.push(SqlValue::Text(
            machine.expect("machine_id for attached filter").to_string(),
        ));
        conds.push("c.state='open'".into());
    } else if only_open {
        conds.push("c.state='open'".into());
    }
    if let Some(dir_id) = filter.dir_id.as_deref() {
        conds.push("c.dir_id=?".into());
        params.push(SqlValue::Text(dir_id.to_string()));
    }
    if let Some(heads) = inline_heads {
        let marks = vec!["?"; heads.len()].join(",");
        if exact_id.is_some() {
            conds.push(format!(
                "EXISTS(SELECT 1 FROM versions vh WHERE vh.change_id=c.id AND vh.head IS NOT NULL AND vh.head IN ({marks}))"
            ));
        } else {
            conds.push(format!(
                "c.id IN (SELECT change_id FROM versions WHERE head IS NOT NULL AND head IN ({marks}))"
            ));
        }
        for h in heads {
            params.push(SqlValue::Text(h.clone()));
        }
    }
    if let Some(ids) = id_subset {
        let marks = vec!["?"; ids.len()].join(",");
        conds.push(format!("c.id IN ({marks})"));
        for id in ids {
            params.push(SqlValue::Text(id.clone()));
        }
    }
    let mut clause = String::new();
    if !conds.is_empty() {
        clause.push_str("WHERE ");
        clause.push_str(&conds.join(" AND "));
    }
    if ordered {
        if !clause.is_empty() {
            clause.push(' ');
        }
        clause.push_str("ORDER BY c.created, c.id");
    }
    (clause, params)
}
