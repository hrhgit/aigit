//! `formal/README.md` “设计要补的”第 2、4、6、7、8、9 条定下来的做法（写在
//! `docs/plus/upstream/gaps.md`）：每条一个确定的测试。

mod base;
mod identity;
mod round3;
mod round4;
mod round4_extra;

use crate::net::Faults;
use crate::world::Sim;
use aigit_upstream::local::State;
use aigit_upstream::machine::SERVER_SEQ;

fn state(sim: &Sim, i: usize) -> State {
    State::open(&sim.ms[i].repo.join(".git/aigit")).unwrap()
}

fn alarm_kinds(sim: &Sim, i: usize) -> Vec<String> {
    let alarms = state(sim, i).alarms().unwrap();
    alarms.into_iter().map(|(kind, _, _)| kind).collect()
}

fn server_entries(sim: &Sim) -> Vec<serde_json::Value> {
    let q = sim.w.ok(&sim.w.server, &["queue", "ls", "--all"]);
    q["entries"].as_array().cloned().unwrap_or_default()
}

/// 机器 `i` 改一行、请求落地，本机处理程序问过 hook（答还要等）。
fn request(sim: &Sim, i: usize, text: &str) -> String {
    let m = &sim.ms[i];
    let v = sim.w.edit(m, "f0.txt", 1, text)["published"]
        .as_str()
        .unwrap()
        .to_string();
    sim.w.ok(&m.wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(m);
    v
}

// 第 2 条：送上去、回答丢了，服务器退回了它，请求号又过了服务器保存的 7 天。
// 重连后认下服务器上那一条和它的结果，不再排一次；本机照抄服务器的原因。
// 之后作者再请求一次同一版，是新的一次，照常排。
#[test]
fn expired_request_id_does_not_queue_twice() {
    let mut sim = Sim::new("gap-expired", 1, 21);
    sim.pass(0, Faults::none(), None).unwrap();
    let v = request(&sim, 0, "a");
    sim.w.deny(true);
    let mut m = sim.machine(0);
    let mut link = crate::net::FakeLink::new(&sim.net, &sim.server, m.run.clone());
    link.lose_answer_of = Some("enqueue".into());
    assert!(m.pass(&mut link).is_err(), "回答丢了");
    sim.w.server_queue_run();
    // 服务器的请求号过期：它记的号都删掉。
    let db = rusqlite::Connection::open(sim.w.server.join("aigit/state.db")).unwrap();
    db.execute("DELETE FROM requests", []).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    let mine: Vec<_> = server_entries(&sim)
        .into_iter()
        .filter(|e| e["version"] == v.as_str())
        .collect();
    assert_eq!(mine.len(), 1, "不再排一次：{mine:?}");
    let local = sim.w.local_entries(&sim.ms[0]);
    assert_eq!(local[0]["state"], "rejected", "{local:?}");
    let reason = local[0]["detail"].to_string() + local[0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains(crate::common::DENY_TEXT),
        "照抄服务器的原因：{reason}"
    );

    sim.w.deny(false);
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v], "再请求一次照常落地");
}

// 第 4 条：本机取消已经送上去的请求先问服务器：服务器取消成了才放行；服务器已经
// 落了时在线取消报 `cancel_refused` 并保留等待状态，断网取消报 `cancel_pending`、
// 联网同步后以主干为准并记警报 `cancel_late:…`。
#[test]
fn local_cancel_is_forwarded_or_reported_late() {
    let mut sim = Sim::new("gap-cancel", 1, 22);
    request(&sim, 0, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let entry = sim.w.local_entries(&sim.ms[0])[0]["entry"].to_string();
    sim.w.ok(&sim.ms[0].repo, &["queue", "cancel", &entry]);
    assert_eq!(server_entries(&sim)[0]["state"], "canceled");
    sim.w.server_queue_run();
    assert!(sim.w.server_landings().is_empty(), "取消了的不落地");

    // 服务器已经落了：在线取消直接以 `cancel_refused` 拒绝，同步后认出落地。
    let v = request(&sim, 0, "b");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let local = sim.w.local_entries(&sim.ms[0]);
    let entry = local.last().unwrap()["entry"].to_string();
    let refused = sim
        .w
        .aigit(&sim.ms[0].repo, &["queue", "cancel", &entry, "--json"]);
    assert_ne!(refused.code, 0, "服务器已落地应拒绝取消：{}", refused.out);
    assert_eq!(refused.json["error"], "cancel_refused", "{}", refused.out);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v.clone()], "服务器已经落了");
    assert_eq!(
        sim.w.local_entries(&sim.ms[0]).last().unwrap()["state"],
        "landed"
    );
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), sim.w.main_of(&sim.w.server));

    // 断网取消返回 `cancel_pending`，断网期间服务器落地 -> 联网同步后本机认出落地并记 `cancel_late`。
    request(&sim, 0, "c");
    sim.pass(0, Faults::none(), None).unwrap();
    let last_local = sim.w.local_entries(&sim.ms[0]).last().unwrap().clone();
    let entry2 = last_local["entry"].to_string();
    let v2 = last_local["version"].as_str().unwrap().to_string();
    let repo0 = sim.ms[0].repo.clone();
    let good_url = sim.w.git(&repo0, &["config", "remote.origin.url"]);
    sim.w.git(
        &repo0,
        &["config", "remote.origin.url", "/no/such/repo.git"],
    );
    let pend = sim.w.aigit(&repo0, &["queue", "cancel", &entry2, "--json"]);
    assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    sim.w.server_queue_run();
    sim.w
        .git(&repo0, &["config", "remote.origin.url", &good_url]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v2, v]);
    assert_eq!(
        sim.w.local_entries(&sim.ms[0]).last().unwrap()["state"],
        "landed"
    );
    assert!(
        alarm_kinds(&sim, 0)
            .iter()
            .any(|k| k.starts_with("cancel_late:")),
        "断网取消晚了要报警：{:?}",
        alarm_kinds(&sim, 0)
    );
    assert_eq!(sim.w.main_of(&repo0), sim.w.main_of(&sim.w.server));
}

// 第 6 条：读服务器事件的位置只是个记号。服务器的事件从头来过（重建、从备份
// 恢复），本机记的位置比服务器最后一个还大：从头读，别的机器的改动照样拿到。
#[test]
fn server_events_starting_over_are_read_again() {
    let mut sim = Sim::new("gap-events", 2, 23);
    sim.pass(0, Faults::none(), None).unwrap();
    state(&sim, 0).set_meta(SERVER_SEQ, "1000000").unwrap();
    sim.w.edit(&sim.ms[1], "f1.txt", 1, "beta");
    let theirs = sim.w.change(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    let shown = sim.w.aigit(&sim.ms[0].repo, &["show", &theirs, "--json"]);
    assert_eq!(shown.code, 0, "别的机器的改动拿进来了：{}", shown.out);
    assert!(state(&sim, 0).seq(SERVER_SEQ).unwrap() < 1000000);
}

// 第 7、8 条：落地只由服务器的队列产生。本机 main 分支上手写带落地说明行的提交
// 由本机 `take_in` 当场拒收：本机主干不动、`mirror` 报 `landing_outside`、
// 服务器主干不动、upstream 不送上服务器。
// `aigit.preLand` 没配好的警报不用连网也记。
#[test]
fn landing_lines_from_a_machine_are_refused() {
    let mut sim = Sim::new("gap-forged", 1, 24);
    let repo = sim.ms[0].repo.clone();
    let before = sim.w.main_of(&sim.w.server);
    std::fs::write(repo.join("f2.txt"), "forged\n").unwrap();
    sim.w.git(&repo, &["add", "f2.txt"]);
    let msg = "looks landed\n\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567";
    sim.w.git(&repo, &["commit", "-q", "-m", msg]);
    let st = sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo), before, "本机主干不动");
    assert_eq!(st["mirror"]["state"], "apart", "{st}");
    assert_eq!(st["mirror"]["reason"], "landing_outside", "{st}");
    assert_eq!(st["mirror"]["alarm"], true, "{st}");
    assert_eq!(sim.w.main_of(&sim.w.server), before, "服务器主干不收");
    assert!(
        alarm_kinds(&sim, 0).is_empty(),
        "本机已拒收，upstream 不应送上去记警报：{:?}",
        alarm_kinds(&sim, 0)
    );
    let machine = sim.machine(0).machine_id().unwrap().unwrap();
    let pushed = sim
        .w
        .cmd(std::path::Path::new("git"), &sim.w.server)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/aigit/upstream/in/{machine}"),
        ])
        .status()
        .unwrap();
    assert!(!pushed.success(), "upstream 不应把被拒提交推上服务器");

    sim.w.git(
        &repo,
        &["config", "--replace-all", "aigit.preLand", "other"],
    );
    sim.down[0] = true;
    assert!(sim.pass(0, Faults::none(), None).is_err(), "断网");
    assert!(alarm_kinds(&sim, 0).contains(&"not_installed".to_string()));
}

// 第 9 条：服务器主干被 git 退回。本机主干还带着退掉的提交：不送回去（不然
// 服务器主干又被带回原处），报警 `rewound` 并停下；人照警报把本机 main 退到
// 服务器的主干之后，两边接着同步。
#[test]
fn server_rewind_is_not_undone_by_a_machine() {
    let mut sim = Sim::new("gap-rewind", 1, 25);
    let start = sim.w.main_of(&sim.w.server);
    request(&sim, 0, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    let landed = sim.w.main_of(&sim.w.server);
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), landed);

    let server = sim.w.server.clone();
    sim.w
        .git(&server, &["update-ref", "refs/heads/main", &start]);
    sim.w
        .git(&server, &["update-ref", "refs/aigit/main", &start]);
    sim.w.ok(&server, &["queue", "ls"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&server), start, "服务器的退回不被带回去");
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    let repo = sim.ms[0].repo.clone();
    let upstream = aigit_upstream::up::UPSTREAM_MAIN;
    sim.w.git(&repo, &["reset", "-q", "--keep", upstream]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo), start);
    assert!(!alarm_kinds(&sim, 0).contains(&"rewound".to_string()));
    sim.w.edit(&sim.ms[0], "f3.txt", 2, "after");
    request(&sim, 0, "c");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo), sim.w.main_of(&server), "接着同步");
}

// 回归 #36：enqueue 送上去但回答丢了（本机记为 sending，还没有 server_entry），
// 随后本机取消请求：下次同步必须到服务器上找到号并取消，绝不能让已取消的版本落地。
#[test]
fn cancel_after_lost_enqueue_answer_cancels_on_server() {
    let mut sim = Sim::new("gap-cancel-sending", 1, 26);
    sim.pass(0, Faults::none(), None).unwrap();
    let _v = request(&sim, 0, "a");
    let mut m = sim.machine(0);
    let mut link = crate::net::FakeLink::new(&sim.net, &sim.server, m.run.clone());
    link.lose_answer_of = Some("enqueue".into());
    assert!(m.pass(&mut link).is_err(), "enqueue 回答应丢失");
    assert_eq!(server_entries(&sim).len(), 1, "服务器已经排进队列");
    let st = state(&sim, 0);
    let sending = st.requests(&["sending"]).unwrap();
    assert_eq!(sending.len(), 1, "本机应记为 sending");
    assert_eq!(sending[0].server_entry, None);

    let entry = sending[0].entry.to_string();
    sim.w.ok(&sim.ms[0].repo, &["queue", "cancel", &entry]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        server_entries(&sim)[0]["state"],
        "canceled",
        "服务器上的请求应被取消"
    );
    sim.w.server_queue_run();
    assert!(sim.w.server_landings().is_empty(), "已取消的版本不能落地");
}

// 回归 #53：手写假说明行在本机被 `take_in` 拒收（`mirror` 记 `landing_outside`、不送上服务器），
// 退回 `refs/aigit/upstream/main` 后 `mirror` 恢复对齐；另测真实主干冲突记下 `main_conflict` 后，
// 退回 `refs/aigit/upstream/main` 并再同步：`main_conflict` 必须清除。
#[test]
fn main_conflict_clears_after_reset_to_upstream_main() {
    let mut sim = Sim::new("gap-main-conflict-reset", 2, 27);
    let repo = sim.ms[0].repo.clone();
    let before = sim.w.main_of(&sim.w.server);
    std::fs::write(repo.join("f2.txt"), "forged\n").unwrap();
    sim.w.git(&repo, &["add", "f2.txt"]);
    let msg = "looks landed\n\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567";
    sim.w.git(&repo, &["commit", "-q", "-m", msg]);
    let st = sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo), before, "本机主干不动");
    assert_eq!(st["mirror"]["state"], "apart", "{st}");
    assert_eq!(st["mirror"]["reason"], "landing_outside", "{st}");
    assert_eq!(sim.w.main_of(&sim.w.server), before, "服务器主干不动");
    assert!(
        alarm_kinds(&sim, 0).is_empty(),
        "本机已拒收，upstream 不应送上去：{:?}",
        alarm_kinds(&sim, 0)
    );
    let machine = sim.machine(0).machine_id().unwrap().unwrap();
    let pushed = sim
        .w
        .cmd(std::path::Path::new("git"), &sim.w.server)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/aigit/upstream/in/{machine}"),
        ])
        .status()
        .unwrap();
    assert!(!pushed.success(), "upstream 不应把被拒提交推上服务器");

    let upstream = aigit_upstream::up::UPSTREAM_MAIN;
    sim.w.git(&repo, &["reset", "-q", "--keep", upstream]);
    let reset_st = sim.w.ok(&repo, &["status"]);
    assert_eq!(reset_st["mirror"]["state"], "level", "{reset_st}");

    // 真实冲突记下 main_conflict 后，退回 refs/aigit/upstream/main 并再同步：main_conflict 必须清除。
    request(&sim, 1, "from-beta");
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let srv_after = sim.w.main_of(&sim.w.server);
    let content = std::fs::read_to_string(repo.join("f0.txt")).unwrap();
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    lines[0] = "from-alpha".into();
    commit_on_main(&sim, 0, "f0.txt", &(lines.join("\n") + "\n"));
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(
        alarm_kinds(&sim, 0).contains(&"main_conflict".to_string()),
        "真实冲突应记 main_conflict 警报：{:?}",
        alarm_kinds(&sim, 0)
    );

    sim.w.git(&repo, &["reset", "-q", "--keep", upstream]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo), srv_after);
    assert!(
        !alarm_kinds(&sim, 0).contains(&"main_conflict".to_string()),
        "本机主干退回服务器主干后 main_conflict 应清除：{:?}",
        alarm_kinds(&sim, 0)
    );
}

fn commit_on_main(sim: &Sim, i: usize, file: &str, text: &str) -> String {
    let repo = &sim.ms[i].repo;
    std::fs::write(repo.join(file), text).unwrap();
    sim.w.git(repo, &["add", file]);
    sim.w
        .git(repo, &["commit", "-q", "-m", &format!("git {file}")]);
    sim.w.ok(repo, &["status"]);
    sim.w.main_of(repo)
}

fn rewind_server(sim: &Sim, to: &str) {
    let server = sim.w.server.clone();
    sim.w.git(&server, &["update-ref", "refs/heads/main", to]);
    sim.w.git(&server, &["update-ref", "refs/aigit/main", to]);
}

// Lean 第 14 条（`rewind_undone_by_code_seen` / `rewind_kept`）：服务器连续退回两次。
// 场景 A：同步停在拉回之后、跟上之前（未带着第一次退掉的提交），`seen` 必须移到退回后的主干，
// 不然第二次退回时认不出已跟上的提交，会送回去撤销退回。
// 场景 B：人照第一次 `rewound` 警报 `reset` 之后再同步，`seen` 也必须跟上，拦住第二次退回。
#[test]
fn double_rewind_keeps_seen_updated_and_blocks_second_push() {
    // 场景 A：对应 Counter.lean 的 `rewindRun`。
    let mut sim = Sim::new("gap-double-rewind-a", 3, 28);
    let s0 = sim.w.main_of(&sim.w.server);
    let c1 = commit_on_main(&sim, 1, "m1.txt", "c1\n");
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), c1);

    // 机器 0 只拉回 `c1`（模拟在跟上之前停掉）：`seen` 记成 `c1`，本机主干仍在 `s0`。
    {
        let m0 = sim.machine(0);
        let mut link = crate::net::FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        let fetched = aigit_upstream::up::fetch_main(&m0, &mut link).unwrap();
        assert_eq!(fetched.as_deref(), Some(c1.as_str()));
        assert_eq!(sim.w.main_of(&sim.ms[0].repo), s0);
    }

    // 服务器第一次退回到 s0；机器 0 同步（没带着 c1，直接接受 s0 并移 `seen`）。
    rewind_server(&sim, &s0);
    sim.pass(0, Faults::none(), None).unwrap();

    // 机器 2 推上 c2；机器 0 同步并跟上 c2。
    let c2 = commit_on_main(&sim, 2, "m2.txt", "c2\n");
    sim.pass(2, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), c2);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), c2);

    // 服务器第二次退回到 s0；机器 0 再同步：绝不能把 c2 送回去。
    rewind_server(&sim, &s0);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        s0,
        "连续退回两次时，第二次退掉的提交不能被送回去"
    );
    assert!(
        alarm_kinds(&sim, 0).contains(&"rewound".to_string()),
        "第二次退回应记 rewound 警报：{:?}",
        alarm_kinds(&sim, 0)
    );

    // 场景 B：人照第一次 rewound 警报 reset 后再遇到第二次退回。
    let mut sim = Sim::new("gap-double-rewind-b", 2, 29);
    let s0 = sim.w.main_of(&sim.w.server);
    request(&sim, 0, "first");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    rewind_server(&sim, &s0);
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    let repo0 = sim.ms[0].repo.clone();
    let upstream = aigit_upstream::up::UPSTREAM_MAIN;
    sim.w.git(&repo0, &["reset", "-q", "--keep", upstream]);
    sim.w.ok(&repo0, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(!alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    request(&sim, 1, "second");
    sim.pass(1, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let l2 = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&repo0), l2);

    rewind_server(&sim, &s0);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        s0,
        "reset 后第二次退回也不能被撤销"
    );
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));
}

// Lean 第 14 条（`rewind_undone_if_unseen`）：本机推上去的提交、回答丢了还没拉回就被服务器退回，
// 服务器记着被退掉的 tip，下次本机再推时拒收并报 rewound，不会撤销退回。
#[test]
fn unseen_pushed_commit_rewound_on_server_is_not_pushed_back() {
    let mut sim = Sim::new("gap-rewind-unseen", 1, 30);
    let s0 = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();

    let c0 = commit_on_main(&sim, 0, "unseen.txt", "c0\n");
    {
        let mut m = sim.machine(0);
        let mut link = crate::net::FakeLink::new(&sim.net, &sim.server, m.run.clone());
        link.lose_answer_of = Some("main_in".into());
        assert!(m.pass(&mut link).is_err(), "main_in 回答应丢失");
    }
    assert_eq!(sim.w.main_of(&sim.w.server), c0, "服务器已收下 c0");
    assert_eq!(
        sim.machine(0)
            .run
            .rev(aigit_upstream::mainline::SEEN_MAIN)
            .unwrap()
            .as_deref(),
        Some(s0.as_str()),
        "回答丢了，本机从未见过 c0"
    );

    // 本机还没拉回，服务器就被退回到 s0。
    rewind_server(&sim, &s0);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        s0,
        "服务器应记住被退掉的提交，拒收 c0，不撤销退回"
    );
    assert!(
        alarm_kinds(&sim, 0).contains(&"rewound".to_string()),
        "被服务器以 rewound 拒收后本机应记 rewound 警报：{:?}",
        alarm_kinds(&sim, 0)
    );

    // 本机照提示退回服务器主干后，新提交可以正常推上去。
    let repo0 = sim.ms[0].repo.clone();
    sim.w.git(
        &repo0,
        &["reset", "-q", "--keep", aigit_upstream::up::UPSTREAM_MAIN],
    );
    sim.w.ok(&repo0, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(!alarm_kinds(&sim, 0).contains(&"rewound".to_string()));
    let c1 = commit_on_main(&sim, 0, "fresh.txt", "c1\n");
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), c1, "新提交照常并进主干");
}

// Lean 第 15 条（`queued_twice_after_db_loss`）：`state.db` 丢了 `sending` 写入使请求回到 `new`，
// 服务器上那条已经被退回且请求号已过期：服务器 `show` 里最后一条的请求号就是本条请求时，
// 不论状态都认下，绝不再排一次；之后作者再发一次新请求照常排。
#[test]
fn db_loss_reverting_sending_to_new_does_not_queue_twice() {
    let mut sim = Sim::new("gap-db-loss", 1, 31);
    sim.pass(0, Faults::none(), None).unwrap();
    let v = request(&sim, 0, "a");
    sim.w.deny(true);
    {
        let mut m = sim.machine(0);
        let mut link = crate::net::FakeLink::new(&sim.net, &sim.server, m.run.clone());
        link.lose_answer_of = Some("enqueue".into());
        assert!(m.pass(&mut link).is_err(), "enqueue 回答应丢失");
    }
    sim.w.server_queue_run();

    // 服务器 7 天请求号过期，且本机 state.db 丢掉 sending 写入回到 new。
    let srv_db = rusqlite::Connection::open(sim.w.server.join("aigit/state.db")).unwrap();
    srv_db.execute("DELETE FROM requests", []).unwrap();
    let st = state(&sim, 0);
    st.db
        .execute("UPDATE requests SET state='new', server_entry=NULL", [])
        .unwrap();

    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.local_queue_run(&sim.ms[0]);
    let mine: Vec<_> = server_entries(&sim)
        .into_iter()
        .filter(|e| e["version"] == v.as_str())
        .collect();
    assert_eq!(
        mine.len(),
        1,
        "state.db 丢 sending 后不能再排一次：{mine:?}"
    );
    let local = sim.w.local_entries(&sim.ms[0]);
    assert_eq!(local[0]["state"], "rejected", "{local:?}");
    let reason = local[0]["detail"].to_string() + local[0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains(crate::common::DENY_TEXT),
        "照抄服务器的原因：{reason}"
    );

    // 作者重新请求落地同一版（新的本机队列号）：应正常排队落地。
    sim.w.deny(false);
    sim.w.ok(&sim.ms[0].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[0]);
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v], "新一次请求照常落地");
}
