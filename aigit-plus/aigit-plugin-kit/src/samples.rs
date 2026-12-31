//! 和 Go 版共用库对同一批样例，见 `samples/README.md`。

use crate::log::{self, Level, Row};
use crate::{Error, fact_store, machines, settings, util, version};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::Path;

fn samples() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/samples"))
}

fn json_in(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(samples().join(name)).unwrap()).unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn args(case: &Value) -> Vec<&OsStr> {
    list(&case["args"])
        .iter()
        .map(|a| OsStr::new(text(a)))
        .collect()
}

#[test]
fn local_config_matches_the_samples() {
    let case = json_in("local-config.json");
    let key = text(&case["key"]);
    let dir = tempfile::tempdir().unwrap();
    let mut init = crate::git::command(dir.path());
    assert!(init.args(["init", "-q"]).status().unwrap().success());
    let git = crate::git::Git::discover(dir.path(), false).unwrap();
    for value in list(&case["values"]) {
        git.checked(&["config", "--local", "--add", key, text(value)])
            .unwrap();
    }
    assert_eq!(json!(git.config_local_all(key).unwrap()), case["local"]);
    assert_eq!(json!(git.config_all(key).unwrap()), case["effective"]);
    for removed in list(&case["removed"]) {
        assert_eq!(json!(git.unset_local_config(key).unwrap()), *removed);
    }
    assert_eq!(git.config_local(key).unwrap(), None);
}

#[test]
fn formats_match_the_samples() {
    let all = json_in("cases.json");
    for case in list(&all["version"]) {
        let info = version::Info {
            name: text(&case["name"]),
            version: text(&case["version"]),
            commit: text(&case["commit"]),
            dirty: case["dirty"] == true,
        };
        assert_eq!(info.text(), text(&case["text"]));
        let mut said = info.to_json();
        assert_eq!(said["ok"], true);
        said["ok"].take();
        for key in ["name", "version", "commit", "dirty"] {
            assert_eq!(said[key], case[key]);
        }
    }
    for case in list(&all["asks_version"]) {
        assert_eq!(
            json!(version::parse_args(args(case))),
            case["json"],
            "{case}"
        );
    }
    let error = &all["error"];
    let made = Error::new(text(&error["code"]).to_owned(), text(&error["message"]));
    assert_eq!(made.to_json(), error["json"]);
    for case in list(&all["utc_time"]) {
        assert_eq!(util::utc_time(case[0].as_i64().unwrap()), text(&case[1]));
    }
    for case in list(&all["oid"]) {
        assert_eq!(fact_store::valid_oid(text(&case[0])), case[1], "{case}");
    }
    let made = [
        settings::shared("x", true, "开关"),
        settings::shared_refresh("x", "60", "间隔"),
    ];
    assert_eq!(settings::answer(&made), all["settings"]);
}

#[test]
fn machines_are_found_the_same_way() {
    let all = &json_in("cases.json")["machines"];
    for case in list(&all["find"]) {
        let found = machines::resolve(list(&all["rows"]), text(&case["query"]));
        match found {
            Ok(row) => assert_eq!(row["machine"], case["machine"], "{case}"),
            Err(e) => assert_eq!(*e.code, case["error"], "{case}"),
        }
    }
}

#[test]
fn logs_match_the_samples() {
    let all = json_in("cases.json");
    for case in list(&all["tidy"]) {
        assert_eq!(log::tidy(text(&case[0])), text(&case[1]));
    }
    for case in list(&all["logged_args"]) {
        let (cmd, dir) = log::parse(&args(case));
        assert_eq!(
            (json!(cmd), json!(dir)),
            (case["cmd"].clone(), case["dir"].clone())
        );
    }
    let row = |text: &str| Row {
        level: Level::Warn,
        ..serde_json::from_value(
            json!({"time_ms": 1_000_000, "level": "info", "program": "aigit-x", "text": text}),
        )
        .unwrap()
    };
    for case in list(&all["fold"]) {
        let mut repeats: Vec<Row> = list(&case["repeats"])
            .iter()
            .map(|old| Row {
                last_ms: old["last_ms"].as_u64(),
                count: old["count"].as_u64(),
                ..row(text(&old["text"]))
            })
            .collect();
        let written = log::fold(&mut repeats, row("新"));
        let written: Vec<_> = written.iter().map(|r| &r.text).collect();
        assert_eq!(json!(written), case["written"], "{case}");
        assert_eq!(json!(repeats.len()), case["count"], "{case}");
    }
    let rows = log::read_from(&samples().join("log/log"), Some(&samples().join("log")));
    assert_eq!(json!(rows), json_in("log.expected.json"));
}

#[test]
fn points_and_settings_match_the_samples() {
    use crate::aigit::Point;
    let all = json_in("points.json");
    let points = [Point::PreLand, Point::OnEvent, Point::Status];
    assert_eq!(
        json!(points.map(|p| json!({"key":p.config_key(),"flag":p.flag()}))),
        all["points"]
    );
    for case in list(&all["registration"]) {
        let pairs: Vec<_> = list(&case["keys"])
            .iter()
            .map(|key| (text(key).to_owned(), Some("x".to_owned())))
            .collect();
        let report =
            crate::registration::check_points_from_pairs("x", &points, "aigit x install", &pairs);
        assert_eq!(report.to_json(), case["result"]);
        assert_eq!(report.format_status(), text(&case["text"]));
    }
    assert_eq!(
        settings::answer(&[settings::Setting::enabled("x", true, "报警")]),
        all["settings"]
    );
}

#[test]
fn paths_hashes_and_trailers_match_the_samples() {
    let all = json_in("operations.json");
    for row in list(&all["paths"]) {
        let path = crate::util::normalize_rel_path(text(&row[0]));
        assert_eq!(path.as_deref().unwrap_or(""), text(&row[1]));
    }
    for row in list(&all["hashes"]) {
        let hash = crate::util::fnv1a64(text(&row[0]).as_bytes());
        assert_eq!(format!("{hash:016x}"), text(&row[1]));
    }
    for row in list(&all["trailers"]) {
        let values = crate::git::trailers(text(&row[0]), "Aigit-Change");
        assert_eq!(serde_json::json!(values), row[1]);
    }
}
