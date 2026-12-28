use super::Attempt;
use crate::Result;
use aigit_plugin_kit::hash::Sha256;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::BufRead;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Diagnostics {
    pub status: String,
    pub errors: Vec<CompilerError>,
    pub comparable: Option<Vec<aigit_plugin_kit::diagnostics::Diagnostic>>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            status: "unknown".into(),
            errors: Vec::new(),
            comparable: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CompilerError {
    package: Option<String>,
    target: Option<String>,
    code: Option<String>,
    message: Option<String>,
    spans: Vec<Span>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Span {
    path: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
    end_line: Option<u64>,
    end_column: Option<u64>,
    primary: Option<bool>,
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn error(item: &Value) -> CompilerError {
    let body = &item["message"];
    let spans = body["spans"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| Span {
            path: string(&s["file_name"]),
            line: s["line_start"].as_u64(),
            column: s["column_start"].as_u64(),
            end_line: s["line_end"].as_u64(),
            end_column: s["column_end"].as_u64(),
            primary: s["is_primary"].as_bool(),
        })
        .collect();
    CompilerError {
        package: string(&item["package_id"]),
        target: string(&item["target"]["name"]),
        code: string(&body["code"]["code"]),
        message: string(&body["message"]),
        spans,
    }
}

/// Cargo's build-finished terminates the compiler stream, not the test run.
/// Do not infer compiler errors from stderr text or discard a partial set.
pub(super) fn scan(
    input: &mut impl BufRead,
    hash: &mut Sha256,
    attempt: &mut Attempt,
) -> Result<()> {
    let mut line = Vec::new();
    let mut finished = None;
    let mut partial = false;
    let mut saw_cargo = false;
    let mut saw_test = false;
    while input.read_until(b'\n', &mut line)? > 0 {
        hash.update(&line);
        let Ok(text) = std::str::from_utf8(&line) else {
            partial = true;
            line.clear();
            continue;
        };
        let text = text.trim();
        if text.starts_with('{') {
            match serde_json::from_str::<Value>(text) {
                Ok(item) => match item["reason"].as_str() {
                    Some("compiler-message") => {
                        saw_cargo = true;
                        if finished.is_some() {
                            partial = true;
                        }
                        if item["message"]["level"] == "error" {
                            attempt.diagnostics.errors.push(error(&item));
                        }
                    }
                    Some("build-finished") => {
                        if finished.is_some() {
                            partial = true;
                        }
                        saw_cargo = true;
                        finished = item["success"].as_bool();
                    }
                    Some("compiler-artifact" | "build-script-executed") => saw_cargo = true,
                    _ if item["type"] == "test" && item["event"] == "failed" => {
                        if let Some(name) = string(&item["name"]) {
                            attempt.failed_tests.push(name);
                            saw_test = true;
                        }
                    }
                    _ => {}
                },
                Err(_) if finished.is_none() => partial = true,
                Err(_) => {}
            }
        } else if finished == Some(true)
            && let Some(test) = text.strip_prefix("test ")
        {
            // libtest's per-case output is a hint only. It never decides pass,
            // ownership or delivery. JUnit, when present, replaces this list.
            if let Some(name) = test.strip_suffix(" ... FAILED") {
                attempt.failed_tests.push(name.to_owned());
                saw_test = true;
            }
        }
        line.clear();
    }
    let errors = &attempt.diagnostics.errors;
    if saw_cargo {
        let complete = attempt.complete
            && !partial
            && match finished {
                Some(true) => errors.is_empty(),
                Some(false) => !errors.is_empty() && attempt.state == "fail",
                None => false,
            };
        attempt.diagnostics.status = if complete { "complete" } else { "incomplete" }.into();
    }
    if saw_test {
        attempt.tests_status = "observed".into();
    } else if finished == Some(false) {
        attempt.tests_status = "not_run".into();
    }
    Ok(())
}
