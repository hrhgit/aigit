//! Single parameter specification table and validator for all 12 kernel JSON requests.
//!
//! Every op declares its recognized top-level parameters, `expect` keys, `with`
//! keys, whether it is a write, and whether it executes under `queue.lock`.
//! `request::check` validates against this table before the center is opened.
use super::PROTOCOL;
use super::expect::Expect;
use crate::error::{Error, Result, err};
use serde_json::{Value, json};

/// Allowed keys inside `op: "changes"`'s nested `events` object.
pub(super) const CHANGES_EVENTS_PARAMS: &[&str] =
    &["since", "limit", "kinds", "exclude", "on_disk"];

/// Static contract for one kernel JSON request `op`.
pub(super) struct RequestSpec {
    pub op: &'static str,
    pub is_write: bool,
    pub queue_lock: bool,
    pub params: &'static [&'static str],
    pub expect: &'static [&'static str],
    pub with: &'static [&'static str],
}

/// Complete allowlist table for all 12 kernel JSON requests.
pub(super) const REQUEST_SPECS: &[RequestSpec] = &[
    RequestSpec {
        op: "main",
        is_write: false,
        queue_lock: false,
        params: &["op", "protocol", "on_disk"],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "changes",
        is_write: false,
        queue_lock: false,
        params: &[
            "op", "protocol", "ids", "open", "all", "attached", "dir_id", "heads", "with",
            "events", "on_disk",
        ],
        expect: &[],
        with: &["versions", "conflicts", "landings", "queue", "dir"],
    },
    RequestSpec {
        op: "events",
        is_write: false,
        queue_lock: false,
        params: &[
            "op", "protocol", "since", "change", "limit", "kinds", "exclude", "on_disk",
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "queue",
        is_write: false,
        queue_lock: false,
        params: &["op", "protocol", "all", "entry", "on_disk"],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "merge",
        is_write: false,
        queue_lock: false,
        params: &[
            "op", "protocol", "change", "tree", "base", "theirs", "on_disk",
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "publish",
        is_write: true,
        queue_lock: false,
        params: &[
            "op", "protocol", "change", "commit", "title", "dir", "head", "expect",
        ],
        expect: &["latest"],
        with: &[],
    },
    RequestSpec {
        op: "close",
        is_write: true,
        queue_lock: true,
        params: &["op", "protocol", "change", "reason", "expect"],
        expect: &["queued"],
        with: &[],
    },
    RequestSpec {
        op: "enqueue",
        is_write: true,
        queue_lock: true,
        params: &[
            "op", "protocol", "change", "version", "revert", "to", "message", "files", "who",
            "expect",
        ],
        expect: &["main"],
        with: &[],
    },
    RequestSpec {
        op: "cancel",
        is_write: true,
        queue_lock: true,
        params: &["op", "protocol", "entry", "expect"],
        expect: &["version"],
        with: &[],
    },
    RequestSpec {
        op: "verdict",
        is_write: true,
        queue_lock: true,
        params: &[
            "op", "protocol", "by", "commit", "decision", "message", "paths", "auto", "infra",
            "expect",
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "advance",
        is_write: true,
        queue_lock: true,
        params: &[
            "op", "protocol", "commit", "expect", "merge", "message", "who",
        ],
        expect: &["main"],
        with: &[],
    },
    RequestSpec {
        op: "connect",
        is_write: true,
        queue_lock: false,
        params: &["op", "protocol", "dir", "dir_id", "branch", "expect"],
        expect: &[],
        with: &[],
    },
];

fn check_protocol(req: &Value) -> Result<()> {
    let written = match req.get("protocol") {
        None => 1,
        Some(v) if v.is_i64() || v.is_u64() => v.as_i64().unwrap_or(i64::MAX),
        Some(_) => return err("usage", "请求的 protocol 要是整数"),
    };
    if written != PROTOCOL {
        let said = req.get("protocol").cloned().unwrap_or_else(|| json!(1));
        let text = format!(
            "这个请求是按第 {said} 版的格式写的，这个中心只认第 {PROTOCOL} 版：升级中心的 aigit，或者按第 {PROTOCOL} 版写"
        );
        let data = json!({"protocol": said, "oldest": PROTOCOL, "newest": PROTOCOL});
        return Err(Error::new("protocol", text).with(data));
    }
    Ok(())
}

/// Validate `protocol`, `op`, recognized top-level keys, `expect` keys, `with`
/// keys, and nested `changes.events` keys against `REQUEST_SPECS`.
pub(super) fn check_req(req: &Value) -> Result<&'static RequestSpec> {
    check_protocol(req)?;
    let Some(obj) = req.as_object() else {
        return err("usage", "请求要是一个 JSON 对象");
    };
    let op = match obj.get("op") {
        Some(Value::String(s)) => s.as_str(),
        _ => return err("usage", "请求缺少字段 op"),
    };
    let Some(spec) = REQUEST_SPECS.iter().find(|s| s.op == op) else {
        return err("usage", format!("不认识的请求：{op}"));
    };
    for key in obj.keys() {
        if !spec.params.contains(&key.as_str()) {
            return err("usage", format!("{op} 请求没有这个参数：{key}"));
        }
    }
    if spec.params.contains(&"on_disk")
        && let Some(v) = obj.get("on_disk")
        && !v.is_null()
        && !v.is_boolean()
    {
        return err("usage", "请求的 on_disk 要是布尔值");
    }
    if spec.params.contains(&"expect") {
        Expect::from_request(req, spec.expect)?;
    }
    if !spec.with.is_empty()
        && let Some(with_val) = obj.get("with")
    {
        check_with(with_val, spec.with)?;
    }
    if spec.op == "changes"
        && let Some(ev) = obj.get("events")
        && let Some(ev_obj) = ev.as_object()
    {
        for key in ev_obj.keys() {
            if !CHANGES_EVENTS_PARAMS.contains(&key.as_str()) {
                return err("usage", format!("changes.events 没有这个参数：{key}"));
            }
        }
    }
    Ok(spec)
}

fn check_with(val: &Value, allowed: &[&str]) -> Result<()> {
    let arr = match val {
        Value::Null => return Ok(()),
        Value::Array(arr) => arr,
        _ => return err("usage", "请求的 with 要是字符串列表"),
    };
    for item in arr {
        let Some(name) = item.as_str() else {
            return err("usage", "with 里要写字符串");
        };
        if !allowed.contains(&name) {
            return err(
                "usage",
                format!("with 不认识 {name}（只认 {}）", allowed.join("、")),
            );
        }
    }
    Ok(())
}
