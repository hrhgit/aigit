//! 首页的工作记录：真的服务和中心，请求记录由假的 `aigit-agent`、`aigit-message` 给。
use crate::common::{Lab, Sse, get, get_json};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 按子命令各答一个文件的假插件；改文件就是改它的回答。
fn answers(lab: &Lab, name: &str, replies: &[(&str, Value)]) -> PathBuf {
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
    json!({"agent": "codex", "session": "s1", "dir": "/w", "start": start, "end": end,
        "state": state, "text": text, "text_cut": false, "reply": "做好了", "reply_cut": false,
        "last_seen": start})
}

#[test]
fn a_request_its_landing_and_its_end_reach_the_page() {
    let lab = Lab::new("work");
    let now = aigit_web::now();
    let long = "长".repeat(600);
    let replies = answers(
        &lab,
        "agent",
        &[
            (
                "status",
                json!({"ok": true, "installed": true, "dirs": [], "alarms": []}),
            ),
            (
                "sessions",
                json!({"ok": true, "sessions": [{"agent": "codex", "session": "s1", "dir": "/w", "title": "修一处"}]}),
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
    use aigit_plugin_kit::testing::{build_bin, copy_bin};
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
        let bin = build_bin(Path::new(crate::common::WEB), name, name);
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
        Path::new(crate::common::WEB),
        "aigit-host-codex",
        "aigit-agent-codex",
    );
    let program = lab.bin_dir.join(bin.file_name().unwrap());
    copy_bin(&bin, &program);
    let input =
        json!({"cwd":dir,"hook_event_name":"UserPromptSubmit","session_id":"s1","prompt":"原话"});
    let hook = lab.exec(
        program,
        &dir,
        &["hook", "UserPromptSubmit"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(hook.code, 0, "{hook:?}");
    lab.aigit(&dir, &["card", "new", "--goal", "扫描", "--file", "src/"]);
    lab.aigit(&dir, &["message", "setup"]);
    lab.aigit(&dir, &["multi", "run", "--once"]);
    let web = get_json(lab.start(), "/api/work");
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
            .unwrap()["cards"]
            .clone()
    };
    assert_eq!(cards(&web)[0]["goal"], "扫描", "{web}");
    assert_eq!(cards(&web), cards(&site.json));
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
