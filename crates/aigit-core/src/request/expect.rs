//! Unified conditional-write expectations (`expect` object on write requests).
//!
//! Every write request may carry an optional `expect` JSON object describing
//! what the caller last observed. Unknown keys are rejected with `usage`; a
//! mismatched condition aborts the write with error code `changed` and `data`
//! carrying the actual current value under the same key.
use crate::error::{Error, Result, err};
use serde_json::{Map, Value};

/// Validated `expect` object extracted from a write request.
/// Empty when the request omits `expect` or sets it to `null`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Expect<'a>(Option<&'a Map<String, Value>>);

impl<'a> Expect<'a> {
    /// Parse `req["expect"]`, verifying it is absent/`null` or a JSON object
    /// whose keys are all in `allowed`. Non-objects or unknown keys return `usage`.
    pub(crate) fn from_request(req: &'a Value, allowed: &[&str]) -> Result<Self> {
        let map = match req.get("expect") {
            None | Some(Value::Null) => return Ok(Self(None)),
            Some(Value::Object(map)) => map,
            Some(_) => return err("usage", "请求的 expect 要是一个 JSON 对象"),
        };
        for key in map.keys() {
            if !allowed.contains(&key.as_str()) {
                let text = if allowed.is_empty() {
                    format!("这个请求不支持 expect.{key}")
                } else {
                    format!(
                        "这个请求的 expect 不认字段 {key}（只认 {}）",
                        allowed.join("、")
                    )
                };
                return err("usage", text);
            }
        }
        Ok(Self(Some(map)))
    }

    /// Raw value under `key`, if present in `expect`.
    pub(crate) fn get(&self, key: &str) -> Option<&'a Value> {
        self.0.and_then(|map| map.get(key))
    }

    /// Read a string-or-null expectation:
    /// - `Ok(None)` when `key` was omitted;
    /// - `Ok(Some(None))` when `expect.<key>` is `null`;
    /// - `Ok(Some(Some(s)))` when `expect.<key>` is a string;
    /// - `Err("usage")` otherwise.
    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<Option<&'a str>>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(Value::String(s)) => Ok(Some(Some(s.as_str()))),
            Some(_) => err("usage", format!("请求的 expect.{key} 要是字符串或 null")),
        }
    }

    /// Read a boolean expectation (`Ok(None)` when omitted, `Err("usage")` when non-bool).
    pub(crate) fn opt_bool(&self, key: &str) -> Result<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => err("usage", format!("请求的 expect.{key} 要是布尔值")),
        }
    }
}

/// Build the unified `changed` error when `expect.<key>` does not match `actual`.
pub(crate) fn changed(key: &str, actual: Value, message: impl Into<String>) -> Error {
    let mut data = Map::new();
    data.insert(key.to_string(), actual);
    Error::new("changed", message).with(Value::Object(data))
}
