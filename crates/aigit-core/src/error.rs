use serde_json::{Value, json};
use std::fmt;

/// Every kernel error carries a stable machine-readable code.
#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub data: Value,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            data: Value::Null,
        }
    }
    pub fn with(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
    pub fn to_json(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message, "data": self.data})
    }
}

pub fn err<T>(code: &'static str, message: impl Into<String>) -> Result<T> {
    Err(Error::new(code, message))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::new("io", e.to_string())
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::new("db", e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::new("json", e.to_string())
    }
}
