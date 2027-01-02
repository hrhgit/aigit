//! 名字交叉检查：命中、不命中；删的一方落地前、落地后。

use crate::common::Lab;

/// a 删掉 `old_helper`，b 在别的文件里新写了对它的调用。
fn setup(lab: &Lab) -> (String, String, std::path::PathBuf, std::path::PathBuf) {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    (ca, cb, a, b)
}

#[test]
fn hit_while_deleter_not_landed() {
    let lab = Lab::new("name-open");
    let (ca, cb, _, _) = setup(&lab);
    let r = lab.check();
    assert_eq!(r["changes"], 2, "{r}");
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["kind"], "name");
    assert_eq!(h["key"], "old_helper");
    assert_eq!(h["within"], "code");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], false);
    assert_eq!(h["at"]["file"], "src/extra.rs");
    assert_eq!(h["at"]["line"], 2);
    assert_eq!(h["other_at"]["file"], "src/lib.rs");
    assert!(h["landing"].is_null());
}

#[test]
fn multiline_trailer_is_one_commit() {
    use aigit_crosscheck::git::{MainWho, Repo};

    let lab = Lab::new("name-multiline");
    let dir = lab.repo();
    let base = lab.git(&dir, &["rev-parse", "HEAD"]);
    let message = "example\n\nAigit-Change: foo\n  continuation";
    let tip = lab.git(
        &dir,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", message],
    );
    let repo = Repo::discover(&dir).unwrap();
    let who = repo
        .who_on_main_ident_except(&base, &tip, "absent_identifier", None, "other")
        .unwrap();
    assert_eq!(who, Some(MainWho::default()));
}

#[test]
fn known_self_hit_still_checks_other_changes() {
    use aigit_crosscheck::git::Repo;

    let lab = Lab::new("name-self");
    let dir = lab.repo();
    let base = lab.git(&dir, &["rev-parse", "HEAD"]);
    let repo = Repo::discover(&dir).unwrap();
    let commit = |text: &str, who: &str| {
        lab.write(&dir, "src/local.rs", text);
        lab.git(&dir, &["add", "src/local.rs"]);
        let message = format!("example\n\nAigit-Change: {who}");
        lab.git(&dir, &["commit", "-qm", &message]);
        lab.git(&dir, &["rev-parse", "HEAD"])
    };
    let lookup = |tip: &str| {
        repo.who_on_main_ident_except(&base, tip, "local_name", None, "mine")
            .unwrap()
    };
    assert_eq!(lookup(&commit("local_name\n", "mine")), None);
    assert_eq!(lookup(&commit("local_name\nextra\n", "mine")), None);
    let other = commit("extra\n", "theirs");
    let hit = lookup(&other).unwrap();
    assert_eq!(hit.commit, Some(other));
    assert_eq!(hit.change.as_deref(), Some("theirs"));
}

#[test]
fn only_probe_unknown_commits_up_to_the_first_hit() {
    let lab = Lab::new("name-probes");
    let (ca, _, a, _) = setup(&lab);
    let first = lab.land(&a);
    let cache = lab.data_dir().join("crosscheck/attribution.json");
    let trace = lab.root.join("probe.trace");
    let run = || {
        let _ = std::fs::remove_file(&trace);
        let report = lab.crosscheck_with_env(
            &lab.repo(),
            &["check", "--json"],
            &[("GIT_TRACE", trace.to_str().unwrap())],
        );
        assert_eq!(report["active"], 1, "{report}");
        let lines = std::fs::read_to_string(&trace).unwrap();
        lines
            .lines()
            .filter(|line| line.contains(" git log ") && line.contains("--pickaxe-regex"))
            .count()
    };
    let facts = || {
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        saved["facts"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone()
    };
    let _ = std::fs::remove_file(&cache);
    assert_eq!(run(), 1);
    assert_eq!(facts(), serde_json::json!({(first.clone()):true}));
    assert_eq!(run(), 0);
    assert_eq!(lab.active()[0]["other"], ca);

    let c = lab.connect("unrelated");
    lab.write(&c, "docs/new.txt", "unrelated\n");
    lab.publish(&c);
    let unrelated = lab.land(&c);
    assert_eq!(run(), 1);
    assert_eq!(
        facts(),
        serde_json::json!({(unrelated):false, (first):true})
    );
    assert_eq!(run(), 0);
    assert_eq!(lab.active()[0]["other"], ca);

    let d = lab.connect("new-hit");
    lab.write(&d, "docs/touched.txt", "old_helper\n");
    let cd = lab.publish(&d);
    let newer = lab.land(&d);
    assert_eq!(run(), 1);
    assert_eq!(facts(), serde_json::json!({(newer):true}));
    assert_eq!(lab.active()[0]["other"], cd);
    assert_eq!(run(), 0);
    std::fs::write(&cache, b"{").unwrap();
    assert_eq!(run(), 1);
    assert_eq!(lab.active()[0]["other"], cd);
    lab.config("diff.renames", "false");
    assert_eq!(run(), 1);
    assert_eq!(run(), 0);
}

#[test]
fn same_hit_after_deleter_lands() {
    let lab = Lab::new("name-landed");
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    let main = lab.land(&a);
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    let h = &hits[0];
    assert_eq!(h["active"], true);
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "src/extra.rs");

    // b 跟上主干、又记了一版：基线里已经没有 old_helper 了，还是同一条。
    lab.aigit(&b, &["sync"]);
    lab.write(
        &b,
        "src/extra.rs",
        "fn extra() {\n    old_helper();\n    keep_me();\n}\n",
    );
    lab.publish(&b);
    let v = &lab.aigit(&b, &["status"])["status"]["version"];
    assert_eq!(v["base"], main.as_str(), "{v}");
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    assert_eq!(hits[0]["active"], true);
    assert_eq!(hits[0]["other_landed"], true);
}

#[test]
fn no_hit_when_name_still_somewhere_or_new() {
    let lab = Lab::new("name-miss");
    let a = lab.connect("a");
    let b = lab.connect("b");
    // a 把 old_helper 挪到另一个文件：树里还有它。
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.write(&a, "src/moved.rs", "pub fn old_helper() {}\n");
    lab.publish(&a);
    // b 用的是还在的名字，和一个自己新起的名字。
    lab.write(
        &b,
        "src/extra.rs",
        "fn brand_new() {}\nfn extra() {\n    old_helper();\n    keep_me();\n    brand_new();\n}\n",
    );
    lab.publish(&b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn hit_goes_away_when_user_stops_using_it() {
    let lab = Lab::new("name-gone");
    let (_, _, _, b) = setup(&lab);
    lab.check();
    assert_eq!(lab.active().len(), 1);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    lab.publish(&b);
    lab.check();
    let st = lab.status();
    assert!(lab.active().is_empty(), "{st}");
    // 记录留着，只是不在了。
    assert_eq!(st["hits"].as_array().unwrap().len(), 1);
    assert_eq!(st["summary"]["hits"], 1);
}
