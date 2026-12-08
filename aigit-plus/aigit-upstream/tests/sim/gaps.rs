//! `formal/README.md` “设计要补的”第 2、4、6、7、8、9 条定下来的做法（写在
//! `docs/plus/upstream/gaps.md`）：每条一个确定的测试。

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

// 第 4 条：本机取消已经送上去的请求，服务器上也取消；服务器已经落了时取消
// 不了，以主干为准，记警报 `cancel_late:…`。
#[test]
fn local_cancel_is_forwarded_or_reported_late() {
    let mut sim = Sim::new("gap-cancel", 1, 22);
    request(&sim, 0, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let entry = sim.w.local_entries(&sim.ms[0])[0]["entry"].to_string();
    sim.w.ok(&sim.ms[0].repo, &["queue", "cancel", &entry]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(server_entries(&sim)[0]["state"], "canceled");
    sim.w.server_queue_run();
    assert!(sim.w.server_landings().is_empty(), "取消了的不落地");

    let v = request(&sim, 0, "b");
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let local = sim.w.local_entries(&sim.ms[0]);
    let entry = local.last().unwrap()["entry"].to_string();
    sim.w.ok(&sim.ms[0].repo, &["queue", "cancel", &entry]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.server_landings(), vec![v.clone()], "服务器已经落了");
    assert!(
        alarm_kinds(&sim, 0)
            .iter()
            .any(|k| k.starts_with("cancel_late:")),
        "取消晚了要报警：{:?}",
        alarm_kinds(&sim, 0)
    );
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), sim.w.main_of(&sim.w.server));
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

// 第 7、8 条：落地只由服务器的队列产生。本机 main 分支上的提交带着落地的说明行
// （手写的，或者本机中心自己落了地）时服务器不收，本机报警，两边主干都不动。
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
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), before, "服务器主干不收");
    let st = state(&sim, 0);
    let alarms = st.alarms().unwrap();
    let text = alarms
        .iter()
        .find(|(k, _, _)| k == "main_conflict")
        .map(|(_, t, _)| t.clone())
        .unwrap_or_default();
    assert!(text.contains("landing_outside"), "报警说明原因：{alarms:?}");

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

// 回归 #53：本机 main 分支因冲突或 landing_outside 记下 main_conflict 后，
// 人按提示把本机 main 退回 refs/aigit/upstream/main 并再同步：main_conflict 必须清除。
#[test]
fn main_conflict_clears_after_reset_to_upstream_main() {
    let mut sim = Sim::new("gap-main-conflict-reset", 1, 27);
    let repo = sim.ms[0].repo.clone();
    std::fs::write(repo.join("f2.txt"), "forged\n").unwrap();
    sim.w.git(&repo, &["add", "f2.txt"]);
    let msg = "looks landed\n\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567";
    sim.w.git(&repo, &["commit", "-q", "-m", msg]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(
        alarm_kinds(&sim, 0).contains(&"main_conflict".to_string()),
        "应记 main_conflict 警报"
    );

    let upstream = aigit_upstream::up::UPSTREAM_MAIN;
    sim.w.git(&repo, &["reset", "-q", "--keep", upstream]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(
        !alarm_kinds(&sim, 0).contains(&"main_conflict".to_string()),
        "本机主干退回服务器主干后 main_conflict 应清除：{:?}",
        alarm_kinds(&sim, 0)
    );
}
