//! Unified conditional-write expectations (`expect` object on write requests).
//!
//! Top-level type and key allowlist validation runs in `request::spec::check_req`;
//! readers here are infallible views over the validated object. A mismatched
//! condition aborts the write with error code `changed` and `data` carrying the
//! actual current value under the same key.
use crate::error::{Error, Result, err};
use serde_json::{Map, Value};

/// Validated `expect` object extracted from a write request.
/// Empty when the request omits `expect` or sets it to `null`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Expect<'a>(Option<&'a Map<String, Value>>);

impl<'a> Expect<'a> {
    /// View `req["expect"]` after `spec::check_req` has validated its shape and types.
    pub(crate) fn of(req: &'a Value) -> Self {
        Self(req.get("expect").and_then(Value::as_object))
    }

    /// Reject any key inside `expect` (used by `enqueue` `land`/`revert` modes,
    /// since `enqueue` permits `expect.main` only for `to`).
    pub(crate) fn reject_any(req: &'a Value) -> Result<()> {
        if let Some(map) = Self::of(req).0
            && let Some(key) = map.keys().next()
        {
            return err("usage", format!("这个请求不支持 expect.{key}"));
        }
        Ok(())
    }

    /// Raw value under `key`, if present in `expect`.
    pub(crate) fn get(&self, key: &str) -> Option<&'a Value> {
        self.0.and_then(|map| map.get(key))
    }

    /// Read a non-null string expectation (`None` when omitted).
    pub(crate) fn str(&self, key: &str) -> Option<&'a str> {
        let v = self.get(key)?;
        debug_assert!(v.is_string(), "spec must validate expect.{key} as string");
        v.as_str()
    }

    /// Read a string-or-null expectation:
    /// - `None` when `key` was omitted;
    /// - `Some(None)` when `expect.<key>` is `null`;
    /// - `Some(Some(s))` when `expect.<key>` is a string.
    pub(crate) fn opt_str(&self, key: &str) -> Option<Option<&'a str>> {
        let v = self.get(key)?;
        debug_assert!(
            v.is_null() || v.is_string(),
            "spec must validate expect.{key} as string|null"
        );
        Some(v.as_str())
    }

    /// Read a boolean expectation (`None` when omitted).
    pub(crate) fn opt_bool(&self, key: &str) -> Option<bool> {
        let v = self.get(key)?;
        debug_assert!(v.is_boolean(), "spec must validate expect.{key} as bool");
        v.as_bool()
    }
}

/// Build the unified `changed` error when `expect.<key>` does not match `actual`.
pub(crate) fn changed(key: &str, actual: Value, message: impl Into<String>) -> Error {
    let mut data = Map::new();
    data.insert(key.to_string(), actual);
    Error::new("changed", message).with(Value::Object(data))
}
