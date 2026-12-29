//! 跨机换机交接：基于已记版本与草稿同步，核对真实文件和 git 对象。
use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, copy_bin};
use serde_json::{Value, json};
use std::{fs, path::Path};

const BIN: &str = env!("CARGO_BIN_EXE_aigit-card");
const REF: &str = "refs/aigit/facts/card";

#[path = "handoff/delivery.rs"]
mod delivery;
#[path = "handoff/golden.rs"]
mod golden;

fn install(repo: &mut TestRepo) {
    repo.set_env("AIGIT_NO_RUNNER", "1");
    copy_bin(
        &repo.aigit,
        repo.bin_dir.join(repo.aigit.file_name().unwrap()),
    );
    copy_bin(BIN, repo.bin_dir.join(Path::new(BIN).file_name().unwrap()));
    repo.init_aigit();
    repo.aigit(&repo.repo, &["card", "install"]);
}

fn machine(seed: &TestRepo, remote: &Path, name: &str, drafts: bool) -> TestRepo {
    let mut repo = TestRepo::from_seed("card-handoff", name, BIN, &seed.repo);
    repo.git(
        &repo.repo,
        &["remote", "set-url", "origin", remote.to_str().unwrap()],
    );
    repo.config("aigit.machineName", name);
    for bin in ["aigit-multi", "aigit-versions"] {
        let path = build_bin(Path::new(BIN), bin, bin);
        copy_bin(&path, repo.bin_dir.join(path.file_name().unwrap()));
    }
    install(&mut repo);
    let mut args = vec!["multi", "install", "origin"];
    if !drafts {
        args.push("--no-drafts");
    }
    repo.aigit(&repo.repo, &args);
    repo.aigit(&repo.repo, &["multi", "stop"]);
    repo
}

struct Trio {
    _seed: TestRepo,
    a: TestRepo,
    b: TestRepo,
    c: TestRepo,
}

impl Trio {
    fn new(name: &str, initial_files: &[(&str, &[u8])], drafts: bool) -> Self {
        let seed = TestRepo::new("card-handoff", name, BIN);
        if initial_files.is_empty() {
            seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
        } else {
            for (rel, bytes) in initial_files {
                let full = seed.repo.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(&full, bytes).unwrap();
            }
            seed.git(&seed.repo, &["add", "."]);
            seed.git(&seed.repo, &["commit", "-qm", "init"]);
        }
        let remote = seed.root.join("remote.git");
        let path = remote.to_str().unwrap();
        seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
        seed.git(&seed.repo, &["push", "-q", path, "main"]);
        let a = machine(&seed, &remote, "alpha", drafts);
        let b = machine(&seed, &remote, "beta", drafts);
        let c = machine(&seed, &remote, "gamma", drafts);
        for repo in [&c, &b, &a] {
            sync(repo);
        }
        Self {
            _seed: seed,
            a,
            b,
            c,
        }
    }

    fn dispatch_to_beta(&self, goal: &str) -> String {
        let sent = self.a.aigit(
            &self.a.repo,
            &[
                "card", "new", "--goal", goal, "--on", "beta", "--to", "demo", "--model", "demo",
                "--effort", "high",
            ],
        );
        let id = sent["card"]["id"].as_str().unwrap().to_owned();
        sync(&self.a);
        sync(&self.b);
        id
    }
}

fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}

fn refresh(repo: &TestRepo) {
    let out = repo.aigit_raw(
        &repo.repo,
        &["card", "multi-facts"],
        &[],
        Some(json!({"op":"refresh","protocol":1}).to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
}

fn relay(from: &TestRepo, worker: &TestRepo, to: &TestRepo) {
    sync(from);
    sync(worker);
    refresh(worker);
    sync(worker);
    sync(to);
}

fn claim(repo: &TestRepo, id: &str, dir: &Path) -> RunOut {
    repo.aigit_raw(
        &repo.repo,
        &["card", "start", id, "--dir", dir.to_str().unwrap()],
        &[],
        None,
    )
}

fn show(repo: &TestRepo, id: &str) -> Value {
    repo.aigit(&repo.repo, &["card", "show", id])["card"].clone()
}

/// 回归：2026-12-29-card-move-skips-edit
#[test]
fn handoff_applies_first_matching_paragraph_without_skipping_edit() {
    let initial = "one\na\nb\nc\nold\nd\ne\nf\ntwo\na\nb\nc\nnew\nd\ne\nf\nend\n";
    let expected = "one\na\nb\nc\nnew\nd\ne\nf\ntwo\na\nb\nc\nnew\nd\ne\nf\nend\n";
    let trio = Trio::new("skips-edit", &[("repeat.txt", initial.as_bytes())], true);
    let id = trio.dispatch_to_beta("相似段落换机");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    fs::write(trio.b.repo.join("repeat.txt"), expected).unwrap();
    sync(&trio.b);
    sync(&trio.c);

    trio.c
        .aigit(&trio.c.repo, &["card", "move", &id, "--on", "gamma"]);
    relay(&trio.c, &trio.b, &trio.c);

    let started = claim(&trio.c, &id, &trio.c.repo);
    assert_eq!(started.code, 0, "{started:?}");
    assert_eq!(started.json["card"]["state"], "active");
    assert_eq!(
        fs::read_to_string(trio.c.repo.join("repeat.txt")).unwrap(),
        expected
    );
}

/// 回归：2026-12-29-card-move-drops-commits
#[test]
fn handoff_carries_committed_unlanded_uncommitted_and_new_files() {
    let trio = Trio::new("drops-commits", &[("base.txt", b"init\n")], true);
    let id = trio.dispatch_to_beta("带已提交未落地改动换机");
    let work_b = trio.b.connect("work-b");
    assert_eq!(claim(&trio.b, &id, &work_b).code, 0);

    fs::write(work_b.join("committed.txt"), "committed-but-unlanded\n").unwrap();
    trio.b.git(&work_b, &["add", "committed.txt"]);
    trio.b.git(&work_b, &["commit", "-qm", "local commit"]);
    fs::write(work_b.join("loose.txt"), "uncommitted\n").unwrap();
    fs::create_dir_all(work_b.join("sub")).unwrap();
    fs::write(work_b.join("sub/added.txt"), "brand-new\n").unwrap();
    sync(&trio.b);
    sync(&trio.c);

    trio.c
        .aigit(&trio.c.repo, &["card", "move", &id, "--on", "gamma"]);
    relay(&trio.c, &trio.b, &trio.c);

    let work_c = trio.c.connect("work-c");
    let started = claim(&trio.c, &id, &work_c);
    assert_eq!(started.code, 0, "{started:?}");
    assert_eq!(started.json["card"]["state"], "active");
    assert_eq!(
        fs::read_to_string(work_c.join("committed.txt")).unwrap(),
        "committed-but-unlanded\n"
    );
    assert_eq!(
        fs::read_to_string(work_c.join("loose.txt")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(
        fs::read_to_string(work_c.join("sub/added.txt")).unwrap(),
        "brand-new\n"
    );
}

/// 回归：2026-12-29-card-move-non-utf8
#[test]
fn handoff_transfers_non_utf8_and_binary_files_intact() {
    let trio = Trio::new("non-utf8", &[("base.txt", b"init\n")], true);
    let id = trio.dispatch_to_beta("非 UTF-8 文件换机");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    let latin1 = b"caf\xe9\n";
    let binary = [0u8, 1, 2, 0xff, 0xfe, 0x80];
    fs::write(trio.b.repo.join("latin1.txt"), latin1).unwrap();
    fs::write(trio.b.repo.join("raw.bin"), binary).unwrap();
    sync(&trio.b);
    sync(&trio.c);

    trio.c
        .aigit(&trio.c.repo, &["card", "move", &id, "--on", "gamma"]);
    relay(&trio.c, &trio.b, &trio.c);

    let started = claim(&trio.c, &id, &trio.c.repo);
    assert_eq!(started.code, 0, "{started:?}");
    assert_eq!(started.json["card"]["state"], "active");
    assert_eq!(fs::read(trio.c.repo.join("latin1.txt")).unwrap(), latin1);
    assert_eq!(fs::read(trio.c.repo.join("raw.bin")).unwrap(), binary);
}

/// 回归：2026-12-29-card-handoff-context-growth（多机连续来回换机）
#[test]
fn repeated_cross_machine_moves_append_structured_history_linearly() {
    let trio = Trio::new("multi-hops", &[("notes.txt", b"v0\n")], true);
    let id = trio.dispatch_to_beta("连续换机");
    let mut current_dir = trio.b.connect("hop-0");
    assert_eq!(claim(&trio.b, &id, &current_dir).code, 0);

    let mut sizes = Vec::new();
    for hop in 1..=4 {
        let (from, to, to_name) = if hop % 2 == 1 {
            (&trio.b, &trio.c, "gamma")
        } else {
            (&trio.c, &trio.b, "beta")
        };
        fs::write(current_dir.join("notes.txt"), format!("v{hop}\n")).unwrap();
        from.aigit(&from.repo, &["card", "move", &id, "--on", to_name]);
        sync(from);
        sync(to);
        let card = show(to, &id);
        let handoff = &card["handoff"];
        assert!(handoff["base"].is_string(), "{handoff}");
        assert!(handoff["version"].is_string(), "{handoff}");
        assert!(handoff.get("patch").is_none(), "{handoff}");
        assert!(handoff.get("context").is_none(), "{handoff}");
        let hist = handoff["history"].as_array().unwrap();
        assert_eq!(hist.len(), hop, "{handoff}");
        sizes.push(handoff.to_string().len());
        let next_dir = to.connect(&format!("hop-{hop}"));
        let started = claim(to, &id, &next_dir);
        assert_eq!(started.code, 0, "{started:?}");
        assert_eq!(
            fs::read_to_string(next_dir.join("notes.txt")).unwrap(),
            format!("v{hop}\n")
        );
        // 原机器目录保留上一任的内容。
        assert_eq!(
            fs::read_to_string(current_dir.join("notes.txt")).unwrap(),
            format!("v{hop}\n")
        );
        current_dir = next_dir;
    }
    assert!(sizes[3] < sizes[0] * 4 + 256, "sizes={sizes:?}");
}

/// 回归：2026-12-29-card-snapshot-keeps-handoff（交接内容不含大补丁，接手后原机器快照清理 handoff 并变小）
#[test]
fn source_machine_snapshot_drops_handoff_and_shrinks_after_takeover() {
    let trio = Trio::new("shrink-snapshot", &[("base.txt", b"init\n")], true);
    let id = trio.dispatch_to_beta("大文件换机并清理快照");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    fs::write(trio.b.repo.join("big.bin"), vec![b'x'; 100_000]).unwrap();
    sync(&trio.b);
    sync(&trio.c);

    trio.c
        .aigit(&trio.c.repo, &["card", "move", &id, "--on", "gamma"]);
    relay(&trio.c, &trio.b, &trio.c);

    let before_blob = trio.b.git(&trio.b.repo, &["cat-file", "blob", REF]);
    let before_size = before_blob.len();
    assert!(
        before_size < 10_000,
        "快照不应再携带 10 万字节补丁，实际 {before_size}"
    );
    let before_json: Value = serde_json::from_str(&before_blob).unwrap();
    let before_card = before_json["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap();
    assert!(before_card.get("handoff").is_some(), "{before_card}");

    let started = claim(&trio.c, &id, &trio.c.repo);
    assert_eq!(started.code, 0, "{started:?}");
    assert_eq!(
        fs::read(trio.c.repo.join("big.bin")).unwrap().len(),
        100_000
    );
    sync(&trio.c);
    sync(&trio.b);
    refresh(&trio.b);

    let after_takeover = trio.b.git(&trio.b.repo, &["cat-file", "blob", REF]);
    assert!(
        after_takeover.len() < before_size,
        "接手后原机器快照应变小：before={before_size}, after={}",
        after_takeover.len(),
    );

    let wrote = trio.c.aigit_raw(
        &trio.c.repo,
        &["card", "done", &id, "--result", "做完了"],
        &[(
            "AIGIT_CARD_EXECUTION",
            started.json["card"]["execution"].as_str().unwrap(),
        )],
        None,
    );
    assert_eq!(wrote.code, 0, "{wrote:?}");
    let revision = started.json["card"]["dispatch_revision"].as_str().unwrap();
    trio.c
        .aigit(&trio.c.repo, &["card", "end", &id, "--expect", revision]);
    sync(&trio.c);
    sync(&trio.b);
    refresh(&trio.b);

    let after_blob = trio.b.git(&trio.b.repo, &["cat-file", "blob", REF]);
    let after_size = after_blob.len();
    let after_json: Value = serde_json::from_str(&after_blob).unwrap();
    let after_card = after_json["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap();
    assert!(
        after_card.get("handoff").is_none(),
        "接手后原机器快照不应再带 handoff：{after_card}"
    );
    assert_eq!(after_card["result"], "做完了");
    assert!(
        after_size < 10_000,
        "收场后快照仍不应带上大文件，实际 {after_size}"
    );
}

/// 要求 3：未开草稿同步时换机直接拒绝，原任务照旧进行，不能先停下再拒绝。
#[test]
fn move_is_rejected_without_drafts_and_keeps_original_card_active() {
    let trio = Trio::new("no-drafts", &[("a.txt", b"init\n")], false);
    let id = trio.dispatch_to_beta("未开草稿换机");
    assert_eq!(claim(&trio.b, &id, &trio.b.repo).code, 0);
    sync(&trio.b);
    sync(&trio.c);

    // 1. 在原执行机本机直接 move：拒绝且保持 active。
    let local_refused = trio.b.aigit_raw(
        &trio.b.repo,
        &["card", "move", &id, "--on", "gamma"],
        &[],
        None,
    );
    assert_eq!(
        local_refused.json["error"], "no_drafts",
        "{local_refused:?}"
    );
    let after_local = show(&trio.b, &id);
    assert_eq!(after_local["state"], "active", "{after_local}");
    assert!(after_local["on"].is_null(), "{after_local}");

    // 2. 在第三台机器发起 move：当场拒绝且原卡不变。
    let remote_refused = trio.c.aigit_raw(
        &trio.c.repo,
        &["card", "move", &id, "--on", "gamma"],
        &[],
        None,
    );
    assert_eq!(
        remote_refused.json["error"], "no_drafts",
        "{remote_refused:?}"
    );
    assert_eq!(show(&trio.b, &id)["state"], "active");

    // 3. 即使发起方看到旧的草稿开启状态发出了中继请求，原执行机关闭草稿后收到请求也直接拒绝且不先停卡。
    let trio2 = Trio::new("no-drafts-relay", &[("a.txt", b"init\n")], true);
    let id2 = trio2.dispatch_to_beta("中途关草稿");
    assert_eq!(claim(&trio2.b, &id2, &trio2.b.repo).code, 0);
    sync(&trio2.b);
    sync(&trio2.c);
    // 乙关掉草稿同步但不推送新现状单，丙仍以为乙开着草稿于是发出中继 move。
    trio2.b.config("aigit-multi.drafts", "off");
    let queued = trio2.c.aigit_raw(
        &trio2.c.repo,
        &["card", "move", &id2, "--on", "gamma"],
        &[],
        None,
    );
    assert_eq!(queued.code, 0, "{queued:?}");
    relay(&trio2.c, &trio2.b, &trio2.c);

    let still = show(&trio2.b, &id2);
    assert_eq!(still["state"], "active", "{still}");
    assert!(still["on"].is_null(), "{still}");
    let ops = show(&trio2.c, &id2)["operations"].clone();
    let refused = ops
        .as_object()
        .unwrap()
        .values()
        .any(|op| op["response"]["error"] == "no_drafts");
    assert!(refused, "{ops}");
}

/// 要求 2：版本对象未到齐时继续等待不显示已开工；合并冲突时指出具体文件且不显示已开工。
#[test]
fn receiver_waits_for_missing_version_and_reports_conflict_files_without_starting() {
    let trio = Trio::new("wait-and-conflict", &[("shared.txt", b"orig\n")], true);
    let id = trio.dispatch_to_beta("等待对象与冲突核对");
    let work_b = trio.b.connect("work-b");
    assert_eq!(claim(&trio.b, &id, &work_b).code, 0);
    fs::write(work_b.join("shared.txt"), "from beta\n").unwrap();
    fs::write(work_b.join("source-only.txt"), "source work").unwrap();
    sync(&trio.b);
    sync(&trio.a);
    let moving = trio
        .a
        .aigit(&trio.a.repo, &["card", "move", &id, "--on", "gamma"]);
    let request = moving["request"].as_str().unwrap();
    sync(&trio.a);
    sync(&trio.b);
    refresh(&trio.b);

    // 只把卡片快照喂给丙，不把草稿版本对象同步过去：丙必须等待而不能显示已开工。
    let beta_id = trio.b.aigit(&trio.b.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let gamma_id = trio.c.aigit(&trio.c.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = trio.b.git(&trio.b.repo, &["cat-file", "blob", REF]);
    let snap_file = trio.c.root.join("beta-card.json");
    fs::write(&snap_file, &snap).unwrap();
    let oid = trio.c.git(
        &trio.c.repo,
        &["hash-object", "-w", snap_file.to_str().unwrap()],
    );
    let rec = trio.c.aigit_raw(
        &trio.c.repo,
        &["card", "multi-facts"],
        &[],
        Some(
            json!({"protocol":1,"op":"receive","machine":gamma_id,"sources":{(&beta_id):oid}})
                .to_string()
                .as_bytes(),
        ),
    );
    assert_eq!(rec.code, 0, "{rec:?}");

    let work_c = trio.c.connect("work-c");
    let waiting = claim(&trio.c, &id, &work_c);
    assert_eq!(waiting.json["error"], "handoff_waiting", "{waiting:?}");
    let card = show(&trio.c, &id);
    assert_eq!(card["state"], "waiting", "{card}");
    assert_eq!(card["dir"], "", "{card}");

    // 正常同步让草稿版本到达丙，但丙目录有冲突修改：必须报出冲突文件名且不能显示已开工。
    sync(&trio.b);
    sync(&trio.c);
    fs::write(work_c.join("shared.txt"), "from gamma\n").unwrap();
    fs::write(work_c.join("target-only.txt"), "target work").unwrap();
    let conflict = claim(&trio.c, &id, &work_c);
    assert_eq!(conflict.json["error"], "conflict", "{conflict:?}");
    assert!(
        conflict.json["message"]
            .as_str()
            .unwrap_or_default()
            .contains("shared.txt"),
        "{conflict:?}"
    );
    let card = show(&trio.c, &id);
    assert_eq!(card["state"], "paused", "{card}");
    assert_eq!(card["dir"], "", "{card}");
    assert_eq!(
        fs::read_to_string(work_c.join("shared.txt")).unwrap(),
        "from gamma\n"
    );
    assert_eq!(
        fs::read_to_string(work_b.join("shared.txt")).unwrap(),
        "from beta\n"
    );

    assert_eq!(
        fs::read_to_string(work_b.join("source-only.txt")).unwrap(),
        "source work"
    );
    assert_eq!(
        fs::read_to_string(work_c.join("target-only.txt")).unwrap(),
        "target work"
    );
    assert!(!work_c.join("source-only.txt").exists());

    // 丙把拒绝接手写进快照。只能由保有原目录的乙恢复，丙不能再认领。
    relay(&trio.c, &trio.b, &trio.c);
    let source = show(&trio.b, &id);
    assert_eq!(source["state"], "active", "{source}");
    assert_eq!(source["dir"], work_b.to_str().unwrap(), "{source}");
    let clean_c = trio.c.connect("clean-c");
    let retry = claim(&trio.c, &id, &clean_c);
    assert!(
        matches!(retry.json["error"].as_str(), Some("not_queued" | "changed")),
        "{retry:?}"
    );
    sync(&trio.a);
    let op = &show(&trio.a, &id)["operations"][request];
    assert_eq!(op["response"]["error"], "conflict", "{op}");
    assert!(
        op["response"]["message"]
            .as_str()
            .unwrap()
            .contains("shared.txt")
    );

    trio.b
        .aigit(&trio.b.repo, &["card", "move", &id, "--on", "gamma"]);
    sync(&trio.b);
    sync(&trio.c);
    fs::write(clean_c.join("target-only.txt"), "independent work").unwrap();
    assert_eq!(claim(&trio.c, &id, &clean_c).code, 0);
    assert_eq!(
        fs::read_to_string(clean_c.join("target-only.txt")).unwrap(),
        "independent work"
    );
    assert_eq!(
        fs::read_to_string(clean_c.join("source-only.txt")).unwrap(),
        "source work"
    );
    assert_eq!(
        fs::read_to_string(clean_c.join("shared.txt")).unwrap(),
        "from beta\n"
    );
}

#[test]
fn old_directory_and_session_cannot_finish_after_returning_to_the_same_machine() {
    let trio = Trio::new("old-execution", &[], true);
    let (b, c) = (&trio.b, &trio.c);
    let id = trio.dispatch_to_beta("换回原机之后拒收旧结果");
    let old_dir = b.connect("first");
    let first = claim(b, &id, &old_dir);
    assert_eq!(first.code, 0, "{first:?}");
    b.aigit(&b.repo, &["card", "move", &id, "--on", "gamma"]);
    sync(b);
    sync(c);
    assert_eq!(claim(c, &id, &c.repo).code, 0);
    c.aigit(&c.repo, &["card", "move", &id, "--on", "beta"]);
    sync(c);
    sync(b);
    let new_dir = b.connect("second");
    let second = claim(b, &id, &new_dir);
    assert_eq!(second.code, 0, "{second:?}");
    let first_token = first.json["card"]["execution"].as_str().unwrap();
    let token = second.json["card"]["execution"].as_str().unwrap();
    assert_ne!(token, first_token);

    let late = b.aigit_raw(
        &old_dir,
        &["card", "done", &id, "--result", "旧会话迟到"],
        &[
            ("AIGIT_AGENT", "demo/old"),
            ("AIGIT_CARD_EXECUTION", first_token),
        ],
        None,
    );
    assert_eq!(late.json["error"], "changed", "{late:?}");
    let wrong_dir = b.aigit_raw(
        &old_dir,
        &["card", "done", &id, "--result", "目录已过期"],
        &[("AIGIT_CARD_EXECUTION", token)],
        None,
    );
    assert_eq!(wrong_dir.json["error"], "changed", "{wrong_dir:?}");
    let late_block = b.aigit_raw(
        &old_dir,
        &["card", "stop", &id, "--blocked", "旧轮次报告阻塞"],
        &[("AIGIT_CARD_EXECUTION", first_token)],
        None,
    );
    assert_eq!(late_block.json["error"], "changed", "{late_block:?}");
    let current = show(b, &id);
    assert_eq!(current["state"], "active");
    assert!(current["result"].is_null(), "{current}");
}

#[test]
fn old_snapshot_cannot_route_a_request_back_to_the_previous_machine() {
    let trio = Trio::new("replay-execution", &[], true);
    let (a, b, c) = (&trio.a, &trio.b, &trio.c);
    let id = trio.dispatch_to_beta("重放旧的执行机状态");
    assert_eq!(claim(b, &id, &b.repo).code, 0);
    sync(b);
    sync(a);
    let bid = b.aigit(&b.repo, &["status"])["machine"].clone();
    let cid = c.aigit(&c.repo, &["status"])["machine"].clone();
    let old = b.git(&b.repo, &["rev-parse", REF]);

    b.aigit(&b.repo, &["card", "stop", &id]);
    sync(b);
    sync(a);
    let replay = |source: &str| {
        let result = a.aigit_raw(
            &a.repo,
            &["card", "multi-facts"],
            &[],
            Some(
                json!({
                    "protocol": 1, "op": "receive",
                    "machine": a.aigit(&a.repo, &["status"])["machine"],
                    "sources": { (bid.as_str().unwrap()): source },
                })
                .to_string()
                .as_bytes(),
            ),
        );
        assert_eq!(result.code, 0, "{result:?}");
        assert_eq!(
            result.json["result"]["peer_errors"][0]["error"], "stale_snapshot",
            "{result:?}"
        );
    };
    replay(&old);
    let paused = show(a, &id);
    assert_eq!(paused["state"], "paused", "{paused}");
    assert_eq!(paused["worker_machine"], bid);

    b.aigit(&b.repo, &["card", "move", &id, "--on", "gamma"]);
    sync(b);
    sync(c);
    assert_eq!(claim(c, &id, &c.repo).code, 0);
    sync(c);
    sync(a);
    assert_eq!(show(a, &id)["worker_machine"], cid);
    replay(&old);
    assert_eq!(show(a, &id)["worker_machine"], cid);
    let drop = a.aigit_raw(&a.repo, &["card", "drop", &id], &[], None);
    assert_eq!(drop.json["error"], "worker_unavailable", "{drop:?}");

    sync(a);
    assert_eq!(show(a, &id)["worker_available"], true);
    let drop = a.aigit(&a.repo, &["card", "drop", &id]);
    assert_eq!(drop["machine"], cid, "{drop}");
    relay(a, c, a);
    assert_eq!(show(c, &id)["reason"], "dropped");
}

#[test]
fn handoff_fetches_fixed_version_after_source_publishes_a_new_draft() {
    let trio = Trio::new("pinned-version", &[], true);
    let (b, c) = (&trio.b, &trio.c);
    let id = trio.dispatch_to_beta("交接固定版本");
    assert_eq!(claim(b, &id, &b.repo).code, 0);
    fs::write(b.repo.join("unique.txt"), "original\n").unwrap();
    b.aigit(&b.repo, &["card", "move", &id, "--on", "gamma"]);
    let offer = show(b, &id);
    let version = offer["handoff"]["version"].as_str().unwrap();
    fs::write(b.repo.join("unique.txt"), "later\n").unwrap();
    let newer = b.aigit(&b.repo, &["publish"]);
    assert_ne!(newer["carried_version"], version);

    sync(b);
    let machine = b.aigit(&b.repo, &["status"])["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    let pin = format!("refs/aigit/v/pin-{machine}/{version}");
    let remote = trio._seed.root.join("remote.git");
    let remote = remote.to_str().unwrap();
    assert_eq!(
        b.git(&b.repo, &["--git-dir", remote, "rev-parse", &pin]),
        version
    );
    // 现状单已到，但固定引用暂时取不到。恢复同一个引用后应重试原现状单。
    b.git(&b.repo, &["--git-dir", remote, "update-ref", "-d", &pin]);
    for _ in 0..3 {
        sync(c);
    }
    assert_ne!(c.git_try(&c.repo, &["cat-file", "-e", version]).code, 0);
    let waiting = claim(c, &id, &c.repo);
    assert_eq!(waiting.json["error"], "handoff_waiting", "{waiting:?}");
    sync(&trio.a);
    let unverified = show(&trio.a, &id);
    assert_eq!(unverified["confirmed"], false, "{unverified}");
    b.git(&b.repo, &["--git-dir", remote, "update-ref", &pin, version]);
    sync(c);
    assert_eq!(c.git_try(&c.repo, &["cat-file", "-e", version]).code, 0);
    assert_eq!(claim(c, &id, &c.repo).code, 0);
    assert_eq!(
        fs::read_to_string(c.repo.join("unique.txt")).unwrap(),
        "original\n"
    );
    assert_eq!(
        fs::read_to_string(b.repo.join("unique.txt")).unwrap(),
        "later\n"
    );
    relay(c, b, c);
    assert!(show(b, &id)["handoff"].is_null());
    assert!(
        b.git(&b.repo, &["for-each-ref", "refs/aigit/draft-pins"])
            .is_empty()
    );
    assert_ne!(
        b.git_try(
            &b.repo,
            &["--git-dir", remote, "show-ref", "--verify", &pin]
        )
        .code,
        0
    );
    assert!(
        c.git(
            &c.repo,
            &[
                "for-each-ref",
                &format!("refs/aigit/remote/origin/v/pin-{machine}/{version}")
            ]
        )
        .is_empty()
    );
}
