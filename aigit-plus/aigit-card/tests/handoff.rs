//! 跨机换机交接：基于已记版本与草稿同步，核对真实文件和 git 对象。
use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, copy_bin};
use serde_json::{Value, json};
use std::{fs, path::Path};

const BIN: &str = env!("CARGO_BIN_EXE_aigit-card");
const REF: &str = "refs/aigit/facts/card";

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

    assert_eq!(claim(&trio.c, &id, &trio.c.repo).code, 0);
    assert_eq!(
        fs::read(trio.c.repo.join("big.bin")).unwrap().len(),
        100_000
    );
    trio.c
        .aigit(&trio.c.repo, &["card", "done", &id, "--result", "做完了"]);
    trio.c.aigit(&trio.c.repo, &["card", "end", &id]);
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
    assert!(
        after_size < before_size,
        "接手后原机器快照应变小：before={before_size}, after={after_size}"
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
    trio.b
        .aigit(&trio.b.repo, &["card", "move", &id, "--on", "gamma"]);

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
    assert_eq!(card["state"], "waiting", "{card}");
    assert_eq!(card["dir"], "", "{card}");
    assert_eq!(
        fs::read_to_string(work_c.join("shared.txt")).unwrap(),
        "from gamma\n"
    );

    // 换一个干净目录认领：立刻成功开工并正确接入内容。
    let clean_c = trio.c.connect("clean-c");
    let ok = claim(&trio.c, &id, &clean_c);
    assert_eq!(ok.code, 0, "{ok:?}");
    assert_eq!(ok.json["card"]["state"], "active");
    assert_eq!(
        fs::read_to_string(clean_c.join("shared.txt")).unwrap(),
        "from beta\n"
    );
}
