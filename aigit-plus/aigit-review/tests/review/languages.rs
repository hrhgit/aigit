//! The same checks should apply to every language, without mixing unrelated callers.
use super::{commit, findings, repo};
use serde_json::{Value, json};

#[test]
fn one_set_of_rules_for_four_families_with_isolated_call_graphs() {
    let lab = repo("families");
    let programs = [
        (
            "old.go",
            "package p\nfunc ready(x X) bool { return x.active && x.valid }\nfunc start(x X) { ready(x) }\n",
        ),
        (
            "new.go",
            "package p\nfunc goCopy(y X) bool { enabled := y.active; if !enabled { return false }; return y.valid && y.owner }\n",
        ),
        (
            "old.rs",
            "fn ready(x: &X) -> bool { x.active && x.valid }\nfn start(x: &X) { ready(x); }",
        ),
        (
            "new.rs",
            "fn rust_copy(x: &X) -> bool { x.valid && x.active && x.owner }",
        ),
        (
            "old.py",
            "def ready(x) -> bool:\n    return x.active and x.valid\ndef start(x):\n    return ready(x)\n",
        ),
        (
            "new.py",
            "def py_copy(y):\n    enabled = y.active\n    if not enabled:\n        return False\n    return y.valid and y.owner\n",
        ),
        (
            "old.ts",
            "export function ready(x: X): boolean { return x.active && x.valid; }\nfunction start(x: X) { ready(x); }",
        ),
        (
            "new.jsx",
            "const js_copy = x => x.valid && x.active && x.owner;\n",
        ),
    ];
    for (name, code) in programs {
        lab.write(&lab.repo, name, code);
    }
    let all = lab.aigit(&lab.repo, &["review", "--all"]);
    assert_eq!(all["language"], "mixed", "{all}");
    assert_eq!(
        all["languages"],
        json!(["rust", "python", "typescript", "go"])
    );
    assert_eq!(all["stats"]["functions"], 12, "{all}");
    let hits = findings(&all, "condition");
    assert_eq!(hits.len(), 4, "{all}");
    for (family, old, new) in [
        ("go", "old.go", "new.go"),
        ("rust", "old.rs", "new.rs"),
        ("python", "old.py", "new.py"),
        ("typescript", "old.ts", "new.jsx"),
    ] {
        let group = hits.iter().find(|g| g["language"] == family).unwrap();
        assert_eq!(group["shared"], json!([".active", ".valid"]));
        let sites = group["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 2, "{group}");
        let r = sites.iter().find(|s| s["function"] == "ready").unwrap();
        assert_eq!(r["path"], old);
        assert_eq!(r["callers"].as_array().unwrap().len(), 1, "{group}");
        assert_eq!(r["callers"][0]["path"], old);
        assert_eq!(r["callers"][0]["function"], "start");
        assert_eq!(
            sites.iter().find(|s| s["path"] == new).unwrap()["extra"],
            json!([".owner"])
        );
        let filtered = lab.aigit(&lab.repo, &["review", "--all", "--language", family]);
        assert_eq!(filtered["language"], family);
        assert_eq!(filtered["stats"]["files"], 2);
        assert_eq!(
            findings(&filtered, "condition").as_slice(),
            std::slice::from_ref(group)
        );
    }
}

#[test]
fn changes_only_read_related_languages_and_keep_the_original_evidence() {
    let lab = repo("old-new");
    for (ext, old, changed) in [
        (
            "go",
            "package p\nfunc one(n N) bool { return n.visible && n.kind == 1 }\n",
            "package p\nfunc one(n N) bool { return n.visible && n.kind == 2 }\n",
        ),
        (
            "py",
            "def one(n):\n    return n.visible and n.kind == 1\n",
            "def one(n):\n    return n.visible and n.kind == 2\n",
        ),
        (
            "tsx",
            "export const one = (n: N) => n.visible && n.kind === 1;",
            "export const one = (n: N) => n.visible && n.kind === 2;",
        ),
    ] {
        let filename = format!("one.{ext}");
        lab.write(&lab.repo, &filename, old);
        lab.write(&lab.repo, &format!("two.{ext}"), &old.replace("one", "two"));
        commit(&lab);
        lab.write(&lab.repo, &filename, changed);
        let report = lab.aigit(&lab.repo, &["review"]);
        assert_eq!(report["stats"]["files"], 2, "{report}");
        assert_eq!(report["stats"]["changed_functions"], 1);
        let hits = findings(&report, "diverged");
        assert_eq!(hits.len(), 1, "{report}");
        let site = &hits[0]["sites"][0];
        assert_eq!(site["path"], filename);
        assert!(site["previous"][0]["code"].as_str().unwrap().contains("1"));
        assert!(site["evidence"][0]["code"].as_str().unwrap().contains("2"));
        commit(&lab);
        let base = lab.aigit(&lab.repo, &["review", "--base", "HEAD^"]);
        assert_eq!(findings(&base, "diverged"), hits);
    }
}

#[test]
fn structured_statements_and_field_writes_for_python_and_javascript() {
    let lab = repo("writes");
    lab.write(
        &lab.repo,
        "x.py",
        r#"
class Store:
    def save(self, entry: Entry):
        entry.done = True
        entry.paths.clear()

def close(item: Entry):
    item.done = True
    item.paths.clear()

def retry(v):
    v.paths.clear()
    log()
    v.done = True
"#,
    );
    lab.write(
        &lab.repo,
        "x.ts",
        r#"
class Store {
    save(entry: Entry) {
        entry.done = true;
        entry.paths.clear();
    }
}
export function retry(v: Entry) {
    v.paths.clear();
    log();
    v.done = true;
}
"#,
    );
    lab.write(
        &lab.repo,
        "x.js",
        "const close = item => { item.done = true; item.paths.clear(); };",
    );
    let all = lab.aigit(&lab.repo, &["review", "--all"]);
    for (kind, expected) in [("updates", 3), ("statements", 2)] {
        let groups = findings(&all, kind);
        assert_eq!(groups.len(), 2, "{all}");
        for group in groups {
            let sites = group["sites"].as_array().unwrap();
            assert_eq!(sites.len(), expected, "{group}");
            assert!(
                sites.iter().any(|s| s["function"] == "Store.save"),
                "{group}"
            );
            if kind == "updates" {
                assert_eq!(group["shared"], json!(["done", "paths"]));
            }
        }
    }
}

#[test]
fn filters_language_specific_tests_and_reports_incomplete_code() {
    let lab = repo("skip");
    let py = "def f(s):\n    return s.flag and s.live\n";
    let js = "function f(s) { return s.flag && s.live; }";
    for path in [
        "test_main.py",
        "main_test.py",
        "tests/foo.py",
        "testing/other.py",
        "conftest.py",
    ] {
        lab.write(&lab.repo, path, py);
    }
    for path in [
        "foo.test.tsx",
        "bar.spec.js",
        "__tests__/foo.ts",
        "test/foo.js",
        "types.d.ts",
    ] {
        lab.write(&lab.repo, path, js);
    }
    lab.write(
        &lab.repo,
        "prod.py",
        &format!("{py}{}", py.replace("def f", "def test_f")),
    );
    lab.write(&lab.repo, "prod.mjs", js);
    for path in ["x_test.go", "testdata/fixture.go", "vendor/example/v.go"] {
        lab.write(&lab.repo, path, "package p\nfunc f() {}\n");
    }
    lab.write(&lab.repo, "invalid.go", "package p\nfunc broken(");
    lab.write(&lab.repo, "invalid.py", "def broken(");
    lab.write(&lab.repo, "invalid.ts", "function broken(");
    lab.write(&lab.repo, "random.txt", js);
    let report = lab.aigit(&lab.repo, &["review", "--all"]);
    assert_eq!(report["stats"]["functions"], 2, "{report}");
    assert_eq!(report["findings"], json!([]));
    let skipped = report["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 3, "{skipped:?}");
    assert!(skipped.iter().all(|s| s["reason"] == "parse_error"));
    let err = lab.aigit_raw(&lab.repo, &["review", "--language", "unknown"], &[], None);
    assert_ne!(err.code, 0);
}

#[test]
fn go_python_and_ts_unrelated_edits_and_local_callbacks_stay_quiet() {
    let lab = repo("callback");
    for (ext, code) in [
        (
            "go",
            "package p\nfunc verify(x X, allow func(X) bool) bool { log(1); return allow(x) && x.valid }\n",
        ),
        (
            "py",
            "def verify(x, allow):\n    log(1)\n    return allow(x) and x.valid\n",
        ),
        (
            "ts",
            "function verify(x: X, allow: Check) { log(1); return allow(x) && x.valid; }",
        ),
    ] {
        lab.write(&lab.repo, &format!("one.{ext}"), code);
        lab.write(
            &lab.repo,
            &format!("two.{ext}"),
            &code.replace("verify", "submit"),
        );
    }
    commit(&lab);
    assert!(findings(&lab.aigit(&lab.repo, &["review", "--all"]), "condition").is_empty());
    for file in ["one.py", "one.ts", "one.go"] {
        let original = std::fs::read_to_string(lab.repo.join(file)).unwrap();
        lab.write(&lab.repo, file, &original.replace("log(1)", "log(2)"));
    }
    let report = lab.aigit(&lab.repo, &["review"]);
    assert_eq!(report["stats"]["changed_functions"], 3, "{report}");
    assert_eq!(report["findings"], Value::Array(vec![]));
}

#[test]
fn go_receivers_updates_and_method_calls() {
    let lab = repo("go-methods");
    lab.write(
        &lab.repo,
        "x.go",
        r#"package p
func (e *Entry) save() {
    e.Done = true
    e.Paths = nil
}
func close(item *Entry) {
    item.Done = true
    item.Paths = nil
}
func retry(v *Entry) {
    v.Paths = nil
    log()
    v.Done = true
}
func (e *Entry) Ready() bool { return e.Active && e.Owner != nil }
func active(v *Entry) bool { return v.Owner != nil && v.Active }
func start(v *Entry) { if v.Ready() { close(v) } }
"#,
    );
    let report = lab.aigit(&lab.repo, &["review", "--language", "go", "--all"]);
    assert_eq!(report["stats"]["functions"], 6, "{report}");
    let updates = findings(&report, "updates");
    assert_eq!(updates[0]["shared"], json!(["Done", "Paths"]));
    assert_eq!(updates[0]["sites"].as_array().unwrap().len(), 3);
    let runs = findings(&report, "statements");
    assert!(
        runs.iter().any(|g| g["sites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["function"] == "Entry.save")),
        "{report}"
    );
    let conditions = findings(&report, "condition");
    let ready = conditions[0]["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["function"] == "Entry.Ready")
        .unwrap();
    assert_eq!(ready["callers"][0]["function"], "start");
}

#[test]
fn go_new_accepts_values_and_preserves_source_locations() {
    let lab = repo("go-new");
    let code = r#"package p
func save(e *Entry) {
    e.Enabled = new(e.Code == 0)
    e.Title = new("v1:versions")
    e.Time = new(time.Now().Unix())
    e.Other = new(Entry)
}
"#;
    lab.write(&lab.repo, "save.go", code);
    lab.write(&lab.repo, "copy.go", &code.replace("save", "duplicate"));
    let report = lab.aigit(&lab.repo, &["review", "--all"]);
    assert_eq!(report["skipped"], json!([]), "{report}");
    let runs = findings(&report, "statements");
    let evidence = &runs[0]["sites"][0]["evidence"][0];
    assert_eq!(evidence["line"], 3);
    assert!(
        evidence["code"]
            .as_str()
            .unwrap()
            .contains("new(e.Code == 0)")
    );
}
