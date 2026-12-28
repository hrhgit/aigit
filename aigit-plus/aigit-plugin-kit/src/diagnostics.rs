//! Machine-readable compiler facts shared through the local test plugin's JSON.
pub mod build;
pub mod review;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::BufRead;
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostic {
    pub code: String,
    pub target: String,
    pub path: String,
    line: u64,
    column: u64,
    source: String,
}

fn primary(item: &Value) -> Option<Diagnostic> {
    let body = &item["message"];
    let spans = body["spans"].as_array()?;
    let span = spans.iter().find(|span| span["is_primary"] == true)?;
    let code = body["code"]["code"].as_str()?.to_owned();
    if code.is_empty() {
        return None;
    }
    Some(Diagnostic {
        code,
        target: item["target"]["name"].as_str()?.to_owned(),
        path: span["file_name"].as_str()?.to_owned(),
        line: span["line_start"].as_u64()?,
        column: span["column_start"].as_u64()?,
        source: crate::hash::sha256_hex(
            &serde_json::to_vec(&(spans, &body["message"], &body["children"])).ok()?,
        ),
    })
}

/// A partial set cannot prove that every local error was already present.
pub fn cargo_errors(input: impl BufRead) -> Option<Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let mut complete = false;
    for line in input.lines() {
        let line = line.ok()?;
        if !line.trim_start().starts_with('{') {
            continue;
        }
        let item: Value = serde_json::from_str(&line).ok()?;
        if complete {
            return None;
        }
        complete = item["reason"] == "build-finished" && item["success"] == false;
        if item["reason"] == "compiler-message" && item["message"]["level"] == "error" {
            errors.push(primary(&item)?);
        }
    }
    errors.sort();
    (complete && !errors.is_empty()).then_some(errors)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Check {
    pub block: String,
    pub command: String,
    pub passed: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub culprit: Option<String>,
    pub dir: Option<String>,
    pub notified: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Results {
    pub main: String,
    pub definition: String,
    pub checks: Vec<Check>,
}

pub fn definition(cwd: &Path) -> crate::Result<String> {
    let fields = crate::git::config_regexp_in(cwd, r"^aigit-test\.")?;
    fingerprint(&fields)
}

pub fn fingerprint(fields: &[(String, String)]) -> crate::Result<String> {
    Ok(crate::hash::sha256_hex(&serde_json::to_vec(fields)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structural_features_ignore_rendered_output_but_not_positions_or_extra_errors() {
        let mut item = json!({"reason":"compiler-message","target":{"name":"cli"},
          "message":{"level":"error","code":{"code":"E0061"},"spans":[
          {"is_primary":true,"file_name":"x.rs","line_start":2,"column_start":4}]}});
        let complete = |item: &Value| {
            format!(
                "{item}\n{}",
                json!({"reason":"build-finished","success":false})
            )
        };
        assert!(cargo_errors(item.to_string().as_bytes()).is_none());
        let original = complete(&item);
        let errors = cargo_errors(original.as_bytes()).unwrap();
        item["message"]["rendered"] = json!("translated");
        assert_eq!(cargo_errors(complete(&item).as_bytes()).unwrap(), errors);
        item["message"]["spans"][0]["line_start"] = json!(4);
        assert_ne!(cargo_errors(complete(&item).as_bytes()).unwrap(), errors);
        item["message"]["code"] = Value::Null;
        assert!(cargo_errors(format!("{original}\n{item}").as_bytes()).is_none());
    }
}
