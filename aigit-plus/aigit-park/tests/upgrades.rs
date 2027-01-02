use crate::common::{FIXED, Lab, OLD, plugin};
use crate::races::race;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

const CHANGE: &str = "api=old 改为 api=new，调用方改用 call=new";

struct Upgrade {
    lab: Lab,
    first: PathBuf,
    second: PathBuf,
    id: String,
}

impl Upgrade {
    fn stop(name: &str) -> Self {
        let lab = Lab::new(name);
        lab.link_bin(plugin("aigit-card"), "aigit-card");
        lab.write_exec(
            lab.root.join("compile"),
            &format!(
                r#"#!/bin/sh
set -eu
printf '%s\n' "$AIGIT_TEST_COMMIT" >> '{}'
grep -qx api=new api.txt || exit 0
failed=no
for file in first.txt second.txt late.txt; do
    test -f "$file" || continue
    if test "$file" = second.txt && grep -qx compat=yes api.txt; then continue; fi
    grep -qx call=old "$file" || continue
    printf '{{"reason":"compiler-message","target":{{"name":"app"}},"message":{{"level":"error","message":"old API missing","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"%s","line_start":1,"column_start":1}}]}}}}\n' "$file"
    failed=yes
done
if test "$failed" = yes; then
    echo '{{"reason":"build-finished","success":false}}'
    exit 1
fi
"#,
                lab.root.join("compiles").display()
            ),
        );
        let author = lab.connect("author");
        let first = lab.connect("first");
        let second = lab.connect("second");
        lab.land(&author, &[("first.txt", "call=old\n")]);
        lab.land(&first, &[("first.txt", "call=old\nfirst\n")]);
        lab.land(&second, &[("second.txt", "call=old\n")]);
        let card = lab.aigit(
            &author,
            &["card", "new", "--goal", "upgrade", "--alters", CHANGE],
        );
        let origin = lab.land(&author, &[("api.txt", FIXED)]);
        let cards = lab.aigit(&lab.repo, &["card", "ls", "--all"]);
        assert_eq!(cards["cards"][0]["landed"], json!([origin]), "{cards}");
        lab.fast();
        lab.enable();
        let stopped = lab.reconcile();
        assert_eq!(stopped["parked"], json!([origin]), "{stopped}");
        lab.settle();
        assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
        let id = lab.id();
        let state = lab.status();
        let upgrade = &state["parks"][0]["upgrade"];
        assert_eq!(upgrade["card"], card["card"]["id"], "{state}");
        assert_eq!(upgrade["alters"], json!([CHANGE]));
        assert_eq!(
            upgrade["targets"],
            json!({first.to_str().unwrap():["first.txt"],second.to_str().unwrap():["second.txt"]})
        );
        let tells = lab.tells();
        for (dir, path) in [(&first, "first.txt"), (&second, "second.txt")] {
            let message = tells
                .lines()
                .find(|line| {
                    line.starts_with(dir.to_str().unwrap())
                        && line.contains(r#""need":"act""#)
                        && line.contains(&format!("aigit park join {id}"))
                })
                .unwrap_or_else(|| panic!("no upgrade todo for {dir:?}: {tells}"));
            assert!(
                message.contains(CHANGE) && message.contains(path),
                "{message}"
            );
            assert_eq!(lab.read(dir, "api.txt"), OLD);
        }
        Self {
            lab,
            first,
            second,
            id,
        }
    }

    fn join(&self, dir: &std::path::Path) {
        let joined = self.lab.aigit(dir, &["park", "join", &self.id]);
        assert_eq!(joined["joined"], self.id);
        assert_eq!(self.lab.read(dir, "api.txt"), FIXED);
        self.lab.settle();
    }

    fn adapt_first(&self) {
        self.join(&self.first);
        self.lab
            .write(&self.first, "first.txt", "call=new\nfirst\n");
        self.lab.aigit(&self.first, &["publish"]);
        self.lab.reconcile();
        assert_eq!(self.lab.count("Aigit-Unpark"), 0);
        assert_eq!(self.lab.on_main("api.txt"), OLD.trim_end());
        assert!(self.lab.on_main("first.txt").starts_with("call=old"));
    }
}

#[test]
fn both_directories_must_adapt_even_when_the_first_fix_already_compiles() {
    let up = Upgrade::stop("declared-upgrade");
    let lab = &up.lab;
    up.adapt_first();
    // A shared compatibility change makes the second caller compile as-is.
    // Even then, joining alone must not count as the second adaptation.
    lab.write(&up.first, "api.txt", &format!("{FIXED}compat=yes\n"));
    lab.aigit(&up.first, &["publish"]);
    up.join(&up.second);
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 0);
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
    fs::remove_file(lab.data_dir().join(format!("park/{}.json", up.id))).unwrap();
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 0);
    assert_eq!(
        lab.status()["parks"][0]["waiting_paths"],
        json!(["second.txt"])
    );
    assert_eq!(lab.status()["parks"][0]["waiting"], json!([up.second]));
    lab.write(&up.second, "second.txt", "call=new\n");
    lab.git(&up.second, &["commit", "-am", "adapt second caller"]);
    lab.aigit(&up.second, &["publish"]);
    lab.reconcile();
    lab.settle();
    assert_eq!(lab.count("Aigit-Unpark"), 1);
    assert!(lab.compiled(&lab.main_commit()));
    assert_eq!(lab.on_main("api.txt"), format!("{FIXED}compat=yes"));
    assert_eq!(lab.on_main("first.txt"), "call=new\nfirst");
    assert_eq!(lab.on_main("second.txt"), "call=new");
    assert!(!lab.hold(&up.first) && !lab.hold(&up.second));
    let tells = lab.tells();
    for dir in [&up.first, &up.second] {
        assert!(
            tells
                .lines()
                .any(|line| line.starts_with(dir.to_str().unwrap())
                    && line.contains(" recall ")
                    && line.contains(&format!(r#""key":"aigit-park:upgrade:{}""#, up.id)))
        );
        assert_eq!(lab.read(dir, "second.txt"), "call=new\n");
        assert_eq!(lab.read(dir, "first.txt"), "call=new\nfirst\n");
    }
}

#[test]
fn an_old_caller_landing_during_restore_forces_a_new_judgment() {
    let up = Upgrade::stop("declared-upgrade-race");
    let lab = &up.lab;
    let late = lab.connect("late");
    up.adapt_first();
    up.join(&up.second);
    lab.write(&up.second, "second.txt", "call=new\n");
    lab.aigit(&up.second, &["publish"]);
    let mut next = String::new();
    race(lab, || {
        lab.write(&late, "late.txt", "call=old\n");
        assert_eq!(lab.aigit(&late, &["land"])["entry"]["state"], "landed");
        next = lab.main_commit();
        next.clone()
    });
    let state = lab.status();
    let refused: serde_json::Value =
        serde_json::from_slice(&fs::read(lab.root.join("gate/candidate")).unwrap()).unwrap();
    assert!(lab.compiled(refused["commit"].as_str().unwrap()));
    let attempt = &state["parks"][0]["attempt"];
    assert_eq!(attempt["main"], next, "{state}");
    assert_eq!(
        attempt["problem"]["data"]["judge"]["new"][0]["path"], "late.txt",
        "{state}"
    );
    assert_eq!(lab.main_commit(), next);
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
    assert_eq!(lab.on_main("late.txt"), "call=old");
    assert_eq!(lab.count("Aigit-Unpark"), 0);
    assert!(lab.hold(&up.first) && lab.hold(&up.second));
}

#[test]
fn replacement_can_finish_the_missing_adaptation() {
    let up = Upgrade::stop("replacement");
    up.adapt_first();
    let lab = &up.lab;
    lab.git(
        &lab.repo,
        &["worktree", "remove", up.second.to_str().unwrap()],
    );
    let replacement = lab.connect("replacement");
    up.join(&replacement);
    lab.write(&replacement, "second.txt", "call=new\n");
    lab.aigit(&replacement, &["publish"]);
    lab.reconcile();
    lab.settle();
    assert_eq!(lab.count("Aigit-Unpark"), 1, "{}", lab.status());
    assert_eq!(lab.on_main("second.txt"), "call=new");
    assert_eq!(lab.on_main("first.txt"), "call=new\nfirst");
}
