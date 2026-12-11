//! Pre-land plugins: `hooks/pre-land` and programs named in `aigit.preLand`
//! (docs/core/plugins.md; docs/core/acceptance/README.md #63-#66, #103).
mod common;
use common::*;
use serde_json::Value;
use std::path::PathBuf;

const ASK: &str = "aigit.preLand";

/// A work directory with one line changed.
fn work(lab: &Lab, name: &str, line: usize) -> PathBuf {
    let dir = lab.connect(name);
    lab.set_line(&dir, "f.txt", line, name);
    dir
}

/// A lab in which nothing is started in the background: the test runs the
/// queue itself.
fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// A file of the lab that the scripts write to.
fn log(lab: &Lab, file: &str) -> String {
    lab.read(&lab.root, file)
}

/// A line of a script: append a word to a file of the lab.
fn note(lab: &Lab, file: &str, word: &str) -> String {
    format!("echo {word} >> '{}'", lab.root.join(file).display())
}

fn said(entry: &Value) -> &str {
    entry["detail"]["message"].as_str().unwrap_or("")
}

// 63. 落地前要问的程序可以有好几个：hooks/pre-land，再加配置 aigit.preLand 里的每个名字，
//     按顺序问，都放行才落地。
#[test]
fn every_program_named_is_asked_before_a_landing() {
    let lab = Lab::new("asked");
    lab.hook(&note(&lab, "asked", "file"));
    for name in ["one", "two"] {
        // Told the point as its first argument, and handed the candidate.
        let checks = "[ \"$1\" = pre-land ] || exit 9\ngrep -q '\"candidate\"' || exit 8\n[ -x \"$AIGIT_EXE\" ] || exit 7";
        lab.plugin(name, &format!("{}\n{checks}", note(&lab, "asked", name)));
        lab.name_plugin(ASK, name);
    }
    lab.name_plugin(ASK, "one"); // written twice, asked once
    let dir = work(&lab, "a", 2);
    let landed = lab.ok(&dir, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    assert_eq!(log(&lab, "asked"), "file\none\ntwo\n");
    assert_eq!(lab.main_line("f.txt", 2), "a");
}

// 64. 第一个不放行的程序结束这次询问：后面的不问，原因里写明是哪个程序。
#[test]
fn the_first_program_to_refuse_ends_the_asking() {
    let lab = Lab::new("refuse");
    let no = format!(
        "{}\necho not like this >&2\nexit 1",
        note(&lab, "asked", "one")
    );
    lab.plugin("one", &no);
    lab.plugin("two", &note(&lab, "asked", "two"));
    lab.name_plugin(ASK, "one");
    lab.name_plugin(ASK, "two");
    let dir = work(&lab, "a", 2);
    let before = lab.main();
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(entry["detail"]["by"], "one");
    assert!(said(entry).contains("aigit-one"), "{entry}");
    assert!(said(entry).contains("not like this"), "{entry}");
    assert_eq!(log(&lab, "asked"), "one\n");
    assert_eq!(lab.main(), before);
}

// What the file in `hooks/` says is passed on as it always was: no name put before it.
#[test]
fn the_file_in_hooks_refuses_in_its_own_words() {
    let lab = Lab::new("file");
    lab.hook("echo no >&2\nexit 1");
    lab.plugin("after", &note(&lab, "asked", "after"));
    lab.name_plugin(ASK, "after");
    let dir = work(&lab, "a", 2);
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(said(entry), "no");
    assert_eq!(entry["detail"]["by"], "pre-land", "{entry}");
    assert_eq!(log(&lab, "asked"), "");
}

// 65（2026-12-09 排队换做法改了口径）：一个程序说“还要等”，请求停在一边并写明是谁；
//    重问和 `aigit queue retry` 只再问说还在看的那个程序，前面已放行的程序留着不重问，
//    候选没重做则 attempts 不加。
#[test]
fn a_program_that_says_wait_is_asked_again_without_reasking_passed_programs() {
    let lab = quiet_lab("wait");
    lab.plugin("one", &note(&lab, "asked", "one"));
    let waited = lab.root.join("waited");
    let wait = format!(
        "{}\nif [ ! -e '{w}' ]; then : > '{w}'; echo '{{\"decision\":\"pending\",\"reason\":\"not yet\"}}'; fi",
        note(&lab, "asked", "two"),
        w = waited.display()
    );
    lab.plugin("two", &wait);
    lab.name_plugin(ASK, "one");
    lab.name_plugin(ASK, "two");
    let dir = work(&lab, "a", 2);
    let id = lab.ok(&dir, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    let entry = lab.entry(id);
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["detail"]["by"], "two");
    assert_eq!(entry["attempts"], 1, "{entry}");
    assert!(
        said(&entry).contains("aigit-two") && said(&entry).contains("not yet"),
        "{entry}"
    );
    let waiting = lab.events().into_iter().find(|e| e["kind"] == "waiting");
    assert_eq!(waiting.unwrap()["data"]["by"], "two");

    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    let landed = lab.entry(id);
    assert_eq!(landed["state"], "landed", "{landed}");
    assert_eq!(landed["attempts"], 1, "candidate not rebuilt: {landed}");
    assert_eq!(log(&lab, "asked"), "one\ntwo\ntwo\n");
}

// 103. 等着的请求，它的版本被别人用别的办法放进了主干（提交说明里写着是哪个改动的哪个版本）：
//      请求记成已落地，不再等，也不再落一次。
#[test]
fn a_waiting_request_brought_into_main_by_someone_else_is_landed() {
    let lab = quiet_lab("wait-elsewhere");
    lab.plugin(
        "slow",
        r#"echo '{"decision":"pending","reason":"not yet"}'"#,
    );
    lab.name_plugin(ASK, "slow");
    let dir = work(&lab, "a", 2);
    let entry = lab.ok(&dir, &["land", "--no-wait"])["entry"].clone();
    let id = entry["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");

    let (change, version) = (
        entry["change"].as_str().unwrap(),
        entry["version"].as_str().unwrap(),
    );
    let (repo, main) = (lab.repo(), lab.main());
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let message = format!("by hand\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let made = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &message]);
    lab.git(&repo, &["update-ref", MAIN, &made, &main]);

    lab.ok(&repo, &["queue", "run"]);
    let after = lab.entry(id);
    assert_eq!(after["state"], "landed", "{after}");
    assert_eq!(lab.main(), made, "not landed a second time");
    let landed: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "landed")
        .collect();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(landed[0]["data"]["main"], made.as_str());
}

// 66. 登记了名字却找不到程序、名字不是一个普通的词：不放行，说明原因。不会当成没人要问。
#[test]
fn a_program_that_is_named_and_cannot_be_run_refuses() {
    let lab = Lab::new("ghost");
    lab.name_plugin(ASK, "ghost");
    let dir = work(&lab, "a", 2);
    let before = lab.main();
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(entry["detail"]["by"], "ghost");
    assert!(said(entry).contains("aigit-ghost"), "{entry}");
    lab.settle();

    // A name that is no plain word is not looked for as a program at all.
    lab.git(&lab.repo(), &["config", ASK, "../sneaky"]);
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert!(said(entry).contains("不能用"), "{entry}");
    assert_eq!(lab.main(), before);
}

// S-02: pre-land 环境/协议故障在 detail 中显式标记 infra: true 与 kind，与正常拒绝区分，
// 保持 reason: "hook" 与既有字段不变。
#[test]
fn pre_land_infra_failures_are_marked_distinct_from_normal_denies() {
    let lab = quiet_lab("pre-land-infra");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);

    let land_and_run = |line: &str| -> Value {
        lab.set_line(&dir, "f.txt", 2, line);
        let id = lab.ok(&dir, &["land", "--no-wait"])["entry"]["entry"]
            .as_i64()
            .unwrap();
        lab.ok(&repo, &["queue", "run"]);
        let entry = lab.entry(id);
        assert_eq!(entry["state"], "rejected", "{entry}");
        assert_eq!(entry["reason"], "hook", "{entry}");
        let ev = lab
            .events()
            .into_iter()
            .rfind(|e| e["kind"] == "rejected" && e["data"]["entry"] == id)
            .expect("rejected event");
        assert_eq!(ev["data"]["reason"], "hook");
        assert_eq!(ev["data"]["detail"]["infra"], entry["detail"]["infra"]);
        assert_eq!(ev["data"]["detail"]["kind"], entry["detail"]["kind"]);
        entry
    };

    // 1. Normal denies (plain exit 1 and JSON deny): no `infra` or `kind`.
    lab.hook("echo 'tests failed' >&2; exit 1");
    let e = land_and_run("normal-plain");
    assert!(e["detail"]["infra"].is_null(), "{e}");
    assert!(e["detail"]["kind"].is_null(), "{e}");

    lab.hook(r#"echo '{"decision":"deny","reason":"review rejected"}'"#);
    let e = land_and_run("normal-json");
    assert!(e["detail"]["infra"].is_null(), "{e}");
    assert!(e["detail"]["kind"].is_null(), "{e}");

    // 2. bad_answer: unknown decision, invalid paths, and allow with non-zero exit.
    for (label, body) in [
        ("bad-decision", r#"echo '{"decision":"maybe"}'"#),
        ("bad-paths", r#"echo '{"decision":"deny","paths":"f.txt"}'"#),
        ("bad-allow-exit", r#"echo '{"decision":"allow"}'; exit 1"#),
    ] {
        lab.hook(body);
        let e = land_and_run(label);
        assert_eq!(e["detail"]["infra"], true, "{label}: {e}");
        assert_eq!(e["detail"]["kind"], "bad_answer", "{label}: {e}");
    }

    // 3. timeout
    lab.git(&repo, &["config", "aigit.hookTimeout", "1"]);
    lab.hook("sleep 5");
    let e = land_and_run("timeout");
    assert_eq!(e["detail"]["infra"], true, "{e}");
    assert_eq!(e["detail"]["kind"], "timeout", "{e}");
    lab.git(&repo, &["config", "aigit.hookTimeout", "120"]);

    // 4. flood (> 4 MB output)
    #[cfg(unix)]
    {
        lab.hook("dd if=/dev/zero bs=65536 count=70 2>/dev/null | tr '\\0' 'a'");
        let e = land_and_run("flood");
        assert_eq!(e["detail"]["infra"], true, "{e}");
        assert_eq!(e["detail"]["kind"], "flood", "{e}");
    }

    // 5. spawn failure (nonexistent interpreter in shebang)
    #[cfg(unix)]
    {
        let hook_path = lab.data().join("hooks").join("pre-land");
        std::fs::write(&hook_path, "#!/nonexistent/aigit-missing-interp\n").unwrap();
        let e = land_and_run("spawn");
        assert_eq!(e["detail"]["infra"], true, "{e}");
        assert_eq!(e["detail"]["kind"], "spawn", "{e}");
    }

    // Remove hooks/pre-land to test plugin config/locate infra kinds.
    let _ = std::fs::remove_file(lab.data().join("hooks").join("pre-land"));
    let _ = std::fs::remove_file(lab.data().join("hooks").join("pre-land.cmd"));

    // 6. not_found (missing plugin binary)
    lab.name_plugin(ASK, "ghost");
    let e = land_and_run("not-found");
    assert_eq!(e["detail"]["infra"], true, "{e}");
    assert_eq!(e["detail"]["kind"], "not_found", "{e}");

    // 7. bad_config (invalid plugin name)
    lab.git(&repo, &["config", ASK, "../sneaky"]);
    let e = land_and_run("bad-config");
    assert_eq!(e["detail"]["infra"], true, "{e}");
    assert_eq!(e["detail"]["kind"], "bad_config", "{e}");
}

#[test]
fn pre_land_receives_kind_and_respects_plugin_reported_infra_deny() {
    let lab = quiet_lab("pre-land-kind-infra");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let seen = lab.root.join("seen-kind.json");
    lab.hook(&format!(
        "cat > '{}'\necho '{{\"decision\":\"deny\",\"reason\":\"plugin infra boom\",\"infra\":true}}'",
        seen.display()
    ));
    let id = lab.ok(&dir, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.ok(&repo, &["queue", "run"]);
    let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(
        input["kind"], "land",
        "stage=land stdin must carry kind: {input}"
    );
    let entry = lab.entry(id);
    assert_eq!(entry["state"], "rejected", "{entry}");
    assert_eq!(entry["reason"], "hook", "{entry}");
    assert_eq!(entry["detail"]["infra"], true, "{entry}");
    assert_eq!(entry["detail"]["kind"], "infra", "{entry}");
}

#[test]
fn error_rejection_marks_detail_infra_while_conflict_does_not() {
    let lab = Lab::new("reject-infra-error");
    let repo = lab.repo();

    // `error`: missing git objects for a published version -> detail.infra == true.
    let w_err = lab.connect("w-err");
    lab.set_line(&w_err, "f.txt", 2, "err-v1");
    let pub_err = lab.quiet(&w_err, &["publish"]);
    let err_change = lab.change(&w_err);
    let err_ver = pub_err["published"].as_str().unwrap().to_string();
    lab.git(
        &repo,
        &[
            "update-ref",
            "-d",
            &format!("refs/aigit/v/{err_change}/{err_ver}"),
        ],
    );
    lab.git(&repo, &["prune", "--expire=now"]);
    let enq_err = lab.request(serde_json::json!({
        "op": "enqueue",
        "change": err_change,
        "version": err_ver,
    }));
    let err_id = enq_err.json["entry"].as_i64().unwrap();
    let e_err = lab.entry(err_id);
    assert_eq!(e_err["state"], "rejected", "{e_err}");
    assert_eq!(e_err["reason"], "error", "{e_err}");
    assert_eq!(e_err["detail"]["infra"], true, "{e_err}");
    let ev_err = lab
        .events()
        .into_iter()
        .find(|ev| ev["kind"] == "rejected" && ev["data"]["entry"] == err_id)
        .expect("error rejected event");
    assert_eq!(ev_err["data"]["detail"]["infra"], true, "{ev_err}");

    // `conflict` (content rejection) must NOT set detail.infra.
    lab.hook("cat > /dev/null; exit 0");
    let (wa, wb) = (lab.connect("wa"), lab.connect("wb"));
    lab.set_line(&wa, "f.txt", 6, "side-a");
    lab.set_line(&wb, "f.txt", 6, "side-b");
    let id_a = lab.quiet(&wa, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    let id_b = lab.quiet(&wb, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.entry(id_a)["state"], "landed");
    let e_cf = lab.entry(id_b);
    assert_eq!(e_cf["state"], "rejected", "{e_cf}");
    assert_eq!(e_cf["reason"], "conflict", "{e_cf}");
    assert!(e_cf["detail"]["infra"].is_null(), "{e_cf}");
}

#[test]
fn missing_rejections_mark_detail_infra() {
    let lab = Lab::new("reject-infra-missing");
    let repo = lab.repo();
    let start = lab.main();

    // `missing` on rollback (`upto` gone) and revert (`landing` gone).
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 3, "l1");
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let middle = lab.main();
    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 4, "l2");
    assert_eq!(lab.ok(&w2, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let landed2 = lab.main();

    // Install a pre-land check so rollback/revert stay active while we rewind main.
    lab.hook("cat > /dev/null; exit 0");
    let rb_id = lab.quiet(&repo, &["revert", "--no-wait", "--to", &start])["entry"]["entry"]
        .as_i64()
        .unwrap();
    let rev_id = lab.quiet(&repo, &["revert", "--no-wait", &landed2])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.git(&repo, &["update-ref", common::MAIN, &middle]);
    // Trigger pass via queue run (or any verdict nudge): main moved -> candidate rebuilt -> missing.
    lab.quiet(&repo, &["queue", "run"]);

    for (label, id) in [("rollback", rb_id), ("revert", rev_id)] {
        let e = lab.entry(id);
        assert_eq!(e["state"], "rejected", "{label}: {e}");
        assert_eq!(e["reason"], "missing", "{label}: {e}");
        assert_eq!(e["detail"]["infra"], true, "{label}: {e}");
    }

    // `missing` on land (version row removed from DB before candidate rebuild after main advances).
    let w_miss = lab.connect("w-miss");
    lab.set_line(&w_miss, "f.txt", 5, "miss-v1");
    let miss_id = lab.quiet(&w_miss, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    let miss_change = lab.change(&w_miss);
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("DELETE FROM versions WHERE change_id=?1", [&miss_change])
        .unwrap();
    drop(db);
    // Advance main externally so pass must rebuild miss_id's candidate and hit `missing`.
    let tree = lab.git(&repo, &["rev-parse", &format!("{middle}^{{tree}}")]);
    let bumped = lab.git(&repo, &["commit-tree", &tree, "-p", &middle, "-m", "bump"]);
    lab.git(&repo, &["update-ref", common::MAIN, &bumped, &middle]);
    lab.quiet(&repo, &["queue", "run"]);
    let e_miss = lab.entry(miss_id);
    assert_eq!(e_miss["state"], "rejected", "{e_miss}");
    assert_eq!(e_miss["reason"], "missing", "{e_miss}");
    assert_eq!(e_miss["detail"]["infra"], true, "{e_miss}");
}

#[test]
fn pre_land_receives_center_machine_id_in_land_stage() {
    let lab = quiet_lab("pre-land-machine");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let expected = lab.request(serde_json::json!({"op": "main"})).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!expected.is_empty());

    let land_seen = lab.root.join("land-machine.json");
    lab.plugin(
        "capmach",
        &format!(
            "cat > '{land}'\necho '{{\"decision\":\"allow\"}}'\n",
            land = land_seen.display(),
        ),
    );
    lab.name_plugin(ASK, "capmach");

    let id = lab.ok(&dir, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.ok(&repo, &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    let land_in: Value =
        serde_json::from_str(&std::fs::read_to_string(&land_seen).unwrap()).unwrap();
    assert_eq!(
        land_in["machine"].as_str(),
        Some(expected.as_str()),
        "stage=land stdin must carry center machine id: {land_in}"
    );
}

// 174. `pre-land` 的回答可以带 `paths`（文件名列表）：还要等、不放行时记在请求的 `detail.paths`
//      和 `waiting`、`rejected` 事件里；`paths` 不是文件名列表时按不放行，原因里说清。
#[test]
fn a_plugin_names_the_files_its_answer_is_about() {
    let lab = quiet_lab("said-paths-pending");
    lab.plugin(
        "pender",
        "cat >/dev/null\necho '{\"decision\":\"pending\",\"reason\":\"等检查\",\"paths\":[\"f.txt\"]}'",
    );
    lab.name_plugin(ASK, "pender");
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let id = entry["entry"].as_i64().unwrap();
    let now = lab.entry(id);
    assert_eq!(now["state"], "waiting", "{now}");
    assert_eq!(
        now["detail"]["paths"],
        serde_json::json!(["f.txt"]),
        "{now}"
    );
    let waiting = lab
        .events()
        .into_iter()
        .rfind(|e| e["kind"] == "waiting")
        .unwrap();
    assert_eq!(waiting["change"], change.as_str());
    assert_eq!(
        waiting["data"]["paths"],
        serde_json::json!(["f.txt"]),
        "{waiting}"
    );

    let lab = quiet_lab("said-paths-deny");
    lab.plugin(
        "denier",
        "cat >/dev/null\necho '{\"decision\":\"deny\",\"reason\":\"不行\",\"paths\":[\"f.txt\"]}'",
    );
    lab.name_plugin(ASK, "denier");
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let id = entry["entry"].as_i64().unwrap();
    let now = lab.entry(id);
    assert_eq!(now["state"], "rejected", "{now}");
    assert_eq!(
        now["detail"]["paths"],
        serde_json::json!(["f.txt"]),
        "{now}"
    );
    let rej = lab
        .events()
        .into_iter()
        .rfind(|e| e["kind"] == "rejected")
        .unwrap();
    assert_eq!(rej["change"], change.as_str());
    assert_eq!(
        rej["data"]["detail"]["paths"],
        serde_json::json!(["f.txt"]),
        "{rej}"
    );

    let lab = quiet_lab("said-bad-paths");
    lab.plugin(
        "odd",
        "cat >/dev/null\necho '{\"decision\":\"deny\",\"reason\":\"x\",\"paths\":\"f.txt\"}'",
    );
    lab.name_plugin(ASK, "odd");
    let (_, _, entry) = queued(&lab, "a", 2, "a");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let now = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(now["state"], "rejected", "{now}");
    assert!(
        now["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("paths"),
        "{now}"
    );
}
