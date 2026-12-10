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
    /// Sections returned by `publish` and `close`.
    pub(crate) fn status_like() -> Self {
        Self {
            versions: false,
            conflicts: true,
            landings: true,
            queue: true,
            dir: false,
        }
    }

    fn parse(req: &Value) -> Self {
        let mut out = Self::default();
        if let Some(arr) = req.get("with").and_then(Value::as_array) {
            for item in arr {
                match item.as_str() {
                    Some("versions") => out.versions = true,
                    Some("conflicts") => out.conflicts = true,
                    Some("landings") => out.landings = true,
                    Some("queue") => out.queue = true,
                    Some("dir") => out.dir = true,
                    _ => unreachable!("spec validated with items"),
                }
            }
        }
        out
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
        Some(_) => unreachable!("spec validated {key} as bool|null"),
    }
}

fn parse_heads(req: &Value) -> Result<Option<Vec<String>>> {
    let Some(arr) = req.get("heads").and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().expect("spec validated heads as string[]");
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
    /// is required. Top-level, `with`, and `events` key allowlists and JSON
    /// types are already validated in `request::spec`.
    pub(crate) fn of(req: &Value) -> Result<Self> {
        let open = true_only_flag(req, "open")?;
        let all = true_only_flag(req, "all")?;
        let attached = true_only_flag(req, "attached")?;
        let ids = req.get("ids").and_then(Value::as_array).cloned();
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
        let with = With::parse(req);
        let top_on_disk = req.get("on_disk").and_then(Value::as_bool).unwrap_or(false);
        let events = req
            .get("events")
            .filter(|v| v.is_object())
            .map(|ask| EventsOpt {
                only: kinds(ask, "kinds"),
                skip: kinds(ask, "exclude"),
                raw: ask.clone(),
                top_on_disk,
            });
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
