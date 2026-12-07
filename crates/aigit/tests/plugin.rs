//! Plugins: programs from outside that are asked before a landing, and
//! programs that are told what happened. Each is the file in `hooks/` for
//! its point, or a program `aigit-<name>` named in the configuration.
mod common;
use common::*;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ASK: &str = "aigit.preLand";
const TELL: &str = "aigit.onEvent";

/// A work directory with one line changed.
fn work(lab: &Lab, name: &str, line: usize) -> PathBuf {
    let dir = lab.connect(name);
    lab.set_line(&dir, "f.txt", line, name);
    dir
}

/// A lab in which nothing is started in the background: the test runs the
/// queue and hands the events over itself.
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

/// A plugin, named for events, that keeps whatever it is handed in the file
/// of its name.
fn keeper(lab: &Lab, name: &str) {
    let file = lab.root.join(name);
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\ncat >> '{}'",
        file.display()
    );
    lab.plugin(name, &script);
    lab.name_plugin(TELL, name);
}

/// What a keeper was handed: one event a line.
fn kept(lab: &Lab, name: &str) -> Vec<Value> {
    let lines = log(lab, name);
    let whole = |line: &str| serde_json::from_str::<Value>(line).ok();
    lines.lines().filter_map(whole).collect()
}

fn hand_over(lab: &Lab) -> Value {
    lab.ok(&lab.repo(), &["plugin", "run"])
}

/// How one program stands, from `aigit plugin ls`.
fn listed(lab: &Lab, name: &str) -> Value {
    let all = lab.ok(&lab.repo(), &["plugin", "ls"]);
    let rows = all["plugins"].as_array().cloned().unwrap_or_default();
    let found = rows.into_iter().find(|row| row["name"] == name);
    found.unwrap_or(Value::Null)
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
    assert!(entry["detail"]["by"].is_null(), "{entry}");
    assert_eq!(log(&lab, "asked"), "");
}

// 65. 一个程序说“还要等”：请求停在一边，写明是谁；重问时从头把每个程序再问一遍。
#[test]
fn a_program_that_says_wait_is_asked_again_and_so_are_the_others() {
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
    assert!(
        said(&entry).contains("aigit-two") && said(&entry).contains("not yet"),
        "{entry}"
    );
    let waiting = lab.events().into_iter().find(|e| e["kind"] == "waiting");
    assert_eq!(waiting.unwrap()["data"]["by"], "two");

    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(log(&lab, "asked"), "one\ntwo\none\ntwo\n");
}

// 等着的请求，它的版本被别人用别的办法放进了主干（提交说明里写着是哪个改动的哪个版本）：
// 请求记成已落地，不再等，也不再落一次。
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

// 67. 登记了要告诉事件的程序：从 aigit 第一次看到这个登记起，之后发生的事件按顺序交给它，
//     之前的不补送；没有新事件就不叫它。
#[test]
fn events_are_handed_to_whoever_is_named_from_then_on() {
    let lab = quiet_lab("told");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    let before = lab.events().len();
    assert!(before > 0);

    keeper(&lab, "watch");
    lab.set_line(&dir, "f.txt", 3, "more");
    lab.ok(&dir, &["publish"]); // the first command since it was named
    let handed = hand_over(&lab);
    assert_eq!(handed["running"], false, "{handed}");
    let got = kept(&lab, "watch");
    let all = lab.events();
    assert_eq!(got, all[before..].to_vec(), "what happened since, in order");
    assert!(got.iter().any(|event| event["kind"] == "version"));
    assert_eq!(handed["told"]["aigit-watch"], got.len());

    let handed = hand_over(&lab);
    assert_eq!(handed["told"]["aigit-watch"], 0, "{handed}");
    assert_eq!(kept(&lab, "watch").len(), got.len());
}

// 68. 程序没接住（以失败结束）：位置不动，同一批事件下次再交给它；别的程序不受影响、不重复收到。
#[test]
fn a_program_that_fails_is_handed_the_same_events_again() {
    let lab = quiet_lab("again");
    lab.git(&lab.repo(), &["config", "aigit.eventRetry", "0"]);
    let dir = work(&lab, "a", 2);
    let once = lab.root.join("failed-once");
    let shaky = format!(
        "cat >> '{}'\nif [ ! -e '{o}' ]; then : > '{o}'; echo cannot >&2; exit 3; fi",
        lab.root.join("shaky").display(),
        o = once.display()
    );
    lab.plugin("shaky", &shaky);
    lab.name_plugin(TELL, "shaky");
    keeper(&lab, "steady");
    lab.ok(&dir, &["publish"]);

    hand_over(&lab);
    let steady = kept(&lab, "steady");
    assert!(!steady.is_empty());
    assert_eq!(kept(&lab, "shaky"), steady, "handed them, and said no");
    let row = listed(&lab, "shaky");
    assert_eq!(row["behind"], steady.len(), "{row}");
    assert_eq!(row["failed"]["tries"], 1, "{row}");
    assert_eq!(row["failed"]["seq"], steady[0]["seq"], "{row}");
    assert!(
        row["failed"]["why"]
            .as_str()
            .unwrap_or("")
            .contains("cannot"),
        "{row}"
    );
    let row = listed(&lab, "steady");
    assert_eq!(row["behind"], 0, "{row}");
    assert!(row["failed"].is_null(), "{row}");

    hand_over(&lab);
    let twice: Vec<Value> = steady.iter().chain(steady.iter()).cloned().collect();
    assert_eq!(kept(&lab, "shaky"), twice);
    assert_eq!(
        kept(&lab, "steady"),
        steady,
        "not held back, and not told twice"
    );
    let row = listed(&lab, "shaky");
    assert_eq!(row["behind"], 0, "{row}");
    assert!(row["failed"].is_null(), "{row}");
}

// 69. 没接住的程序过一阵再试（默认一分钟起，越来越久），这期间不反复叫它。
#[test]
fn a_program_that_failed_is_left_alone_for_a_while() {
    let lab = quiet_lab("later");
    lab.plugin("broken", &format!("{}\nexit 1", note(&lab, "tried", "x")));
    lab.name_plugin(TELL, "broken");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    hand_over(&lab);
    assert_eq!(log(&lab, "tried"), "x\n");
    hand_over(&lab);
    assert_eq!(log(&lab, "tried"), "x\n", "not again so soon");

    lab.git(&lab.repo(), &["config", "aigit.eventRetry", "0"]);
    hand_over(&lab);
    assert_eq!(log(&lab, "tried"), "x\nx\n");
    assert_eq!(listed(&lab, "broken")["failed"]["tries"], 2);
}

// 70. 程序迟迟不结束：到时间（aigit.eventTimeout，默认 60 秒）就终止，算没接住。
#[test]
fn a_program_that_does_not_end_is_stopped() {
    let lab = quiet_lab("slow");
    lab.git(&lab.repo(), &["config", "aigit.eventTimeout", "1"]);
    lab.plugin("slow", "sleep 30");
    lab.name_plugin(TELL, "slow");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    let started = Instant::now();
    hand_over(&lab);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    let row = listed(&lab, "slow");
    assert!(
        row["failed"]["why"].as_str().unwrap_or("").contains("1 秒"),
        "{row}"
    );
}

// 71. 没有人去运行“送事件”：留下事件的那条命令自己在后台拉起它。
#[test]
fn nobody_has_to_start_the_handing_over() {
    let lab = Lab::new("auto");
    keeper(&lab, "watch");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    lab.wait_until("the plugin to be told", || {
        kept(&lab, "watch")
            .iter()
            .any(|event| event["kind"] == "version")
    });
}

// 71（续）. 有一个在送的时候，后面留下事件的命令不再起新的：在送的那个结束前会再看
//     一眼，把新来的也送掉。后台程序的日志长了就从头写，不会一直长下去。
#[test]
fn while_one_hands_over_no_other_is_started() {
    let lab = Lab::new("busy");
    let (a, b) = (work(&lab, "a", 1), work(&lab, "b", 3));
    let (started, go) = (lab.root.join("started"), lab.root.join("go"));
    // It takes what it is handed once it is let go (and gives up waiting
    // after a while, should the test die before that).
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\ntouch '{}'\nn=0\nwhile [ ! -e '{}' ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done\ncat >> '{}'",
        started.display(),
        go.display(),
        lab.root.join("slow").display()
    );
    lab.plugin("slow", &script);
    lab.name_plugin(TELL, "slow");
    let log = lab.data().join("plugin.log");
    fs::write(&log, "x".repeat(2 << 20)).unwrap();

    // Nobody waits for the one in the background, not even a caller that
    // reads the command's output through a pipe, as this test does.
    let begun = Instant::now();
    lab.ok(&a, &["publish"]);
    lab.wait_until("the plugin to be started", || started.exists());
    lab.ok(&b, &["publish"]);
    assert!(begun.elapsed() < Duration::from_secs(20), "waited for it");
    // Time for another one, had it been started, to say that it found one at work.
    std::thread::sleep(Duration::from_millis(500));
    fs::write(&go, "").unwrap();
    let second = lab.change(&b);
    lab.wait_until("the events of the second command", || {
        let of_second = |event: &Value| event["kind"] == "version" && event["change"] == second;
        kept(&lab, "slow").iter().any(of_second)
    });
    let said = fs::read_to_string(&log).unwrap();
    assert!(said.len() < 1 << 20, "the log is {} long", said.len());
    assert!(!said.contains("已经有一个"), "{said}");
}

// 78. docs/plugins/examples 里的示例插件 aigit-tell：改动撞上别的改动时在它的目录里留一张便条，
//     撞上的地方没有了就拿走；便条不算进改动。
#[test]
fn the_example_plugin_leaves_a_note_where_changes_collide() {
    let python = std::process::Command::new("python3")
        .arg("--version")
        .output();
    if !python.is_ok_and(|out| out.status.success()) {
        eprintln!("skipped: no python3 here");
        return;
    }
    let lab = quiet_lab("example");
    let example =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/plugins/examples/aigit-tell");
    let bin = lab.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(example, bin.join("aigit-tell")).unwrap();
    let installed = lab.run(&lab.repo(), &["tell", "install"], &[], None);
    assert_eq!(installed.code, 0, "{} {}", installed.out, installed.err);

    let before = lab.line(&lab.repo(), "f.txt", 2);
    let (a, b) = (work(&lab, "a", 2), work(&lab, "b", 2));
    lab.ok(&a, &["publish", "--title", "the first"]);
    let version = lab.ok(&b, &["publish"])["status"]["version"]["commit"].clone();
    hand_over(&lab);
    let note = "AIGIT-CONFLICT.txt";
    let (of_a, of_b) = (lab.read(&a, note), lab.read(&b, note));
    assert!(
        of_a.contains("f.txt") && of_a.contains(&lab.change(&b)[..8]),
        "{of_a}"
    );
    assert!(
        of_b.contains("the first") && of_b.contains(&a.display().to_string()),
        "{of_b}"
    );

    // The note is no part of the change, and nothing git sees as new.
    lab.set_line(&b, "f.txt", 2, &before);
    lab.set_line(&b, "f.txt", 8, "b");
    let next = lab.ok(&b, &["publish"])["status"]["version"]["commit"].clone();
    assert_ne!(next, version, "{next}");
    let commit = next.as_str().unwrap();
    let files = lab.git(&b, &["ls-tree", "-r", "--name-only", commit]);
    assert!(!files.contains(note), "{files}");
    assert!(!lab.status(&b).contains(note), "{}", lab.status(&b));

    // No collision any more: the notes are taken away.
    hand_over(&lab);
    assert!(!a.join(note).exists() && !b.join(note).exists());

    let removed = lab.run(&lab.repo(), &["tell", "uninstall"], &[], None);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);
    let (_, named) = lab.git_code(&lab.repo(), &["config", "--get-all", TELL]);
    assert!(!named.contains("tell"), "{named}");
}

// 72. 被告诉事件的程序不拿着 aigit 的任何锁，可以运行任何 aigit 命令：
//     hook 里“不能等”的那些标记不传给它。
#[test]
fn a_program_told_of_events_may_run_any_command_of_ours() {
    let lab = quiet_lab("free");
    let dir = work(&lab, "a", 2);
    let root = lab.root.display();
    let script = format!(
        "cat > /dev/null\necho \"${{AIGIT_HOOK:-none}} ${{AIGIT_NESTED:-none}} ${{GIT_DIR:-none}}\" > '{root}/env'\n[ -d \"$AIGIT_DIR\" ] || exit 6\n\"$AIGIT_EXE\" -C '{}' status --json > '{root}/status' || exit 5\n\"$AIGIT_EXE\" dirs --json > '{root}/dirs' || exit 4",
        dir.display()
    );
    lab.plugin("doer", &script);
    lab.name_plugin(TELL, "doer");
    lab.ok(&dir, &["publish"]);
    // Started from where a hook's marks are set, as when a hook of ours or
    // of git's ran the command that left the events.
    let git_dir = lab.repo().join(".git");
    let marks = [
        ("AIGIT_HOOK", "pre-land"),
        ("GIT_DIR", git_dir.to_str().unwrap()),
    ];
    let handed = lab.run(&lab.repo(), &["plugin", "run"], &marks, None);
    assert_eq!(handed.code, 0, "{} {}", handed.out, handed.err);
    assert!(
        listed(&lab, "doer")["failed"].is_null(),
        "{}",
        listed(&lab, "doer")
    );
    assert_eq!(log(&lab, "env"), "none none none\n");
    let status: Value = serde_json::from_str(&log(&lab, "status")).unwrap();
    assert_eq!(status["ok"], true);
    // Where it is started, a command of ours finds the repository by itself.
    let dirs: Value = serde_json::from_str(&log(&lab, "dirs")).unwrap();
    assert_eq!(dirs["dirs"].as_array().map(Vec::len), Some(1), "{dirs}");
}

// 73. 同一时刻只有一个程序在送：第二个立刻返回，事件不会送两遍。
#[test]
fn events_are_handed_over_by_one_at_a_time() {
    let lab = quiet_lab("one");
    keeper(&lab, "watch");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    let at = lab.root.join("pause");
    fs::create_dir_all(&at).unwrap();
    let pause = format!("tell={}", at.display());
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let envs = [("AIGIT_TEST_PAUSE", pause.as_str())];
            lab.run(&lab.repo(), &["plugin", "run"], &envs, None)
        });
        lab.wait_until("the first to hold the events", || {
            at.join("reached").exists()
        });
        let second = hand_over(&lab);
        assert_eq!(second["running"], true, "{second}");
        assert_eq!(kept(&lab, "watch"), Vec::<Value>::new());
        fs::write(at.join("go"), "").unwrap();
        let first = first.join().unwrap();
        assert_eq!(first.json["running"], false, "{} {}", first.out, first.err);
    });
    let got = kept(&lab, "watch");
    let mut seqs: Vec<i64> = got.iter().filter_map(|e| e["seq"].as_i64()).collect();
    let all = seqs.len();
    seqs.dedup();
    assert!(all > 0 && seqs.len() == all, "{got:?}");
}

// 74. hooks/on-event 这个文件同样收到事件；aigit plugin ls 列出每个点上登记的程序和各自的情况。
#[test]
fn the_file_in_hooks_is_told_too_and_everyone_is_listed() {
    let lab = quiet_lab("listed");
    let file = lab.root.join("file");
    lab.hook_at("on-event", &format!("cat >> '{}'", file.display()));
    lab.plugin("judge", "exit 0");
    lab.name_plugin(ASK, "judge");
    lab.name_plugin(ASK, "ghost");
    keeper(&lab, "watch");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["publish"]);
    hand_over(&lab);
    assert!(!kept(&lab, "file").is_empty());
    assert_eq!(kept(&lab, "file"), kept(&lab, "watch"));

    let all = lab.ok(&lab.repo(), &["plugin", "ls"]);
    let rows: Vec<(String, String, bool)> = all["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap_or("").to_string();
            (text("point"), text("name"), row["problem"].is_string())
        })
        .collect();
    let want = [
        ("pre-land", "judge", false),
        ("pre-land", "ghost", true),
        ("on-event", "", false),
        ("on-event", "watch", false),
    ];
    let want: Vec<_> = want
        .iter()
        .map(|(p, n, bad)| (p.to_string(), n.to_string(), *bad))
        .collect();
    assert_eq!(rows, want, "{all}");
    let judge = listed(&lab, "judge");
    assert!(
        Path::new(judge["path"].as_str().unwrap()).ends_with("bin/aigit-judge"),
        "{judge}"
    );
    let text = lab.text(&lab.repo(), &["plugin", "ls"]);
    assert!(text.contains("落地前问 aigit-judge"), "{text}");
    assert!(text.contains("aigit-ghost：没有找到程序"), "{text}");
    assert!(text.contains("有事件时告诉 hooks/on-event"), "{text}");
}

// 75. aigit dirs 列出这个仓库里用着 aigit 的工作目录，和各自正在做的改动。
#[test]
fn the_work_directories_are_listed_with_what_is_done_in_them() {
    let lab = Lab::new("dirs");
    let a = work(&lab, "a", 2);
    let b = lab.connect("b");
    lab.ok(&a, &["publish", "--title", "first"]);
    let change = lab.change(&a);
    assert!(!change.is_empty());
    let all = lab.ok(&lab.repo(), &["dirs"]);
    let row = |dir: &Path| {
        let rows = all["dirs"].as_array().cloned().unwrap_or_default();
        let same = |row: &Value| row["dir"].as_str().is_some_and(|at| Path::new(at) == dir);
        rows.into_iter().find(same).unwrap_or(Value::Null)
    };
    assert_eq!(row(&a)["change"], change, "{all}");
    assert_eq!(row(&a)["title"], "first");
    assert_eq!(row(&a)["branch"], "aigit/a");
    assert!(row(&b).is_object() && row(&b)["change"].is_null(), "{all}");
}

// 76. 谁都没登记时，什么都不多做：不起送事件的程序，不留它的文件。
#[test]
fn with_nobody_named_nothing_is_started() {
    let lab = Lab::new("nobody");
    let dir = work(&lab, "a", 2);
    lab.ok(&dir, &["land"]);
    lab.settle();
    assert!(!lab.data().join("plugin.log").exists());
    assert!(!lab.data().join("event.lock").exists());
    assert_eq!(
        lab.ok(&lab.repo(), &["plugin", "ls"])["plugins"],
        serde_json::json!([])
    );
}

// 程序登记之后的第一条命令自己做的事（这里是把 git 的提交并进主干），也交给这个程序。
#[test]
fn what_the_first_command_does_is_handed_to_a_program_named_before_it() {
    let lab = quiet_lab("told-first");
    let repo = lab.repo();
    keeper(&lab, "watch");
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "by git"]);
    let handed = hand_over(&lab);
    let got = kept(&lab, "watch");
    assert!(
        got.iter().any(|event| event["kind"] == "main_advanced"),
        "{handed} {got:?}"
    );
}
