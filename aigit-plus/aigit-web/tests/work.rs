//! 首页的工作记录：真的服务和中心，请求记录由假的 `aigit-agent`、`aigit-message` 给。
use crate::common::{Lab, Sse, get, get_json};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 按子命令各答一个文件的假插件；改文件就是改它的回答。
pub(super) fn answers(lab: &Lab, name: &str, replies: &[(&str, Value)]) -> PathBuf {
    let dir = lab.root.join(format!("{name}-replies"));
    fs::create_dir_all(&dir).unwrap();
    for (sub, reply) in replies {
        fs::write(dir.join(sub), reply.to_string()).unwrap();
    }
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --json ] && shift\ncat '{}'/\"$1\" 2>/dev/null || echo '{{\"ok\":true}}'\n",
        dir.display()
    );
    lab.write_exec(lab.bin_dir.join(format!("aigit-{name}")), &script);
    dir
}

fn turn(start: i64, end: Value, state: &str, text: &str) -> Value {
    json!({"session": "codex/s1", "dir": "/w", "start": start, "end": end,
        "outcome": if state == "done" { "normal" } else { state }, "text": text, "text_cut": false, "reply": "做好了", "reply_cut": false,
        "last_seen": start})
}

#[test]
fn a_request_its_landing_and_its_end_reach_the_page() {
    let lab = Lab::new("work");
    let now = aigit_plugin_kit::now();
    let long = "长".repeat(600);
    let replies = answers(
        &lab,
        "agent",
        &[
            (
                "status",
                json!({"ok": true, "installed": true, "messages": [], "alarms": []}),
            ),
            (
                "sessions",
                json!({"ok": true, "sessions": [{"session": "codex/s1", "dir": "/w", "phase":"busy", "last":now*1000, "tags":{"title": "修一处"}}]}),
            ),
            (
                "turns",
                json!({"ok": true, "turns": [turn(now - 60, Value::Null, "running", &long)]}),
            ),
        ],
    );
    let dir = lab.connect("a");
    lab.write(&dir, "f.txt", "two\n");
    let landed = lab.aigit_raw(
        &dir,
        &["land", "-m", "改了 f"],
        &[("AIGIT_AGENT", "codex/s1")],
        None,
    );
    assert_eq!(landed.code, 0, "{}", landed.json);

    let addr = lab.start();
    let v = get_json(addr, "/api/work");
    let s = &v["sessions"][0];
    assert_eq!(
        (&s["title"], &s["session"]),
        (&json!("修一处"), &json!("s1")),
        "{v}"
    );
    assert_eq!(s["cards"], json!([]));
    let l = &s["turns"][0]["landings"][0];
    assert_eq!(
        (&l["subject"], &l["files"]),
        (&json!("改了 f"), &json!(["f.txt"])),
        "{v}"
    );
    assert_eq!(l["commit"], lab.main_commit());
    assert_eq!(v["errors"], json!([]), "{v}");

    let path = format!("/api/turn?agent=codex&session=s1&start={}", now - 60);
    assert_eq!(
        get_json(addr, &path)["turn"]["text"],
        json!(long),
        "全文另取"
    );
    assert_eq!(get(addr, "/api/turn?agent=codex&session=s1&start=1").0, 404);

    // 做完了：页面收到“变了”，再取就是新的；没变时不出声。
    let mut sse = Sse::open(addr, None);
    let within = Duration::from_secs(10);
    let first = sse.until(within, |p| p.event == "work").1.unwrap();
    let done = json!({"ok": true, "turns": [turn(now - 60, json!(now), "done", "短")]});
    fs::write(replies.join("turns"), done.to_string()).unwrap();
    let next = sse.until(within, |p| p.event == "work").1.unwrap();
    assert!(next.data["rev"].as_i64() > first.data["rev"].as_i64());
    let v = get_json(addr, "/api/work");
    assert_eq!(v["sessions"][0]["turns"][0]["state"], "done");
    let quiet = sse.until(Duration::from_secs(3), |p| p.event == "work").1;
    assert!(quiet.is_none(), "没变化不推：{quiet:?}");
}

#[test]
fn work_reuses_card_rows_until_the_card_revision_changes() {
    let lab = Lab::new("work-card-revision");
    let now = aigit_plugin_kit::now();
    answers(
        &lab,
        "agent",
        &[
            ("status", json!({"ok":true,"installed":true,"messages":[]})),
            ("sessions", json!({"ok":true,"sessions":[]})),
            (
                "turns",
                json!({"ok":true,"turns":[turn(now - 60, Value::Null, "running", "任务")]}),
            ),
        ],
    );
    let response = |revision: &str, goal: &str| {
        json!({"ok":true, "revision":revision, "cards":[
            {"id":"card1","auto":false,"agent":"codex/s1","dir":"/w","start":now - 60,
             "goal":goal,"files":[],"actual":["f.txt"]}
        ]})
    };
    let card = lab.root.join("cards.json");
    let called = lab.root.join("conditional");
    let fail = lab.root.join("fail-card");
    fs::write(&card, response("first", "原任务").to_string()).unwrap();
    lab.write_exec(
        lab.bin_dir.join("aigit-card"),
        &format!(
            r#"#!/bin/sh
if [ "$1" = "status" ]; then
  echo '{{"ok":true,"installed":true,"sent":[],"alarms":[],"held":[]}}'
  exit 0
fi
[ "$1 $2 $3" = "ls --all --summary" ] || exit 1
if [ -f '{}' ]; then
  echo '{{"ok":false,"message":"暂时读不到"}}'
  exit 1
fi
case " $* " in
  *" --if-revision first "*)
    touch '{}'
    if grep -q '"revision":"first"' '{}'; then
      echo '{{"ok":true,"revision":"first","unchanged":true}}'
      exit 0
    fi ;;
esac
cat '{}'
"#,
            fail.display(),
            called.display(),
            card.display(),
            card.display()
        ),
    );
    let addr = lab.start();
    let mut sse = Sse::open(addr, None);
    let goal = |v: &Value| v["sessions"][0]["cards"][0]["goal"].clone();
    let within = Duration::from_secs(10);
    aigit_test_kit::wait_until("网页用上一次的 revision 查询", within, || {
        called.exists()
    });
    assert_eq!(goal(&get_json(addr, "/api/work")), "原任务");

    fs::write(&fail, "").unwrap();
    let failed = sse.until(within, |p| {
        p.event == "work"
            && get_json(addr, "/api/work")["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["what"] == "card ls")
    });
    assert!(failed.1.is_some());
    assert_eq!(goal(&get_json(addr, "/api/work")), "原任务");

    fs::write(&card, response("second", "已更新").to_string()).unwrap();
    fs::remove_file(&fail).unwrap();
    let changed = sse.until(within, |p| {
        p.event == "work" && goal(&get_json(addr, "/api/work")) == "已更新"
    });
    assert!(changed.1.is_some());
}

#[test]
fn work_reuses_unchanged_turns_and_replaces_full_text_even_when_preview_matches() {
    let lab = Lab::new("work-turn-revision");
    let now = aigit_plugin_kit::now();
    let response = |revision: &str| {
        let text = format!("{}{revision}", "文".repeat(1200));
        json!({"ok":true, "revision":revision, "turns":[turn(now, Value::Null, "running", &text)]})
    };
    let file = lab.root.join("turns.json");
    let called = lab.root.join("conditional-turns");
    fs::write(&file, response("first").to_string()).unwrap();
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        &format!(
            r#"#!/bin/sh
case "$1" in
  status) echo '{{"ok":true,"installed":true,"messages":[]}}' ;;
  turns)
    if [ "$4 $5" = "--if-revision first" ] && grep -q '"revision":"first"' '{}'; then
      touch '{}'
      echo '{{"ok":true,"revision":"first","unchanged":true}}'
    else
      cat '{}'
    fi ;;
  *) echo '{{"ok":true,"sessions":[]}}' ;;
esac
"#,
            file.display(),
            called.display(),
            file.display()
        ),
    );
    let addr = lab.start();
    let _stream = Sse::open(addr, None);
    let path = format!("/api/turn?agent=codex&session=s1&start={now}");
    let text = || get_json(addr, &path)["turn"]["text"].clone();
    aigit_test_kit::wait_for("网页按请求记录的版本查询", || called.exists());
    assert_eq!(text(), response("first")["turns"][0]["text"]);
    fs::write(&file, response("second").to_string()).unwrap();
    aigit_test_kit::wait_for("重新读到新全文", || {
        text() == response("second")["turns"][0]["text"]
    });
}

#[test]
fn the_front_page_is_the_work_record_and_the_old_one_moves() {
    let lab = Lab::new("work-pages");
    let addr = lab.start();
    let (code, html) = get(addr, "/");
    assert_eq!(code, 200);
    assert!(
        html.contains("/work.js") && html.contains("/overview"),
        "{html}"
    );
    assert_eq!(get(addr, "/work.js").0, 200);
    assert_eq!(get(addr, "/work.css").0, 200);
    assert!(get(addr, "/overview").1.contains("/app.js"));
    let v = get_json(addr, "/api/work");
    assert_eq!(v["has_overview"], true);
    assert_eq!(v["has_conflicts"], true);
    assert_eq!(
        (&v["recording"], &v["sessions"]),
        (&json!(false), &json!([])),
        "{v}"
    );
}

#[test]
fn same_cards_on_web_and_bare_site() {
    use aigit_test_kit::{build_bin, copy_bin};
    let lab = Lab::new("work-cards");
    let remote = lab.root.join("remote.git");
    let path = remote.to_str().unwrap();
    lab.git(&lab.repo(), &["init", "--bare", "-q", "-b", "main", path]);
    lab.git(&lab.repo(), &["remote", "add", "origin", path]);
    lab.git(&lab.repo(), &["push", "-q", "origin", "main"]);
    for name in [
        "aigit-card",
        "aigit-multi",
        "aigit-versions",
        "aigit-message",
        "aigit-site",
        "aigit-agent",
    ] {
        let bin = build_bin(Path::new(crate::common::web_bin()), name, name);
        copy_bin(&bin, lab.bin_dir.join(bin.file_name().unwrap()));
    }
    copy_bin(&lab.aigit, lab.bin_dir.join(lab.aigit.file_name().unwrap()));
    for cmd in [
        &["agent", "install"][..],
        &["card", "install"],
        &["multi", "install", "origin"],
        &["multi", "stop"],
    ] {
        lab.aigit(&lab.repo(), cmd);
    }
    let dir = lab.connect("work");
    let bin = build_bin(
        Path::new(crate::common::web_bin()),
        "aigit-agent",
        "aigit-agent-hook",
    );
    let program = lab.bin_dir.join(bin.file_name().unwrap());
    copy_bin(&bin, &program);
    let input =
        json!({"cwd":dir,"hook_event_name":"UserPromptSubmit","session_id":"s1","prompt":"原话"});
    let hook = lab.exec(
        program,
        &dir,
        &["codex"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(hook.code, 0, "{hook:?}");
    let opened = lab.aigit_raw(
        &dir,
        &["card", "new", "--goal", "扫描", "--file", "src/"],
        &[("CODEX_THREAD_ID", "s1")],
        None,
    );
    assert_eq!(opened.json["card"]["agent"], "codex/s1", "{opened:?}");
    lab.aigit(&dir, &["message", "setup"]);
    lab.aigit(&dir, &["multi", "run", "--once"]);
    lab.aigit(
        &dir,
        &[
            "agent",
            "say",
            "--to",
            "codex/s1",
            "--text",
            "复核扫描",
            "--need",
            "act",
            "--key",
            "scan",
        ],
    );
    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let note = state["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["key"] == "scan")
        .unwrap_or_else(|| panic!("{state}"));
    assert_eq!(note["dir"], json!(dir));
    assert_eq!(note["todo"], true);
    assert_eq!(note["text"], "复核扫描");
    let web = get_json(addr, "/api/work");
    let site = lab.exec(
        lab.bin_dir
            .join(format!("aigit-site{}", std::env::consts::EXE_SUFFIX)),
        &dir,
        &["work", path, "--json"],
        &[],
        None,
    );
    assert_eq!(site.code, 0, "{site:?}");
    let cards = |view: &Value| {
        view["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["session"] == "s1")
            .unwrap_or_else(|| panic!("{view}"))["cards"]
            .clone()
    };
    assert_eq!(cards(&web)[0]["goal"], "扫描", "{web}");
    assert_eq!(cards(&web), cards(&site.json));
    let task_of = |view: &Value| {
        let t = view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["goal"] == "扫描")
            .unwrap();
        (
            t["id"].clone(),
            t["goal"].clone(),
            t["state"].clone(),
            t["files"].clone(),
            t["actual"].clone(),
            t["machine"].clone(),
            t["agent"].clone(),
            t["session"].clone(),
        )
    };
    assert_eq!(task_of(&web), task_of(&site.json));
}

/// 问题页读主干上的内容；没装插件时说清楚，页面照样打得开。
#[test]
fn the_issues_page_shows_what_main_has() {
    let lab = Lab::new("issues");
    let addr = lab.start();
    assert!(get(addr, "/issues").1.contains("/issues.js"));
    let missing = get_json(addr, "/api/issues");
    assert_eq!(missing["ok"], false, "{missing}");
    assert!(!missing["message"].as_str().unwrap().is_empty());

    lab.real_plugin("aigit-issue", "aigit-issue");
    let repo = lab.repo();
    lab.aigit(
        &repo,
        &[
            "issue",
            "new",
            "slow",
            "--area",
            "web",
            "--title",
            "慢",
            "--what",
            "要一分钟",
        ],
    );
    assert_eq!(get_json(addr, "/api/issues")["issues"], json!([]));
    lab.aigit(&repo, &["land", "-m", "记下来"]);
    let said = get_json(addr, "/api/issues");
    assert_eq!(said["issues"][0]["title"], "慢", "{said}");
    assert_eq!(said["issues"][0]["body"], "**现象：** 要一分钟");
}

/// 插件依赖：`aigit-web` 要求 `aigit-card` 已安装并在当前仓库启用。
#[test]
fn web_requires_card_plugin_installed_and_enabled() {
    let lab = Lab::new("require-card");
    lab.remove_plugin("card");
    // 没装 aigit-card 程序时，install 和 start 都拒绝并返回 missing_dependency。
    let (ok, inst) = lab.try_aigit(&lab.repo(), &["web", "install"], None);
    assert!(!ok, "{inst}");
    assert_eq!(inst["error"], "missing_dependency", "{inst}");
    let (ok, st) = lab.try_aigit(&lab.repo(), &["web", "start"], None);
    assert!(!ok, "{st}");
    assert_eq!(st["error"], "missing_dependency", "{st}");

    // 放上真实 aigit-card 程序，但尚未 `card install` 启用，同样拒绝。
    lab.real_plugin("aigit-card", "aigit-card");
    let (ok, inst) = lab.try_aigit(&lab.repo(), &["web", "install"], None);
    assert!(!ok, "{inst}");
    assert_eq!(inst["error"], "missing_dependency", "{inst}");
    let (ok, st) = lab.try_aigit(&lab.repo(), &["web", "start"], None);
    assert!(!ok, "{st}");
    assert_eq!(st["error"], "missing_dependency", "{st}");

    // 运行 `aigit card install` 启用后，web 的 install 和 start 立刻可用。
    lab.aigit(&lab.repo(), &["card", "install"]);
    let (ok, inst) = lab.try_aigit(&lab.repo(), &["web", "install"], None);
    assert!(ok, "{inst}");
    let addr = lab.start();
    assert_eq!(get_json(addr, "/api/work")["ok"], true);
}
