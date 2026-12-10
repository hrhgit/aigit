//! Status landing visibility (#34), auto-closing on `catch_up` with one-time
//! last-landed notice (#30), per-source lookback and older-commit wording for
//! main notes (#40), and `branch_note` / status alarms when `main` checkout
//! is blocked by uncommitted edits (#55).
mod common;

use common::{Lab, landed};
use serde_json::json;

fn note(lab: &Lab, commit: &str, text: &str) {
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", text, commit],
    );
}

// #34: 无 onEvent 插件、主干未并回工作目录时，enqueue + queue run 后立即 `aigit status`
// 必须先刷盘并马上给出 `landed` 事件，文本也明确显示当前版本已落地；而 `publish` 仍不刷盘。
#[test]
fn status_shows_landed_immediately_without_sync() {
    let lab = Lab::new("status-landed-now");
    lab.no_follow();
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let pub_r = lab.quiet(&w, &["publish"]);
    let change = lab.change(&w);
    let version = pub_r["published"].as_str().unwrap().to_string();

    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let run = lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(run["processed"], 1, "{run}");
    let main = lab.main();

    // `queue run` (`op: "verdict"`) already flushed `landed` to disk, so `events_durable`
    // covers it immediately. To also prove high-frequency `publish` keeps `on_disk: true`
    // without flushing, rewind `events_durable` below `landed`'s seq before testing `publish` vs `status`.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let landed_seq: i64 = db
        .query_row(
            "SELECT seq FROM events WHERE kind='landed' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let dur_after_run: i64 = db
        .query_row(
            "SELECT value FROM meta WHERE key='events_durable'",
            [],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        dur_after_run >= landed_seq,
        "verdict landing must flush landed event (seq={landed_seq}) before returning, durable={dur_after_run}"
    );
    db.execute(
        "UPDATE meta SET value=?1 WHERE key='events_durable'",
        [(landed_seq - 1).to_string()],
    )
    .unwrap();
    drop(db);

    // High-frequency `publish` keeps `on_disk: true` and does not force a flush.
    let pub_after = lab.quiet(&w, &["publish"]);
    assert!(
        pub_after["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["kind"] != "landed"),
        "publish must keep on_disk: true without flushing: {pub_after}"
    );

    // `status` flushes and immediately returns the `landed` event.
    let st = lab.quiet(&w, &["status"]);
    let has_landed_ev = st["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "landed" && e["data"]["main"] == main.as_str());
    assert!(
        has_landed_ev,
        "status must flush and return landed event immediately: {st}"
    );

    // Human-readable `status` shows both the current landed status and the landed event.
    let text = lab.text(&w, &["status"]);
    assert!(
        text.contains("当前版本已落地"),
        "status text must say current version has landed: {text}"
    );
    assert!(
        text.contains(&main[..8]),
        "status text must include main commit: {text}"
    );
    assert!(
        text.contains("已落地，主干是"),
        "status text must show landed event: {text}"
    );
}

// #30 + W04: 最后一次落地、`catch_up` 跟上主干后自动关改动；关了以后 `status` 只读展示
// “没有进行中的改动”并带上“上一个改动 … 已落地”（不写盘清除），直到下一条会写的命令（如 `sync`）清除。
#[test]
fn catch_up_auto_closes_and_status_shows_last_landed_until_write() {
    let lab = Lab::new("catchup-autoclose");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let pub_r = lab.ok(&a, &["publish"]);
    let change = lab.change(&a);
    let version = pub_r["published"].as_str().unwrap().to_string();

    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.settle();
    lab.wait_until("a to catch up to main", || {
        lab.git(&a, &["rev-parse", "HEAD"]) == lab.main()
    });
    let main = lab.main();

    // Change is already closed automatically by `catch_up`, no stale entry in `aigit ls`.
    let open = lab.ok(&lab.repo(), &["ls"])["changes"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(open, 0, "catch_up must close the landed change");
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    assert_eq!(shown["change"]["close_reason"], "landed", "{shown}");

    // Background `publish` with no edits does not consume the notice.
    let p = lab.ok(&a, &["publish"]);
    assert_eq!(p["last_landed"]["change"], change.as_str(), "{p}");

    // First and second `status` (read-only) both show "上一个改动 … 已落地".
    for label in ["first", "second"] {
        let text = lab.text(&a, &["status"]);
        assert!(
            text.contains("这个目录没有进行中的改动。"),
            "{label}: {text}"
        );
        assert!(
            text.contains("上一个改动") && text.contains(&change[..8]),
            "{label} status must mention last landed change: {text}"
        );
        assert!(
            text.contains("已落地") && text.contains(&main[..8]),
            "{label} status must mention landed main commit: {text}"
        );
    }

    // Next writing command (`sync`) consumes `last_landed`; subsequent `status` no longer repeats it.
    let synced = lab.ok(&a, &["sync"]);
    assert_eq!(synced["last_landed"]["change"], change.as_str(), "{synced}");
    let after_text = lab.text(&a, &["status"]);
    assert!(after_text.contains("这个目录没有进行中的改动。"));
    assert!(
        !after_text.contains("上一个改动"),
        "status after sync must not repeat last_landed: {after_text}"
    );
    let after_json = lab.ok(&a, &["status"]);
    assert!(after_json["last_landed"].is_null(), "{after_json}");
}

// #40: `behind > 0` 标明较早的主干提交（非当前主干）；每个来源各自往回找，别的插件的 note 不能盖掉 `tests:`。
#[test]
fn main_notes_look_back_per_source_and_label_older_commits() {
    let lab = Lab::new("notes-per-source");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let c1 = lab.main();

    let w2 = lab.connect("w2");
    lab.set_line(&w2, "f.txt", 8, "eight");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    let c2 = lab.main();

    let w3 = lab.connect("w3");
    note(&lab, &c1, "tests: fail\n- unit failed");
    note(&lab, &c2, "lint: ok");

    let st = lab.ok(&w3, &["status"]);
    let latest = st["main_note"]["latest"].as_array().unwrap();
    assert_eq!(
        latest.len(),
        2,
        "lint note on c2 must not hide tests note on c1: {st}"
    );
    let lint = latest.iter().find(|x| x["source"] == "lint").unwrap();
    let tests = latest.iter().find(|x| x["source"] == "tests").unwrap();
    assert_eq!(lint["commit"], c2.as_str());
    assert_eq!(lint["behind"], 0);
    assert_eq!(tests["commit"], c1.as_str());
    assert_eq!(tests["behind"], 1);
    assert_eq!(tests["text"], "tests: fail\n- unit failed");

    let text = lab.text(&w3, &["status"]);
    assert!(
        text.contains(&format!("主干 {} 上有说明：lint: ok", &c2[..8])),
        "current main note wording: {text}"
    );
    assert!(
        text.contains("较早的主干提交")
            && text.contains("非当前主干")
            && text.contains(&c1[..8])
            && text.contains("tests: fail"),
        "older commit note must clearly say it is an older commit: {text}"
    );
}

// #55 + kstream #13: 主检出有没提交的改动挡住 `main`（blocked）时：
// 1) 正常状态下不算警报（`mirror.state == "blocked"`, `dirty == true`, `alarm == false`），
//    所有工作目录的 `status` 正文用同一句单次提示（不出空的或重复的“警报：”段）；
// 2) 状态记在命令行状态库 `branch_note` 里，不再发内核 `branch_apart` 事件；
// 3) 落后超过一天（或真的失败）时升级进“警报：”段，且仍只输出一次不重复。
#[test]
fn blocked_main_checkout_records_branch_note_and_escalates_only_when_stuck() {
    let lab = Lab::new("mirror-blocked-alarm");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();

    // Dirty edit in the main checkout blocks `main` from fast-forwarding.
    lab.set_line(&repo, "f.txt", 5, "dirty local five");
    lab.set_line(&w1, "f.txt", 5, "landed five");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_eq!(lab.branch_main(), start);

    // `branch_apart` event is removed; blocked state lives in `cli/state.db` `branch_note`.
    assert_eq!(lab.count("branch_apart", None), 0);
    let cli_db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).unwrap();
    let raw: String = cli_db
        .query_row("SELECT value FROM state WHERE key='branch_note'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let note: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(note["kind"], "blocked", "{note}");
    assert_eq!(note["name"], "main", "{note}");
    assert_eq!(note["branch"], start.as_str(), "{note}");
    assert_eq!(note["dirty"], true, "{note}");
    assert_eq!(note["failed"], false, "{note}");
    assert!(
        note["why"].as_str().is_some_and(|w| w.contains("f.txt")),
        "blocked note must carry git's reason: {note}"
    );
    drop(cli_db);

    // Another landing moves main further while branch stays at `start`.
    lab.set_line(&w2, "f.txt", 9, "landed nine");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    assert_eq!(lab.count("branch_apart", None), 0);

    // Normal dirty state: JSON `state == "blocked"`, `alarm == false`; status shows one
    // normal line across all workdirs with lag count and NO `警报：` block.
    let st_json = lab.ok(&w1, &["status"]);
    assert_eq!(st_json["mirror"]["state"], "blocked", "{st_json}");
    assert_eq!(st_json["mirror"]["dirty"], true, "{st_json}");
    assert_eq!(st_json["mirror"]["alarm"], false, "{st_json}");
    assert_eq!(st_json["mirror"]["behind_count"], 2, "{st_json}");
    let status_text = lab.text(&w1, &["status"]);
    assert!(
        status_text.contains("main 落后主干 2 次落地")
            && status_text.contains("有没提交的修改")
            && status_text.contains("aigit sync"),
        "status body must explain dirty main checkout:\n{status_text}"
    );
    assert!(
        !status_text.contains("警报："),
        "normal dirty main checkout must not trigger alarm block:\n{status_text}"
    );
    assert_eq!(
        status_text.matches("有没提交的修改").count(),
        1,
        "mirror status must appear once:\n{status_text}"
    );

    // `sync` and `publish` never print an empty `警报：` block either.
    for cmd in [&["sync"][..], &["publish"][..]] {
        let out = lab.text(&w1, cmd);
        assert!(!out.contains("警报："), "{cmd:?}:\n{out}");
        assert_eq!(out.matches("有没提交的修改").count(), 1, "{cmd:?}:\n{out}");
    }

    // Backdate `branch_note.since` past 24 hours: now escalates into `警报：`, still once!
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).unwrap();
    let raw: String = db
        .query_row("SELECT value FROM state WHERE key='branch_note'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut note_val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    note_val["since"] = json!(1_000_000_i64);
    db.execute(
        "UPDATE state SET value=?1 WHERE key='branch_note'",
        [note_val.to_string()],
    )
    .unwrap();
    drop(db);

    let overdue_json = lab.ok(&w1, &["status"]);
    assert_eq!(overdue_json["mirror"]["alarm"], true, "{overdue_json}");
    let overdue_text = lab.text(&w1, &["status"]);
    let alarm_pos = overdue_text
        .find("警报：")
        .unwrap_or_else(|| panic!("overdue blocked must include 警报：:\n{overdue_text}"));
    assert!(overdue_text[alarm_pos..].contains("有没提交的修改"));
    assert_eq!(
        overdue_text.matches("有没提交的修改").count(),
        1,
        "overdue mirror alarm must appear ONCE (in 警报： only, never duplicated in body):\n{overdue_text}"
    );
}

#[test]
fn main_checkout_conflict_hint_avoids_contradictory_sync_instruction() {
    let lab = Lab::new("mirror-main-conflict-hint");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // Untracked file in main checkout collides with same path landed from w1.
    lab.write(&repo, "todo.txt", "local untracked\n");
    lab.write(&w1, "todo.txt", "from w1\n");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "add todo"])));
    lab.settle();

    // `aigit sync` in the main checkout fails with conflict (exit 1).
    let sync_out = lab
        .command(common::AIGIT, &repo)
        .arg("sync")
        .output()
        .unwrap();
    assert_eq!(sync_out.status.code(), Some(1));
    let sync_text = String::from_utf8_lossy(&sync_out.stdout);
    assert!(
        !sync_text.contains("运行 aigit sync 跟上"),
        "sync in conflicting main checkout must not say '运行 aigit sync 跟上':\n{sync_text}"
    );
    assert!(
        sync_text.contains("先解掉这里和主干的冲突（aigit merge）"),
        "sync in conflicting main checkout must advise resolving conflict:\n{sync_text}"
    );
    assert_eq!(
        sync_text.matches("运行 aigit merge").count(),
        1,
        "'运行 aigit merge' must appear exactly once:\n{sync_text}"
    );

    // `aigit status` in the main checkout also avoids '运行 aigit sync 跟上'.
    let status_main = lab.text(&repo, &["status"]);
    assert!(
        !status_main.contains("运行 aigit sync 跟上"),
        "status in conflicting main checkout must not say '运行 aigit sync 跟上':\n{status_main}"
    );
    assert!(
        status_main.contains("先解掉这里和主干的冲突（aigit merge）"),
        "status in conflicting main checkout must advise resolving conflict:\n{status_main}"
    );
    assert!(
        status_main.matches("运行 aigit merge").count() <= 1,
        "status must not repeat '运行 aigit merge':\n{status_main}"
    );

    // `aigit status` in another workdir keeps the original wording.
    let status_other = lab.text(&w1, &["status"]);
    assert!(
        status_other.contains("在那里运行 aigit sync 跟上"),
        "status in another workdir must keep original mirror hint:\n{status_other}"
    );

    // `--json` fields remain unchanged (`mirror.state == "blocked"`, `dirty == true`).
    let main_json = lab.ok(&repo, &["status"]);
    assert_eq!(main_json["mirror"]["state"], "blocked", "{main_json}");
    assert_eq!(main_json["mirror"]["dirty"], true, "{main_json}");
}

#[test]
fn status_behind_with_main_conflict_advises_merge_not_sync() {
    let lab = Lab::new("status-behind-conflict-hint");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    // 1. Behind without main conflict: still advises `aigit sync`.
    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "w1 line two");
    lab.ok(&w1, &["publish"]);
    lab.set_line(&w2, "f.txt", 9, "w2 line nine");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "land line nine"])));
    lab.settle();

    let clean_json = lab.ok(&w1, &["status"]);
    assert_eq!(clean_json["behind"], true, "{clean_json}");
    let clean_text = lab.text(&w1, &["status"]);
    assert!(
        clean_text.contains("主干有新内容还没并入，运行 aigit sync。"),
        "behind without conflict must keep sync hint:\n{clean_text}"
    );
    assert!(
        !clean_text.contains("运行 aigit merge"),
        "behind without conflict must not advise merge:\n{clean_text}"
    );

    // 2. Behind AND conflicting with main: advises `aigit merge` once, never `运行 aigit sync`.
    lab.set_line(&w2, "f.txt", 2, "w2 line two");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "land line two"])));
    lab.settle();

    let conflict_json = lab.ok(&w1, &["status"]);
    assert_eq!(conflict_json["behind"], true, "{conflict_json}");
    assert!(
        conflict_json["status"]["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["with"].is_null()),
        "expected main conflict in JSON: {conflict_json}"
    );
    let conflict_text = lab.text(&w1, &["status"]);
    assert!(
        !conflict_text.contains("运行 aigit sync"),
        "behind + main conflict must not advise running aigit sync:\n{conflict_text}"
    );
    assert!(
        conflict_text.contains(
            "主干有新内容和这里的修改冲突，没有并入。运行 aigit merge 把冲突写进文件来解。"
        ),
        "behind + main conflict must advise merge:\n{conflict_text}"
    );
    assert_eq!(
        conflict_text.matches("运行 aigit merge").count(),
        1,
        "'运行 aigit merge' must appear once:\n{conflict_text}"
    );
    assert!(
        conflict_text.contains("和主干冲突：f.txt"),
        "must still list conflicting file:\n{conflict_text}"
    );

    // 3. Same when `caught_up_from` is also present: auto-caught-up once on an
    //    unrelated file, then main advances again with a conflict.
    lab.ok(&w3, &["sync"]);
    lab.git(&lab.repo(), &["config", "--unset", "aigit.follow"]);
    lab.set_line(&w3, "f.txt", 5, "w3 line five");
    lab.ok(&w3, &["publish"]);
    // First non-conflicting landing on an unrelated file auto-catches up `w3`, setting `caught_up_from`.
    lab.write(&w2, "other.txt", "from w2\n");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "land unrelated file"])));
    lab.settle();
    let after_first = lab.ok(&w3, &["status"]);
    assert!(
        after_first["caught_up_from"].is_string(),
        "expected w3 to auto-catch-up first: {after_first}"
    );

    // Second conflicting landing leaves `w3` behind with `caught_up_from` still set.
    lab.set_line(&w2, "f.txt", 5, "w2 line five");
    assert!(landed(&lab.ok(&w2, &["land", "-m", "land line five"])));
    lab.settle();

    let cu_json = lab.ok(&w3, &["status"]);
    assert!(cu_json["caught_up_from"].is_string(), "{cu_json}");
    assert_eq!(cu_json["behind"], true, "{cu_json}");
    let cu_text = lab.text(&w3, &["status"]);
    assert!(
        !cu_text.contains("运行 aigit sync"),
        "caught_up_from + behind + main conflict must not advise sync:\n{cu_text}"
    );
    assert!(
        cu_text.contains(
            "主干有新内容和这里的修改冲突，没有并入。运行 aigit merge 把冲突写进文件来解。"
        ),
        "caught_up_from + behind + main conflict must advise merge:\n{cu_text}"
    );
    assert_eq!(
        cu_text.matches("运行 aigit merge").count(),
        1,
        "'运行 aigit merge' must appear once:\n{cu_text}"
    );
}
