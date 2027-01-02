use crate::common::{BAD, FIXED, Lab, OLD, plugin};
use aigit_plugin_kit::now;
use serde_json::{Value, json};
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};

// The host is scripted. The card, dispatch, repair, parking and worktree
// commands run as real processes, including the version event that restores main.
const HOST: &str = r#"#!/bin/sh
set -eu
case "$1" in
  turns)
    if [ -f "$0.worker-turn" ]; then cat "$0.worker-turn"; else cat "$0.turns"; fi ;;
  sessions) cat "$0.status" ;;
  files) echo '{"ok":true,"files":[]}' ;;
  messages) echo '{"ok":true,"messages":[]}' ;;
  say|recall)
    printf '%s %s\n' "$PWD" "$*" >> "$HOME/tells"
    printf '{"ok":true,"messages":[{"from":"fix","key":null,"state":"waiting","origin":{"dir":"%s"}}]}' "$PWD" ;;
  start)
    printf '%s\n' "$*" > "$0.prompt"
    while [ "$1" != --tags ]; do shift; done
    tags=$2
    while [ "$1" != --env ]; do shift; done
    AIGIT_CARD_ID=$(printf %s "$2" | sed 's/.*"AIGIT_CARD_ID":"\([^"]*\)".*/\1/')
    AIGIT_CARD_EXECUTION=$(printf %s "$2" | sed 's/.*"AIGIT_CARD_EXECUTION":"\([^"]*\)".*/\1/')
    export AIGIT_CARD_ID AIGIT_CARD_EXECUTION
    "$0" worker "$tags" </dev/null > "$0.worker-log" 2>&1 &
    printf '{"ok":true,"session":"demo/fixer","run":"repair","log":"%s.worker-log","pid":%s}' "$0" "$!" ;;
  join)
    while [ ! -f "$0.exited" ] && [ -d "$HOME/repo" ]; do sleep 0.05; done
    printf '{"ok":true,"exit":%s,"error_code":""}' "$(cat "$0.exited")" ;;
  worker)
    trap 'echo $? > "$0.exited"' EXIT
    if [ -f "$0.edit-first" ]; then
        grep -qx value=broken api.txt
        sed 's/beta=initial/beta=repaired/' api.txt > edited
        mv edited api.txt
        AIGIT_AGENT=demo/fixer aigit publish --json > "$0.draft"
    else
        grep -qx value=old api.txt
    fi
    started=$(date +%s)
    row=$(printf '{"session":"demo/fixer","dir":"%s","start":%s,"end":null,"text":null,"reply":null,"outcome":"running"}' "$PWD" "$started")
    printf '{"ok":true,"revision":"worker","sources":{"demo":"worker"},"updates":{"demo":[%s]},"turns":[%s]}' "$row" "$row" > "$0.worker-turn"
    printf '{"v":1,"type":"turn.start","id":"repair","seq":1,"session":"demo/fixer","actor":null,"at":%s000,"dir":"%s","repo":"%s/repo/.git","data":null,"tags":%s}' "$started" "$PWD" "$HOME" "$2" |
        aigit card agent-event > "$0.claim"
    printf '%s\n' "$PWD" >> "$0.starts"
    while [ ! -f "$0.go" ] && [ -d "$HOME/repo" ]; do sleep 0.05; done
    if [ -f "$0.abandoned" ]; then exit 0; fi
    id=$(cat "$0.go")
    AIGIT_AGENT=demo/fixer aigit park join "$id" --json > "$0.joined"
    grep -qx value=broken api.txt
    test "$(cat parked-extra.txt)" = 'keep from original landing'
    sed 's/value=broken/value=fixed/' api.txt > edited
    mv edited api.txt
    AIGIT_AGENT=demo/fixer aigit publish --json > "$0.published"
    while [ ! -f "$0.finish" ] && [ -d "$HOME/repo" ]; do sleep 0.05; done
    AIGIT_AGENT=demo/fixer aigit card done --result repaired --json > "$0.done"

    ;;
  *) echo '{"ok":true}' ;;
esac
"#;

struct HandoffLab(Lab);

impl Deref for HandoffLab {
    type Target = Lab;
    fn deref(&self) -> &Lab {
        &self.0
    }
}

impl HandoffLab {
    fn new(name: &str) -> Self {
        let lab = Lab::new(name);
        lab.link_bin(&lab.aigit, "aigit");
        lab.link_bin(plugin("aigit-card"), "aigit-card");
        lab.link_bin(plugin("aigit-dispatch"), "aigit-dispatch");
        lab.write_exec(lab.bin_dir.join("aigit-agent"), HOST);
        lab.config("aigit-fix.fixer", "demo");
        lab.config(
            "aigit-dispatch.root",
            lab.root.join("cards").to_str().unwrap(),
        );
        let lab = Self(lab);
        lab.author_turn(None, false);
        lab.aigit(&lab.repo, &["dispatch", "install"]);
        lab
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.bin_dir.join(format!("aigit-agent.{suffix}"))
    }

    fn author_turn(&self, author: Option<&Path>, active: bool) {
        let turns = author.map(|dir| {
            json!({"dir":dir,"session":"demo/author","start":now(), "text":null,"reply":null,"end":(!active).then(now),
                "outcome":if active { "running" } else { "normal" }})
        });
        let dirs = author.map(|dir| {
            json!({"dir":dir,"session":"demo/author","phase":if active {"busy"} else {"idle"},"last":now()*1000})
        });
        let turns = turns.into_iter().collect::<Vec<_>>();
        let rev = turns.len().to_string() + if active { "busy" } else { "idle" };
        fs::write(
            self.file("turns"),
            json!({"ok":true,"revision":rev,"sources":{"demo":rev},"updates":{"demo":turns},"turns":turns}).to_string(),
        )
        .unwrap();
        fs::write(
            self.file("status"),
            json!({"ok":true,"sessions":dirs.into_iter().collect::<Vec<_>>()}).to_string(),
        )
        .unwrap();
    }

    fn as_author(&self, author: &Path, args: &[&str]) -> Value {
        let out = self.aigit_raw(author, args, &[("AIGIT_AGENT", "demo/author")], None);
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    }

    fn break_main(&self, author: &Path) -> String {
        self.write(author, "api.txt", BAD);
        self.write(author, "parked-extra.txt", "keep from original landing\n");
        let landed = self.as_author(author, &["land"]);
        assert_eq!(landed["entry"]["state"], "landed", "{landed}");
        self.settle();
        let origin = self.main_commit();
        self.fast();
        origin
    }

    fn jobs(&self) -> Value {
        let path = self.data_dir().join("fix/state.json");
        serde_json::from_slice(&fs::read(path).unwrap_or_default()).unwrap_or_default()
    }

    fn cards(&self) -> Vec<Value> {
        self.aigit(&self.repo, &["card", "ls", "--all"])["cards"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn repair_cards(&self, origin: &str) -> Vec<Value> {
        let key = format!("fix:{origin}");
        self.cards()
            .into_iter()
            .filter(|card| card["message"] == key)
            .collect()
    }

    fn tick(&self) {
        self.aigit(&self.repo, &["fix", "_tick"]);
    }

    fn stop(&self, origin: &str) -> String {
        self.install();
        self.wait("stop becomes main", || self.count("Aigit-Park") == 1);
        self.fast();
        self.settle();
        assert_eq!(self.on_main("api.txt"), OLD.trim_end());
        let check = self.aigit(&self.repo, &["fix", "guard", origin]);
        assert_eq!(check["state"], "broken", "{check}");
        assert!(check["handoff"].is_object(), "{check}");
        self.id()
    }

    fn fixer_dir(&self) -> PathBuf {
        self.wait("dispatch starts the fixer", || {
            fs::read_to_string(self.file("starts")).is_ok_and(|s| !s.trim().is_empty())
        });
        fs::read_to_string(self.file("starts"))
            .unwrap()
            .trim()
            .into()
    }

    fn finish_fixer(&self, origin: &str, id: &str, dir: &Path, fixed: &str) {
        fs::write(self.file("go"), id).unwrap();
        self.wait("version event puts repaired content back", || {
            self.count("Aigit-Unpark") == 1
        });
        self.settle();
        assert_eq!(self.on_main("api.txt"), fixed.trim_end());
        assert_eq!(
            self.on_main("parked-extra.txt"),
            "keep from original landing"
        );
        assert_eq!(self.read(dir, "api.txt"), fixed);
        assert!(!self.hold(dir));
        assert_eq!(self.jobs()["jobs"][origin]["resolved"], true);
        fs::write(self.file("finish"), "").unwrap();
        self.wait("original dispatch card ends", || {
            let cards = self.repair_cards(origin);
            cards.len() == 1 && cards[0]["state"] == "closed" && cards[0]["reason"] == "done"
        });
        assert_eq!(self.jobs()["jobs"].as_object().unwrap().len(), 1);
        assert_eq!(
            fs::read_to_string(self.file("starts"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert_eq!(self.count("Aigit-Park"), 1);
        assert_eq!(self.count("Aigit-Unpark"), 1);
    }
}

#[test]
fn parking_keeps_the_authors_turn_and_reuses_the_authors_task_card() {
    let lab = HandoffLab::new("author-handoff");
    let author = lab.connect("author");
    lab.author_turn(Some(&author), true);
    let card = lab.as_author(&author, &["card", "new", "--goal", "change the API"]);
    let card_id = card["card"]["id"].as_str().unwrap();
    let origin = lab.break_main(&author);
    lab.wait(
        "test observes the failure while the author is working",
        || lab.jobs()["jobs"][&origin]["checked"]["verdict"] == "bad",
    );
    let id = lab.stop(&origin);
    let key = format!("fix:{origin}");
    assert!(!lab.tells().contains(&key));
    assert_eq!(lab.cards().len(), 1);
    assert_eq!(lab.cards()[0]["id"], card_id);
    assert!(lab.hold(&author));
    assert_eq!(lab.read(&author, "api.txt"), BAD);

    lab.author_turn(Some(&author), false);
    lab.tick();
    lab.wait("same author receives a repair todo", || {
        lab.tells().contains(&key)
    });
    lab.tick();
    let told = lab.tells();
    assert_eq!(told.matches("--to demo/author").count(), 1, "{told}");
    assert!(told.contains(&format!("aigit park join {id}")));
    lab.write(&author, "api.txt", FIXED);
    lab.as_author(&author, &["publish"]);
    lab.wait(
        "author's published repair automatically restores main",
        || lab.count("Aigit-Unpark") == 1,
    );
    lab.settle();
    assert_eq!(lab.jobs()["jobs"].as_object().unwrap().len(), 1);
    assert_eq!(lab.jobs()["jobs"][&origin]["resolved"], true);
    assert_eq!(lab.cards().len(), 1);
    assert_eq!(lab.cards()[0]["id"], card_id);
    assert!(!lab.hold(&author));
    assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
}

#[test]
fn an_unavailable_author_gets_one_dispatched_fixer_who_can_join_and_restore() {
    let lab = HandoffLab::new("dispatch-after-park");
    let author = lab.connect("author");
    lab.author_turn(Some(&author), true);
    let origin = lab.break_main(&author);
    let id = lab.stop(&origin);
    assert!(lab.repair_cards(&origin).is_empty());
    lab.author_turn(None, false);
    lab.tick();
    let fixer = lab.fixer_dir();
    assert_ne!(fixer, author);
    assert_eq!(lab.read(&fixer, "api.txt"), OLD);
    let prompt = fs::read_to_string(lab.file("prompt")).unwrap();
    assert!(
        prompt.contains(&format!("aigit park join {id}")),
        "{prompt}"
    );
    lab.finish_fixer(&origin, &id, &fixer, FIXED);
    assert_eq!(lab.cards().len(), 1);
}

#[test]
fn parking_mid_repair_reuses_the_live_dispatch_and_preserves_its_recorded_work() {
    let lab = HandoffLab::new("dispatch-before-park");
    let author = lab.connect("author");
    fs::write(lab.file("edit-first"), "").unwrap();
    let origin = lab.break_main(&author);
    let fixer = lab.fixer_dir();
    let original = lab.repair_cards(&origin);
    assert_eq!(original.len(), 1, "{original:?}");
    assert!(lab.read(&fixer, "api.txt").contains("beta=repaired"));
    assert!(
        !fs::read_to_string(lab.file("prompt"))
            .unwrap()
            .contains("aigit park join")
    );

    let id = lab.stop(&origin);
    let instruction = format!("aigit park join {id}");
    lab.wait("in-flight fixer hears the handoff", || {
        let tells = lab.tells();
        tells.contains(&instruction)
            && tells.contains("--to demo/fixer ")
            && tells.contains(r#"--when ["next","turn.end","idle"]"#)
    });
    let cards = lab.repair_cards(&origin);
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["id"], original[0]["id"]);
    assert!(cards[0]["goal"].as_str().unwrap().contains(&instruction));
    assert!(lab.hold(&fixer));
    assert!(lab.read(&fixer, "api.txt").contains("beta=repaired"));
    lab.finish_fixer(
        &origin,
        &id,
        &fixer,
        &FIXED.replace("beta=initial", "beta=repaired"),
    );
    assert_eq!(lab.cards().len(), 1);
}

#[test]
fn restore_uses_the_latest_version_from_each_joined_directory() {
    let lab = Lab::new("joined-versions");
    let compile = lab.root.join("compile");
    lab.write_exec(&compile, r#"#!/bin/sh
if grep -qx api=new api.txt &&
   { ! grep -qx value=fixed api.txt || ! grep -qx call=fixed caller.txt; }
then
    echo '{"reason":"compiler-message","target":{"name":"app"},"message":{"level":"error","message":"incomplete repair","code":{"code":"E0308"},"spans":[{"is_primary":true,"file_name":"api.txt","line_start":1,"column_start":1}]}}'
    echo '{"reason":"build-finished","success":false}'
    exit 1
fi
"#);
    let author = lab.connect("author");
    let first = lab.connect("first");
    let second = lab.connect("second");
    lab.land(
        &author,
        &[("api.txt", BAD), ("caller.txt", "call=broken\n")],
    );
    lab.fast();
    lab.enable();
    assert!(lab.reconcile()["stopped"].is_string());
    lab.settle();
    let id = lab.id();

    lab.write(&first, "api.txt", &OLD.replace("value=old", "value=draft"));
    let refused = lab.aigit_raw(&first, &["park", "join", &id], &[], None);
    assert_eq!(refused.json["error"], "conflict", "{refused:?}");
    assert!(lab.read(&first, "api.txt").contains("value=draft"));
    assert!(!lab.hold(&first));
    lab.write(&first, "api.txt", OLD);
    lab.write(&first, "progress.txt", "staged before joining\n");
    lab.git(&first, &["add", "progress.txt"]);
    for dir in [&first, &second] {
        assert_eq!(lab.aigit(dir, &["park", "join", &id])["joined"], id);
        assert!(lab.hold(dir));
        assert_eq!(lab.read(dir, "api.txt"), BAD);
        assert_eq!(lab.read(dir, "caller.txt"), "call=broken\n");
    }
    assert_eq!(
        lab.git(&first, &["diff", "--cached", "--name-only"]),
        "progress.txt"
    );

    lab.settle();
    fs::remove_file(lab.data_dir().join(format!("park/{id}.json"))).unwrap();
    lab.reconcile();
    assert_eq!(lab.status()["parks"][0]["joined"], json!([first, second]));
    lab.write(&first, "api.txt", FIXED);
    lab.aigit(&first, &["publish"]);
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 0);
    let latest = FIXED.replace("beta=initial", "beta=latest");
    lab.write(&first, "api.txt", &latest);
    assert_eq!(lab.aigit(&first, &["park", "join", &id])["joined"], id);
    assert_eq!(lab.read(&first, "api.txt"), latest);
    lab.write(&second, "caller.txt", "call=fixed\n");
    lab.aigit(&second, &["publish"]);
    lab.wait("both joined repairs are compiled and restored", || {
        lab.reconcile();
        lab.count("Aigit-Unpark") == 1
    });
    lab.settle();
    assert_eq!(lab.on_main("api.txt"), latest.trim_end());
    assert_eq!(lab.on_main("caller.txt"), "call=fixed");
    assert!(!lab.hold(&first) && !lab.hold(&second));
}

#[test]
fn a_fixer_finishing_before_verification_keeps_the_original_card() {
    let lab = HandoffLab::new("dispatch-verifying");
    let author = lab.connect("author");
    lab.author_turn(Some(&author), true);
    let origin = lab.break_main(&author);
    let id = lab.stop(&origin);
    lab.author_turn(None, false);
    lab.tick();
    lab.fixer_dir();
    let compile = lab.root.join("compile");
    let script = fs::read_to_string(&compile).unwrap().replace(
        "set -eu",
        r#"set -eu
if grep -qx value=fixed api.txt; then
    touch "$HOME/verifying"
    while [ ! -f "$HOME/verified" ] && [ -d "$HOME/repo" ]; do sleep 0.05; done
fi"#,
    );
    lab.write_exec(&compile, &script);
    fs::write(lab.file("finish"), "").unwrap();
    fs::write(lab.file("go"), id).unwrap();
    lab.wait("verifying", || lab.root.join("verifying").exists());
    lab.wait("worker done", || lab.file("done").exists());
    let check = lab.aigit(&lab.repo, &["fix", "guard", &origin]);
    let card = lab.repair_cards(&origin)[0].clone();
    assert_eq!(card["state"], "active", "{card}");
    fs::write(lab.root.join("verified"), "").unwrap();
    assert_eq!(check["state"], "verifying", "{check}");
    lab.wait("original card completes", || {
        let card = &lab.repair_cards(&origin)[0];
        card["state"] == "closed" && card["reason"] == "done"
    });
    assert_eq!(
        lab.read(&lab.bin_dir, "aigit-agent.starts").lines().count(),
        1
    );
    assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
}

#[test]
fn conflicts_require_a_resolution_based_on_the_current_trunk() {
    let lab = Lab::new("park-resolution");
    let author = lab.connect("author");
    let other = lab.connect("other");
    lab.land(&author, &[("api.txt", BAD), ("new.txt", "also parked\n")]);
    lab.fast();
    lab.enable();
    let id = lab.reconcile()["stopped"].as_str().unwrap().to_owned();
    lab.settle();
    let newer = OLD.replace("value=old", "value=elsewhere");
    let main = lab.land(&other, &[("api.txt", &newer)]);
    lab.repair(&author);
    lab.reconcile();
    assert_eq!(lab.main_commit(), main);
    assert_eq!(
        lab.status()["parks"][0]["attempt"]["problem"]["reason"],
        "conflict"
    );
    let fixer = lab.connect("fixer");
    let join = lab.aigit(&fixer, &["park", "join", &id, "--resolve", &main]);
    assert_eq!(join["conflicts"], json!(["api.txt"]));
    assert!(lab.read(&fixer, "api.txt").contains("<<<<<<<"));
    lab.reconcile();
    assert_eq!(lab.main_commit(), main);
    let revised = FIXED.replace("beta=initial", "beta=updated");
    lab.write(&author, "api.txt", &revised);
    lab.aigit(&author, &["publish"]);
    lab.write(&fixer, "api.txt", FIXED);
    lab.aigit(&fixer, &["publish"]);
    lab.reconcile();
    assert_eq!(lab.main_commit(), main);
    let retry = lab.connect("retry");
    lab.aigit(&retry, &["park", "join", &id, "--resolve", &main]);
    assert_eq!(lab.read(&fixer, "api.txt"), FIXED);
    let fixer = retry;
    let resolved = revised.replace("value=fixed", "value=fixed-elsewhere");
    lab.write(&fixer, "api.txt", &resolved);
    lab.aigit(&fixer, &["publish"]);
    lab.reconcile();
    lab.settle();
    assert_eq!(lab.count("Aigit-Unpark"), 1, "{}", lab.status());
    assert_eq!(lab.on_main("api.txt"), resolved.trim_end());
    assert_eq!(lab.on_main("new.txt"), "also parked");
}

#[test]
fn identical_repair_and_trunk_edits_merge_without_manual_resolution() {
    let lab = Lab::new("already-agree");
    let author = lab.connect("author");
    let other = lab.connect("other");
    lab.land(&author, &[("api.txt", BAD), ("extra.txt", "kept")]);
    lab.fast();
    lab.enable();
    assert!(lab.reconcile()["stopped"].is_string());
    lab.settle();
    lab.land(
        &other,
        &[("api.txt", &OLD.replace("value=old", "value=fixed"))],
    );
    lab.repair(&author);
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 1, "{}", lab.status());
    assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
    assert_eq!(lab.on_main("extra.txt"), "kept");
}

#[test]
fn dropping_a_park_ends_the_original_repair_card_as_dropped() {
    let lab = HandoffLab::new("dispatch-abandoned");
    let author = lab.connect("author");
    lab.author_turn(Some(&author), true);
    let origin = lab.break_main(&author);
    let id = lab.stop(&origin);
    lab.author_turn(None, false);
    lab.tick();
    lab.fixer_dir();
    let card = lab.repair_cards(&origin)[0]["id"].clone();
    assert_eq!(lab.park(&["drop", &id])["dropped"], id);
    fs::write(lab.file("abandoned"), "").unwrap();
    fs::write(lab.file("go"), id).unwrap();
    lab.wait("dispatch records abandonment", || {
        let card = &lab.repair_cards(&origin)[0];
        card["state"] == "closed" && card["reason"] == "dropped"
    });
    assert_eq!(lab.repair_cards(&origin)[0]["id"], card);
    assert_eq!(lab.count("Aigit-Unpark"), 0);
}
