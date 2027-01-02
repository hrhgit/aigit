//! Machine-readable compiler facts shared through the local test plugin's JSON.
pub mod build;
pub mod cargo;
pub mod review;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
    /// Digest of the compiler's headline message without line/column numbers.
    #[serde(default)]
    pub message_digest: String,
}

/// Parsed Cargo `--message-format=json` output: complete compiler errors (if the
/// build failed cleanly) and targets that finished compiling (`compiler-artifact`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CargoOutput {
    pub diagnostics: Option<Vec<Diagnostic>>,
    /// All error-producing Cargo package IDs, local to this invocation. A
    /// package can be known even when rustc gave the error no code or span.
    pub failed_packages: Vec<String>,
    pub built_targets: Vec<String>,
}

#[derive(Default)]
struct TargetArtifacts {
    has_dual: bool,
    dual_normal: bool,
    dual_test: bool,
    other: bool,
}

impl TargetArtifacts {
    fn is_built(&self) -> bool {
        if self.has_dual {
            self.dual_normal && self.dual_test
        } else {
            self.other
        }
    }
}

fn primary(item: &Value) -> Option<Diagnostic> {
    let body = &item["message"];
    let spans = body["spans"].as_array()?;
    let span = spans.iter().find(|span| span["is_primary"] == true)?;
    let code = body["code"]["code"].as_str()?.to_owned();
    if code.is_empty() {
        return None;
    }
    let message_digest = body["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| aigit_plugin_kit::hash::sha256_hex(s.as_bytes()))
        .unwrap_or_default();
    Some(Diagnostic {
        code,
        target: item["target"]["name"].as_str()?.to_owned(),
        path: span["file_name"].as_str()?.to_owned(),
        line: span["line_start"].as_u64()?,
        column: span["column_start"].as_u64()?,
        source: aigit_plugin_kit::hash::sha256_hex(
            &serde_json::to_vec(&(spans, &body["message"], &body["children"])).ok()?,
        ),
        message_digest,
    })
}

fn record_artifact(artifacts: &mut BTreeMap<String, TargetArtifacts>, item: &Value) {
    let Some(name) = item["target"]["name"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    let is_dual = item["target"]["kind"].as_array().is_some_and(|kinds| {
        kinds
            .iter()
            .any(|k| matches!(k.as_str(), Some("lib" | "bin")))
    });
    let entry = artifacts.entry(name.to_owned()).or_default();
    if is_dual {
        entry.has_dual = true;
        if item["profile"]["test"] == true {
            entry.dual_test = true;
        } else {
            entry.dual_normal = true;
        }
    } else {
        entry.other = true;
    }
}

/// Parse Cargo JSON lines for both complete compiler errors and compiled targets.
/// For `lib` and `bin`, both normal (`profile.test == false`) and test
/// (`profile.test == true`) artifacts must be observed to count as built;
/// other target kinds need only one artifact.
pub fn cargo_output(input: impl BufRead) -> CargoOutput {
    let mut errors = Vec::new();
    let mut packages = BTreeSet::new();
    let mut finished = None;
    let mut valid_output = true;
    let mut valid_errors = true;
    let mut valid_packages = true;
    let mut artifacts: BTreeMap<String, TargetArtifacts> = BTreeMap::new();

    for line in input.lines() {
        let Ok(line) = line else {
            valid_output = false;
            break;
        };
        if !line.trim_start().starts_with('{') {
            continue;
        }
        let Ok(item) = serde_json::from_str::<Value>(&line) else {
            valid_output = false;
            continue;
        };
        if item["reason"] == "compiler-artifact" {
            record_artifact(&mut artifacts, &item);
        }
        if !valid_output || finished.is_some() {
            valid_output = false;
            continue;
        }
        if item["reason"] == "build-finished" {
            finished = item["success"].as_bool();
            valid_output = finished.is_some();
        }
        if item["reason"] == "compiler-message" && item["message"]["level"] == "error" {
            if valid_errors {
                match primary(&item) {
                    Some(diag) => errors.push(diag),
                    None => valid_errors = false,
                }
            }
            if let Some(id) = item["package_id"].as_str().filter(|s| !s.is_empty()) {
                packages.insert(id.to_owned());
            } else {
                valid_packages = false;
            }
        }
    }
    errors.sort();
    let failed = valid_output && finished == Some(false);
    let diagnostics = (failed && valid_errors && !errors.is_empty()).then_some(errors);
    let failed_packages = if failed && valid_packages {
        packages.into_iter().collect()
    } else {
        Vec::new()
    };
    let built_targets = artifacts
        .into_iter()
        .filter_map(|(name, state)| state.is_built().then_some(name))
        .collect();
    CargoOutput {
        diagnostics,
        failed_packages,
        built_targets,
    }
}

/// A partial set cannot prove that every local error was already present.
pub fn cargo_errors(input: impl BufRead) -> Option<Vec<Diagnostic>> {
    cargo_output(input).diagnostics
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

pub fn definition(cwd: &Path) -> aigit_plugin_kit::Result<String> {
    let fields = aigit_plugin_kit::git::config_regexp_in(cwd, r"^aigit-test\.")?;
    fingerprint(&fields)
}

pub fn fingerprint(fields: &[(String, String)]) -> aigit_plugin_kit::Result<String> {
    Ok(aigit_plugin_kit::hash::sha256_hex(&serde_json::to_vec(
        fields,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn failing_package_ids_require_a_complete_build_and_cover_codeless_errors() {
        let first = json!({"reason": "compiler-message", "package_id": "first", "message": {"level": "error"}});
        let second = json!({"reason": "compiler-message", "package_id": "second", "message": {"level": "error"}});
        let unknown = json!({"reason": "compiler-message", "message": {"level": "error"}});
        let end = json!({"reason": "build-finished", "success": false});
        let parsed = cargo_output(format!("{second}\n{first}\n{second}\n{end}").as_bytes());
        assert_eq!(parsed.failed_packages, ["first", "second"]);
        assert!(parsed.diagnostics.is_none());
        for input in [
            format!("{first}\n{second}"),
            format!("{first}\n{unknown}\n{end}"),
            format!("{first}\n{end}\n{second}"),
        ] {
            assert!(cargo_output(input.as_bytes()).failed_packages.is_empty());
        }
    }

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

    #[test]
    fn message_digest_ignores_line_moves_and_defaults_empty_on_old_json() {
        let make = |line: u64, msg: &str| {
            format!(
                "{}\n{}",
                json!({
                    "reason": "compiler-message",
                    "target": {"name": "cli"},
                    "message": {
                        "level": "error",
                        "message": msg,
                        "code": {"code": "E0308"},
                        "spans": [{"is_primary": true, "file_name": "src/lib.rs", "line_start": line, "column_start": 4}]
                    }
                }),
                json!({"reason": "build-finished", "success": false})
            )
        };
        let a = &cargo_errors(make(10, "mismatched types").as_bytes()).unwrap()[0];
        let b = &cargo_errors(make(25, "mismatched types").as_bytes()).unwrap()[0];
        let c = &cargo_errors(make(10, "cannot find value").as_bytes()).unwrap()[0];
        assert_ne!(a, b, "exact Diagnostic equality still tracks line numbers");
        assert!(!a.message_digest.is_empty());
        assert_eq!(a.message_digest, b.message_digest);
        assert_ne!(a.message_digest, c.message_digest);

        let old_json = r#"{"code":"E0308","target":"cli","path":"src/lib.rs","line":1,"column":2,"source":"abc"}"#;
        let old: Diagnostic = serde_json::from_str(old_json).unwrap();
        assert_eq!(old.message_digest, "");
    }

    #[test]
    fn cargo_output_tracks_built_targets_with_dual_profiles_for_lib_and_bin() {
        let lines = [
            // `lib_only_normal`: only profile.test=false -> NOT built
            json!({"reason":"compiler-artifact","target":{"name":"lib_only_normal","kind":["lib"]},"profile":{"test":false}}),
            // `lib_both`: both normal and test -> built
            json!({"reason":"compiler-artifact","target":{"name":"lib_both","kind":["lib"]},"profile":{"test":false}}),
            json!({"reason":"compiler-artifact","target":{"name":"lib_both","kind":["lib"]},"profile":{"test":true}}),
            // `bin_only_test`: only profile.test=true -> NOT built
            json!({"reason":"compiler-artifact","target":{"name":"bin_only_test","kind":["bin"]},"profile":{"test":true}}),
            // `bin_both`: both normal and test -> built
            json!({"reason":"compiler-artifact","target":{"name":"bin_both","kind":["bin"]},"profile":{"test":false}}),
            json!({"reason":"compiler-artifact","target":{"name":"bin_both","kind":["bin"]},"profile":{"test":true}}),
            // `it_test`: kind=["test"] -> single artifact is enough -> built
            json!({"reason":"compiler-artifact","target":{"name":"it_test","kind":["test"]},"profile":{"test":true}}),
            // `build_script`: kind=["custom-build"] -> single artifact -> built
            json!({"reason":"compiler-artifact","target":{"name":"build_script","kind":["custom-build"]},"profile":{"test":false}}),
            // Failing error in another target
            json!({"reason":"compiler-message","target":{"name":"broken"},"message":{"level":"error","message":"boom","code":{"code":"E0308"},"spans":[{"is_primary":true,"file_name":"src/lib.rs","line_start":1,"column_start":1}]}}),
            json!({"reason":"build-finished","success":false}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");

        let parsed = cargo_output(lines.as_bytes());
        assert_eq!(parsed.diagnostics.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            parsed.built_targets,
            vec!["bin_both", "build_script", "it_test", "lib_both"]
        );
    }
}
