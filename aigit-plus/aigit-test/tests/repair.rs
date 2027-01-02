//! Exercise the repair protocol with real test, dispatch and card programs.
#![cfg(unix)]

use crate::common::{Lab, aigit_bin, test_bin};
use aigit_plugin_kit::now;
use aigit_test_kit::build_bin;
use serde_json::{Value, json};
use std::{fs, path::Path, sync::OnceLock};

const AGENT: &str = r#"#!/bin/sh
case "$1" in
  turns|sessions|messages|files)
    printf '%s\n' "$*" >> "$0.queries"
    if [ -x "$0-real" ]; then exec "$0-real" "$@"; fi
    case "$1" in
      messages) echo '{"ok":true,"messages":[]}' ;;
      files) echo '{"ok":true,"files":[]}' ;;
      *) cat "$0.$1" ;;
    esac ;;
  say|recall)
    if [ "$2" = --input ]; then
        input=$(cat)
        printf 'cwd=%s args=%s stdin=%s\n' "$PWD" "$1" "$input" >> "$0.tells"
        printf '{"ok":true,"protocol":1,"results":%s}' "$(printf %s "$input" | sed 's/^{"items"://; s/}$//; s/"key":/"ok":true,"key":/g')"
        exit 0
    fi
    printf 'cwd=%s args=%s\n' "$PWD" "$*" >> "$0.tells"
    printf '{"ok":true,"messages":[{"from":"fix","key":null,"state":"waiting","origin":{"dir":"%s"}}]}' "$PWD" ;;
  join) echo '{"ok":true,"exit":0,"error_code":""}' ;;
  start)
    printf '%s\n' "$*" >> "$0.starts"
    if [ -f "$0.fix" ]; then
      printf 'fixed\n' > a/file.txt
      aigit land --json > "$0.landed"
    elif [ -f "$0.land" ]; then
      while [ ! -f "$0.go" ]; do sleep 0.05; done
      printf 'change from repair\n' > other.txt
      aigit land --json > "$0.landed"
    elif [ -f "$0.wait" ]; then
      while :; do sleep 0.1; done
    fi
    printf '{"ok":true,"session":"demo/fixer","run":"repair","log":"%s.log","pid":%s}' "$0" "$$" ;;
  *) printf '{"ok":true}\n' ;;
esac
"#;

fn program(package: &'static str) -> &'static Path {
    static CARD: OnceLock<std::path::PathBuf> = OnceLock::new();
    static DISPATCH: OnceLock<std::path::PathBuf> = OnceLock::new();
    let bin = if package == "aigit-card" {
        &CARD
    } else {
        &DISPATCH
    };
    bin.get_or_init(|| build_bin(Path::new(test_bin()), package, package))
}

struct RepairLab(Lab);

impl RepairLab {
    fn new(name: &str) -> Self {
        let lab = Lab::new(name);
        lab.link_bin(aigit_bin(), "aigit");
        lab.link_bin(program("aigit-card"), "aigit-card");
        lab.link_bin(program("aigit-dispatch"), "aigit-dispatch-real");
        lab.write_exec(lab.bin_dir.join("aigit-agent"), AGENT);
        lab.write_exec(
            lab.bin_dir.join("aigit-dispatch"),
            r#"#!/bin/sh
if [ "$1" = cards-ready ] && [ -f "$0.pause" ]; then
  cat >/dev/null
  echo '{"ok":true}'
else
  exec "$0-real" "$@"
fi
"#,
        );
        lab.config(
            "aigit-dispatch.root",
            lab.root.join("cards").to_str().unwrap(),
        );
        lab.config("aigit-fix.fixer", "demo");
        lab.config("aigit-test.cmd", "! grep -qx bad a/file.txt");
        lab.aigit_ok(&lab.repo(), &["dispatch", "install"]);
        lab.aigit_ok(&lab.repo(), &["plugin", "add", "test", "--status"]);
        let lab = Self(lab);
        lab.turn(None, "lost");
        lab
    }

    fn agent_file(&self, suffix: &str) -> std::path::PathBuf {
        self.0.bin_dir.join(format!("aigit-agent.{suffix}"))
    }

    fn turn(&self, dir: Option<&Path>, state: &str) {
        let active = state == "running";
        let phase = if active { "busy" } else { "idle" };
        let outcome = if active { "running" } else { "normal" };
        let turns: Vec<_> = dir.into_iter().map(|dir| json!({"dir":dir,"session":"demo/author","start":now(),"end":(!active).then(now),"outcome":outcome,"text":null,"reply":null})).collect();
        let sessions: Vec<_> = dir
            .into_iter()
            .map(|dir| json!({"dir":dir,"session":"demo/author","phase":phase,"last":now()}))
            .collect();
        for (file, data) in [
            (
                "turns",
                json!({"ok":true,"turns":turns,"revision":state,"sources":{"demo":state},"updates":{"demo":[]}}),
            ),
            ("sessions", json!({"ok":true,"sessions":sessions})),
        ] {
            fs::write(self.agent_file(file), data.to_string()).unwrap();
        }
    }

    fn land(&self, dir: &Path, session: &str, edits: &[(&str, &str)]) -> String {
        for (path, text) in edits {
            self.0.write(dir, path, text);
        }
        let response = self
            .0
            .aigit_ok_env(dir, &["land"], &[("AIGIT_AGENT", session)]);
        assert_eq!(response["entry"]["state"], "landed", "{response}");
        self.0.main()
    }

    fn show_cards(&self) -> Vec<Value> {
        self.0.aigit_ok(&self.0.repo(), &["card", "ls", "--all"])["cards"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn only_card(&self) -> Value {
        self.0.wait_until_ok("repair card", || {
            let cards = self.show_cards();
            if cards.len() == 1 {
                Ok(cards[0].clone())
            } else {
                Err(json!(cards))
            }
        })
    }

    fn jobs_file(&self) -> std::path::PathBuf {
        self.0.data_dir().join("fix/state.json")
    }

    fn tick(&self) {
        self.0.aigit_ok(&self.0.repo(), &["fix", "_tick"]);
    }

    fn job(&self, id: &str) -> Value {
        self.0.wait_until_ok("repair evidence", || {
            self.tick();
            let jobs: Value =
                serde_json::from_slice(&fs::read(self.jobs_file()).unwrap_or_default())
                    .unwrap_or_default();
            if jobs["jobs"][id].is_object() {
                Ok(jobs["jobs"][id].clone())
            } else {
                Err(jobs)
            }
        })
    }

    fn watch(&self, name: &str) {
        self.0.aigit_ok(
            &self.0.repo(),
            &[
                "card",
                "watch",
                "new",
                "--test-failed",
                name,
                "--goal",
                "排查主干测试",
                "--plan",
                "复核",
                "--to",
                "demo",
                "--model",
                "mail",
                "--effort",
                "high",
            ],
        );
    }

    fn check_rules(&self) {
        self.0.aigit_ok(&self.0.repo(), &["card", "watch", "check"]);
    }

    fn pause(&self, pause: bool) {
        let path = self.0.bin_dir.join("aigit-dispatch.pause");
        if pause {
            fs::write(path, "").unwrap();
        } else {
            fs::remove_file(path).unwrap();
            self.0.aigit_ok(&self.0.repo(), &["card", "_tick"]);
        }
    }
}

#[test]
fn the_author_fixes_it_before_finishing_the_turn_without_receiving_a_note() {
    let lab = RepairLab::new("repair-own-turn");
    lab.watch("*");
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.turn(Some(&author), "running");
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    assert_eq!(lab.job(&bad)["checked"]["verdict"], "bad");
    lab.check_rules();
    assert!(lab.show_cards().is_empty());
    assert!(!lab.agent_file("tells").exists());
    lab.land(&author, "demo/author", &[("a/file.txt", "fixed\n")]);
    // A successful recheck precedes the next test report.
    assert_eq!(lab.job(&bad)["resolved"], true);
    lab.check_rules();
    assert!(lab.show_cards().is_empty());
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.turn(Some(&author), "done");
    lab.0
        .wait_until("repair closes", || lab.job(&bad)["resolved"] == true);
    assert!(lab.show_cards().is_empty());
    assert!(!lab.agent_file("tells").exists());
}

#[test]
fn an_idle_authors_exact_session_gets_one_todo() {
    let lab = RepairLab::new("repair-own-session");
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.turn(Some(&author), "running");
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.job(&bad);
    lab.turn(Some(&author), "done");
    lab.0
        .wait_until("handoff", || lab.job(&bad)["tell_dir"].is_string());
    lab.tick();
    let tells = fs::read_to_string(lab.agent_file("tells")).unwrap();
    assert_eq!(tells.matches("--to demo/author").count(), 1, "{tells}");
    assert!(lab.show_cards().is_empty());
}

#[test]
fn an_idle_authors_exact_session_gets_one_todo_from_scoped_turns() {
    let lab = RepairLab::new("repair-scoped-turns");
    let author = lab.0.connect("author");
    // Real hook, summary and scoped turns. Only the final host delivery is recorded.
    let agent = build_bin(Path::new(test_bin()), "aigit-agent", "aigit-agent");
    let adapter = build_bin(Path::new(test_bin()), "aigit-agent", "aigit-agent-hook");
    lab.0.link_bin(&agent, "aigit-agent-real");
    lab.0.link_bin(&adapter, "aigit-agent-hook");
    lab.0
        .config("aigit-agent.host.claude.path", adapter.to_str().unwrap());
    let hook = |name: &str| {
        let body = json!({
            "cwd":author, "session_id":"author", "hook_event_name":name,
            "prompt":"edit", "background_tasks":[], "stop_hook_active":false,
            "transcript_path":"/dev/null"
        });
        let result =
            lab.0
                .run_program(&adapter, &author, &["claude"], &[], Some(&body.to_string()));
        assert_eq!(result.code, 0, "{result:?}");
    };
    assert_eq!(lab.0.test_run(false)["passed"], true);
    hook("SessionStart");
    hook("UserPromptSubmit");
    let bad = lab.land(&author, "claude/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.job(&bad);
    assert!(!lab.agent_file("tells").exists());
    hook("Stop");
    lab.0
        .wait_until("handoff", || lab.job(&bad)["tell_dir"].is_string());
    lab.tick();
    let tells = fs::read_to_string(lab.agent_file("tells")).unwrap();
    assert_eq!(tells.matches("--to claude/author").count(), 1, "{tells}");
    let queries = fs::read_to_string(lab.agent_file("queries")).unwrap();
    assert!(queries.contains("sessions --json"), "{queries}");
    assert!(
        queries.contains("messages --to claude/author --json"),
        "{queries}"
    );
    // With real turns, card ls reconstructs the author's original work.
    // The repair must not open an additional card for the idle author.
    assert!(lab.job(&bad)["card"].is_null());
    let cards = lab.show_cards();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["auto"], true, "{cards:?}");
    assert_eq!(cards[0]["agent"], "claude/author", "{cards:?}");
    assert_eq!(cards[0]["landed"], json!([bad]), "{cards:?}");
}

#[test]
fn unavailable_author_dispatches_one_card_for_all_checks_from_the_same_landing() {
    let lab = RepairLab::new("repair-one-card");
    lab.watch("*");
    lab.watch("a");
    let author = lab.0.connect("author");
    lab.pause(true);
    for block in ["a", "b"] {
        lab.0.config(
            &format!("aigit-test.block.{block}.cmd"),
            "! grep -qx bad a/file.txt",
        );
        lab.0
            .config(&format!("aigit-test.block.{block}.paths"), "a/**");
    }
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.check_rules();
    let first = lab.only_card();
    assert_eq!(first["to"], "demo");
    assert_eq!(first["message"], format!("fix:{bad}"));
    let status = lab
        .0
        .aigit_ok(&lab.0.repo(), &["fix", "status", "--source", "test"]);
    let failures = status["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 2, "{status}");
    assert!(failures.iter().all(|f| f["claimed"] == true), "{status}");
    assert_eq!(lab.job(&bad)["checks"].as_array().unwrap().len(), 2);
    let other = lab.0.connect("other");
    lab.land(&other, "demo/other", &[("other.txt", "independent\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.tick();
    lab.check_rules();
    assert_eq!(lab.only_card()["id"], first["id"]);
}

#[test]
fn rule_claim_survives_late_attribution_and_another_matching_rule() {
    let lab = RepairLab::new("repair-rule-first");
    lab.pause(true);
    lab.watch("*");
    lab.watch("all");
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    // The first report has a confirmed failure, but no culprit yet.
    let seq_file = lab.0.data_dir().join("test/fix-seq");
    let seq = fs::read_to_string(&seq_file)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        + 1;
    fs::write(seq_file, seq.to_string()).unwrap();
    let data = json!({"version":1, "main":bad, "seq":seq, "items":[], "failures":[{
        "block_key":"@all", "block":"all", "state":"failing", "since_commit":bad,
        "timed_out":false, "unverified":false, "failed_tests":[]
    }]});
    let out = lab.0.aigit_raw(
        &lab.0.repo(),
        &["fix", "sync", "--source", "test", "--json"],
        &[],
        Some(&data.to_string()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    lab.check_rules();
    let first = lab.only_card();
    assert_eq!(first["watch"]["key"], "all", "{first}");
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.check_rules();
    assert_eq!(lab.job(&bad)["card"], first["id"]);
    assert_eq!(lab.only_card()["goal"], "排查主干测试");
}

#[test]
fn two_individually_good_landings_go_to_a_fresh_session() {
    let lab = RepairLab::new("repair-interaction");
    lab.pause(true);
    lab.0.config(
        "aigit-test.cmd",
        "! (grep -qx left a/file.txt && grep -qx right b/file.txt)",
    );
    let earlier = lab.0.connect("first");
    let later = lab.0.connect("second");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let left = lab.land(&earlier, "demo/first", &[("a/file.txt", "left\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.turn(Some(&later), "running");
    let right = lab.land(&later, "demo/author", &[("b/file.txt", "right\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    let card = lab.only_card();
    assert!(card["agent"].is_null(), "{card}");
    assert_eq!(lab.job(&right)["other_landing"], left);
    assert!(!lab.agent_file("tells").exists());
}

#[test]
fn flaky_case_is_repeated_five_times_in_isolation_on_one_commit() {
    let lab = RepairLab::new("repair-flake");
    lab.pause(true);
    let script = lab.0.root.join("suite");
    let runs = lab.0.root.join("reruns");
    lab.0.write_exec(
        &script,
        &format!(
            r#"#!/bin/sh
set -eu
fail=0
case "$PWD" in
    */repair/work)
        test "$#" = 1
        printf '%s %s\n' "$AIGIT_TEST_COMMIT" "$1" >> '{runs}'
        n=$(wc -l < '{runs}')
        fail=$((n % 2)) ;;
    *) if [ "$#" = 0 ] && grep -qx bad a/file.txt; then fail=1; fi ;;
esac
printf '<testsuite><testcase classname="suite" name="one">' > out.xml
if [ "$fail" = 1 ]; then printf '<failure/>' >> out.xml; fi
printf '</testcase></testsuite>' >> out.xml
exit "$fail"
"#,
            runs = runs.display()
        ),
    );
    lab.0.config("aigit-test.cmd", script.to_str().unwrap());
    lab.0.config("aigit-test.report", "out.xml");
    lab.0.config(
        "aigit-test.rerun",
        &format!("{} {{name}}", script.display()),
    );
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    assert_eq!(
        lab.0.test_status()["failures"][0]["items"][0]["state"],
        "flaky"
    );
    let card = lab.only_card();
    assert_eq!(card["to"], "demo");
    let runs = fs::read_to_string(runs).unwrap();
    assert_eq!(
        runs.lines().collect::<Vec<_>>(),
        vec![format!("{bad} one"); 5]
    );
    assert_eq!(lab.0.main(), bad);
    assert!(!lab.agent_file("tells").exists());
}

#[test]
fn an_overdue_repair_still_starts_and_lands() {
    let lab = RepairLab::new("repair-timeout");
    lab.pause(true);
    fs::write(lab.agent_file("fix"), "").unwrap();
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    let card = lab.only_card();
    let job = lab.0.wait_until_ok("persisted repair card", || {
        let job = lab.job(&bad);
        if job["card"] == card["id"] {
            Ok(job)
        } else {
            Err(job)
        }
    });
    assert!(
        (0..=600).contains(&(now() - job["handed_at"].as_i64().unwrap())),
        "{job}"
    );
    let mut jobs: Value = serde_json::from_slice(&fs::read(lab.jobs_file()).unwrap()).unwrap();
    jobs["jobs"][&bad]["handed_at"] = (now() - 601).into();
    fs::write(lab.jobs_file(), jobs.to_string()).unwrap();
    let report = lab.0.aigit_ok(&lab.0.repo(), &["fix", "status"]);
    assert_eq!(report["jobs"][&bad]["overdue"], true, "{report}");
    let status = lab.0.aigit_ok(&lab.0.repo(), &["status"]);
    assert!(
        serde_json::to_string(&status)
            .unwrap()
            .contains("repair_timeout"),
        "{status}"
    );
    lab.pause(false);
    lab.0.wait_until("same card lands after warning", || {
        let actual = lab.only_card();
        actual["state"] == "closed" && actual["reason"] == "done" && actual["id"] == card["id"]
    });
    assert_eq!(
        lab.0.git(&author, &["show", "refs/aigit/main:a/file.txt"]),
        "fixed"
    );
}

#[test]
fn a_queued_repair_checks_latest_main_before_starting() {
    let lab = RepairLab::new("repair-stale-start");
    lab.pause(true);
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.only_card();
    let good = lab.land(&author, "demo/author", &[("a/file.txt", "fixed\n")]);
    lab.pause(false);
    lab.0.wait_until("obsolete card ends", || {
        let card = lab.only_card();
        card["state"] == "closed" && card["reason"] == "done"
    });
    assert!(!lab.agent_file("starts").exists());
    assert_eq!(lab.0.main(), good);
}

#[test]
fn pre_land_rejects_a_repair_candidate_after_someone_else_fixes_main() {
    let lab = RepairLab::new("repair-stale-candidate");
    fs::write(lab.agent_file("land"), "").unwrap();
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    let card = lab.only_card();
    lab.0
        .wait_until("agent starts", || lab.agent_file("starts").exists());
    let good = lab.land(&author, "demo/author", &[("a/file.txt", "fixed\n")]);
    fs::write(lab.agent_file("go"), "").unwrap();
    let result = lab.0.wait_until_ok("attempted repair landing", || {
        serde_json::from_slice::<Value>(&fs::read(lab.agent_file("landed")).unwrap_or_default())
    });
    assert_eq!(result["error"], "rejected", "{result}");
    assert_eq!(result["data"]["entry"]["state"], "rejected", "{result}");
    assert_eq!(
        result["data"]["entry"]["detail"]["by"], "dispatch",
        "{result}"
    );
    assert_eq!(lab.0.main(), good);
    assert_eq!(lab.only_card()["id"], card["id"]);
}

#[test]
fn dispatch_checks_and_lands_a_candidate_that_repairs_the_failure() {
    let lab = RepairLab::new("repair-valid-candidate");
    fs::write(lab.agent_file("fix"), "").unwrap();
    let author = lab.0.connect("author");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.0.wait_until("repair card ends", || {
        let card = lab.only_card();
        card["state"] == "closed" && card["reason"] == "done"
    });
    let landed: Value =
        serde_json::from_slice(&fs::read(lab.agent_file("landed")).unwrap()).unwrap();
    let entry = &landed["entry"];
    assert_eq!(entry["state"], "landed", "{landed}");
    assert_eq!(entry["main"], bad);
    let actual = lab.0.main();
    assert_eq!(entry["candidate"], actual);
    assert!(
        entry["checks"].as_array().unwrap().iter().any(|check| {
            check["by"] == "dispatch" && check["commit"] == actual && check["decision"] == "pass"
        }),
        "{landed}"
    );
    assert_eq!(lab.0.test_run(false)["passed"], true);
    assert_eq!(
        lab.0
            .git(&lab.0.repo(), &["show", "refs/aigit/main:a/file.txt"]),
        "fixed"
    );
}

#[test]
fn stale_snapshot_cannot_clear_newer_todo() {
    let lab = RepairLab::new("late-sync");
    let author = lab.0.connect("author");
    lab.turn(Some(&author), "done");
    let sync = |seq: u64, items: Value| {
        let data = json!({"version":1,"main":lab.0.main(),"seq":seq,"items":items});
        let out = lab.0.aigit_raw(
            &lab.0.repo(),
            &["fix", "sync", "--source", "sample", "--json"],
            &[],
            Some(&data.to_string()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    };
    sync(
        2,
        json!([{"key":"file","about":{"dir":author},"need":"act","text":"new","paths":["a"]}]),
    );
    assert_eq!(sync(1, json!([]))["stale"], true);
    assert_eq!(sync(2, json!([]))["stale"], true);
    let tells = fs::read_to_string(lab.agent_file("tells")).unwrap();
    assert_eq!(tells.lines().count(), 1, "{tells}");
    assert!(tells.contains(r#""text":"new""#));
    sync(3, json!([]));
    assert!(
        fs::read_to_string(lab.agent_file("tells"))
            .unwrap()
            .contains("recall")
    );
}

#[test]
fn lost_follow_up_receipt_reuses_the_real_card() {
    let lab = RepairLab::new("lost-follow-up");
    lab.watch("*");
    lab.pause(true);
    let author = lab.0.connect("author");
    let card = lab.0.bin_dir.join("aigit-card");
    fs::rename(&card, lab.0.bin_dir.join("aigit-card-real")).unwrap();
    lab.0.write_exec(
        &card,
        r#"#!/bin/sh
if [ "$1" = follow-up ] && [ ! -e "$0.lost" ]; then
    result=$("$0-real" "$@") || exit $?
    case "$result" in
        *'"card":"'*) printf '%s\n' "$result" > "$0.lost"; exit 1 ;;
    esac
    printf '%s\n' "$result"
    exit 0
fi
exec "$0-real" "$@"
"#,
    );
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    let receipt: Value =
        serde_json::from_slice(&fs::read(lab.0.bin_dir.join("aigit-card.lost")).unwrap()).unwrap();
    lab.check_rules();
    assert_eq!(lab.job(&bad)["card"], receipt["card"]);
    lab.tick();
    let cards = lab.show_cards();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["id"], receipt["card"]);
}

#[test]
fn invalid_source_state_never_withdraws_a_todo() {
    let lab = RepairLab::new("corrupt-test-db");
    let author = lab.0.connect("author");
    lab.turn(Some(&author), "done");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    let bad = lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    assert!(lab.job(&bad)["tell_dir"].is_string());
    let db = rusqlite::Connection::open(lab.0.test_state_dir().join("state.db")).unwrap();
    db.execute("UPDATE meta SET value='broken' WHERE key='format'", [])
        .unwrap();
    drop(db);
    assert_eq!(lab.0.test_cmd(&["run", "--json"]).json["error"], "format");
    lab.tick();
    assert_eq!(lab.job(&bad)["resolved"], false);
    assert!(
        !fs::read_to_string(lab.agent_file("tells"))
            .unwrap()
            .contains("recall")
    );
}

#[test]
fn missing_fix_program_does_not_prevent_testing_or_landing() {
    let lab = RepairLab::new("no-fix");
    let author = lab.0.connect("author");
    fs::remove_file(lab.0.bin_dir.join("aigit-fix")).unwrap();
    assert_eq!(
        lab.0
            .aigit_raw(&lab.0.repo(), &["fix", "status", "--json"], &[], None)
            .json["error"],
        "plugin_not_found"
    );
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    assert_eq!(lab.0.test_status()["failures"].as_array().unwrap().len(), 1);
    lab.land(&author, "demo/author", &[("a/file.txt", "ok\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], true);
    assert!(lab.show_cards().is_empty());
}

#[test]
fn without_dispatch_the_author_still_finishes_the_turn_first() {
    let lab = RepairLab::new("wait-without-dispatch");
    lab.0.aigit_ok(&lab.0.repo(), &["dispatch", "uninstall"]);
    let author = lab.0.connect("author");
    lab.turn(Some(&author), "running");
    assert_eq!(lab.0.test_run(false)["passed"], true);
    lab.land(&author, "demo/author", &[("a/file.txt", "bad\n")]);
    assert_eq!(lab.0.test_run(false)["passed"], false);
    lab.tick();
    assert!(!lab.agent_file("tells").exists());
    lab.turn(Some(&author), "done");
    lab.tick();
    assert!(
        fs::read_to_string(lab.agent_file("tells"))
            .unwrap()
            .contains("--need act")
    );
    assert!(lab.show_cards().is_empty());
}
