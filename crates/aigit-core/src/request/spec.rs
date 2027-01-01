//! Single parameter specification table and validator for all 12 kernel JSON requests.
//!
//! Every op declares its recognized top-level parameters with types, `expect`
//! keys with types, `with` values, whether it is a write, and whether it
//! executes under `queue.lock`. `request::check` validates all keys, nested
//! objects, and value types against this table before the center is opened so
//! `dispatch` argument readers are infallible.
use super::PROTOCOL;
use crate::error::{Error, Result, err};
use serde_json::{Value, json};

/// Allowed JSON type for one parameter in `REQUEST_SPECS` or a nested object.
/// All non-`expect` optional fields treat JSON `null` as omitted.
#[derive(Clone, Copy)]
pub(super) enum Ty {
    Str,
    Int,
    Bool,
    /// `string[]` (all elements must be strings).
    StrList,
    /// `array` (element types handled per-item by the op, e.g. `changes.ids`).
    Array,
    /// `string | bool` (`verdict.infra`).
    StrOrBool,
    /// Nested JSON object with a fixed allowlist of typed fields.
    Object(&'static [(&'static str, Ty)]),
    /// `expect` object validated against `RequestSpec.expect`.
    Expect,
    /// `with` string list validated against `RequestSpec.with`.
    With,
}

/// Allowed JSON type for one key inside `expect`.
#[derive(Clone, Copy)]
pub(super) enum ExpectTy {
    /// Non-null string (`enqueue` `to` / `advance` `expect.main`).
    Str,
    /// String or `null` (`publish` `expect.latest`, `cancel` `expect.version`).
    StrOrNull,
    /// Exact observed land row, or no row at all.
    QueueOrNull,
    /// Non-null boolean (`close` `expect.queued`).
    Bool,
}

/// Allowed keys and types inside `op: "changes"`'s nested `events` object.
pub(super) const CHANGES_EVENTS_PARAMS: &[(&str, Ty)] = &[
    ("since", Ty::Int),
    ("limit", Ty::Int),
    ("kinds", Ty::StrList),
    ("exclude", Ty::StrList),
    ("on_disk", Ty::Bool),
];

/// Allowed keys and types inside `op: "publish"`'s nested `dir` object.
pub(super) const PUBLISH_DIR_PARAMS: &[(&str, Ty)] = &[
    ("machine", Ty::Str),
    ("path", Ty::Str),
    ("git_dir", Ty::Str),
    ("id", Ty::Str),
];

/// Allowed keys and types inside nested `who` objects (`enqueue`, `advance`).
pub(super) const WHO_PARAMS: &[(&str, Ty)] = &[
    ("name", Ty::Str),
    ("email", Ty::Str),
    ("machine", Ty::Str),
    ("machine_id", Ty::Str),
    ("agent", Ty::Str),
];

/// Static contract for one kernel JSON request `op`.
pub(super) struct RequestSpec {
    pub op: &'static str,
    pub is_write: bool,
    pub queue_lock: bool,
    pub params: &'static [(&'static str, Ty)],
    pub expect: &'static [(&'static str, ExpectTy)],
    pub with: &'static [&'static str],
}

/// Complete allowlist and type table for all 12 kernel JSON requests.
pub(super) const REQUEST_SPECS: &[RequestSpec] = &[
    RequestSpec {
        op: "main",
        is_write: false,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("on_disk", Ty::Bool),
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "changes",
        is_write: false,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("ids", Ty::Array),
            ("open", Ty::Bool),
            ("all", Ty::Bool),
            ("attached", Ty::Bool),
            ("dir_id", Ty::Str),
            ("heads", Ty::StrList),
            ("with", Ty::With),
            ("events", Ty::Object(CHANGES_EVENTS_PARAMS)),
            ("on_disk", Ty::Bool),
        ],
        expect: &[],
        with: &["versions", "conflicts", "landings", "queue", "dir"],
    },
    RequestSpec {
        op: "events",
        is_write: false,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("since", Ty::Int),
            ("change", Ty::Str),
            ("limit", Ty::Int),
            ("wait_ms", Ty::Int),
            ("kinds", Ty::StrList),
            ("exclude", Ty::StrList),
            ("on_disk", Ty::Bool),
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "queue",
        is_write: false,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("all", Ty::Bool),
            ("entry", Ty::Int),
            ("on_disk", Ty::Bool),
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "merge",
        is_write: false,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("change", Ty::Str),
            ("version", Ty::Str),
            ("tree", Ty::Str),
            ("base", Ty::Str),
            ("theirs", Ty::Str),
            ("on_disk", Ty::Bool),
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "publish",
        is_write: true,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("change", Ty::Str),
            ("commit", Ty::Str),
            ("title", Ty::Str),
            ("dir", Ty::Object(PUBLISH_DIR_PARAMS)),
            ("head", Ty::Str),
            ("expect", Ty::Expect),
        ],
        expect: &[("latest", ExpectTy::StrOrNull)],
        with: &[],
    },
    RequestSpec {
        op: "close",
        is_write: true,
        queue_lock: true,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("change", Ty::Str),
            ("reason", Ty::Str),
            ("expect", Ty::Expect),
        ],
        expect: &[("queued", ExpectTy::Bool)],
        with: &[],
    },
    RequestSpec {
        op: "enqueue",
        is_write: true,
        queue_lock: true,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("change", Ty::Str),
            ("version", Ty::Str),
            ("revert", Ty::Str),
            ("to", Ty::Str),
            ("message", Ty::Str),
            ("files", Ty::Int),
            ("who", Ty::Object(WHO_PARAMS)),
            ("expect", Ty::Expect),
        ],
        expect: &[("main", ExpectTy::Str), ("queue", ExpectTy::QueueOrNull)],
        with: &[],
    },
    RequestSpec {
        op: "cancel",
        is_write: true,
        queue_lock: true,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("entry", Ty::Int),
            ("expect", Ty::Expect),
        ],
        expect: &[("version", ExpectTy::StrOrNull)],
        with: &[],
    },
    RequestSpec {
        op: "verdict",
        is_write: true,
        queue_lock: true,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("by", Ty::Str),
            ("commit", Ty::Str),
            ("decision", Ty::Str),
            ("message", Ty::Str),
            ("paths", Ty::StrList),
            ("auto", Ty::Bool),
            ("infra", Ty::StrOrBool),
            ("expect", Ty::Expect),
        ],
        expect: &[],
        with: &[],
    },
    RequestSpec {
        op: "advance",
        is_write: true,
        queue_lock: true,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("commit", Ty::Str),
            ("expect", Ty::Expect),
            ("merge", Ty::Bool),
            ("shared", Ty::Bool),
            ("message", Ty::Str),
            ("who", Ty::Object(WHO_PARAMS)),
        ],
        expect: &[("main", ExpectTy::Str)],
        with: &[],
    },
    RequestSpec {
        op: "connect",
        is_write: true,
        queue_lock: false,
        params: &[
            ("op", Ty::Str),
            ("protocol", Ty::Int),
            ("dir", Ty::Str),
            ("dir_id", Ty::Str),
            ("branch", Ty::Str),
            ("expect", Ty::Expect),
        ],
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

/// Validate `protocol`, `op`, recognized top-level keys, nested object keys
/// (`publish.dir`, `changes.events`, `who`, `expect`), `with` values, and every
/// parameter's JSON type against `REQUEST_SPECS`.
pub(super) fn check_req(req: &Value) -> Result<&'static RequestSpec> {
    let Some(obj) = req.as_object() else {
        return err("usage", "请求要是一个 JSON 对象");
    };
    check_protocol(req)?;
    let op = match obj.get("op") {
        None | Some(Value::Null) => return err("usage", "请求缺少字段 op"),
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return err("usage", "请求的 op 要是字符串"),
    };
    let Some(spec) = REQUEST_SPECS.iter().find(|s| s.op == op) else {
        return err("usage", format!("不认识的请求：{op}"));
    };
    for (key, val) in obj {
        let Some((_, ty)) = spec.params.iter().find(|(k, _)| *k == key.as_str()) else {
            return err("usage", format!("{op} 请求没有这个参数：{key}"));
        };
        check_typed(spec, key, val, *ty)?;
    }
    Ok(spec)
}

fn check_typed(spec: &RequestSpec, path: &str, val: &Value, ty: Ty) -> Result<()> {
    if val.is_null() {
        return Ok(());
    }
    match ty {
        Ty::Str => {
            if !val.is_string() {
                return err("usage", format!("请求的 {path} 要是字符串"));
            }
        }
        Ty::Int => {
            let Some(value) = val.as_i64() else {
                return err("usage", format!("请求的 {path} 要是整数"));
            };
            if path == "wait_ms" && value < 0 {
                return err("usage", "请求的 wait_ms 要是非负整数");
            }
        }
        Ty::Bool => {
            if !val.is_boolean() {
                return err("usage", format!("请求的 {path} 要是布尔值"));
            }
        }
        Ty::StrList => {
            if !val
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            {
                return err("usage", format!("请求的 {path} 要是字符串列表"));
            }
        }
        Ty::Array => {
            if !val.is_array() {
                return err("usage", format!("请求的 {path} 要是列表"));
            }
        }
        Ty::StrOrBool => {
            if !val.is_string() && !val.is_boolean() {
                return err("usage", format!("请求的 {path} 要是字符串或布尔值"));
            }
        }
        Ty::Object(fields) => {
            let Some(map) = val.as_object() else {
                return err("usage", format!("请求的 {path} 要是一个 JSON 对象"));
            };
            for (k, v) in map {
                let Some((_, child_ty)) = fields.iter().find(|(name, _)| *name == k.as_str())
                else {
                    return err("usage", format!("{}.{path} 没有这个参数：{k}", spec.op));
                };
                check_typed(spec, &format!("{path}.{k}"), v, *child_ty)?;
            }
        }
        Ty::Expect => check_expect(val, spec.expect)?,
        Ty::With => check_with(val, spec.with)?,
    }
    Ok(())
}

fn check_expect(val: &Value, allowed: &[(&str, ExpectTy)]) -> Result<()> {
    let Some(map) = val.as_object() else {
        return err("usage", "请求的 expect 要是一个 JSON 对象");
    };
    for (key, v) in map {
        let Some((_, ty)) = allowed.iter().find(|(k, _)| *k == key.as_str()) else {
            let text = if allowed.is_empty() {
                format!("这个请求不支持 expect.{key}")
            } else {
                let names: Vec<&str> = allowed.iter().map(|(k, _)| *k).collect();
                format!(
                    "这个请求的 expect 不认字段 {key}（只认 {}）",
                    names.join("、")
                )
            };
            return err("usage", text);
        };
        match ty {
            ExpectTy::Str if !v.is_string() => {
                return err("usage", format!("请求的 expect.{key} 要是字符串"));
            }
            ExpectTy::StrOrNull if !v.is_string() && !v.is_null() => {
                return err("usage", format!("请求的 expect.{key} 要是字符串或 null"));
            }
            ExpectTy::QueueOrNull if !v.is_null() => {
                if !v.as_object().is_some_and(|m| m.len() == 3)
                    || !v["entry"].as_i64().is_some_and(|n| n > 0)
                    || !v["version"].as_str().is_some_and(|s| !s.is_empty())
                    || !matches!(
                        v["state"].as_str(),
                        Some("queued" | "waiting" | "rejected" | "canceled" | "noop" | "landed")
                    )
                {
                    return err(
                        "usage",
                        "expect.queue 要是 null，或只含 entry、version 和 state 的条目",
                    );
                }
            }
            ExpectTy::Bool if !v.is_boolean() => {
                return err("usage", format!("请求的 expect.{key} 要是布尔值"));
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_with(val: &Value, allowed: &[&str]) -> Result<()> {
    let Some(arr) = val.as_array() else {
        return err("usage", "请求的 with 要是字符串列表");
    };
    for item in arr {
        let Some(name) = item.as_str() else {
            return err("usage", "请求的 with 里要写字符串");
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
