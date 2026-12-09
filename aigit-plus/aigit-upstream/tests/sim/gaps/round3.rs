//! 第三轮审查修补（S4 剩余两半、M10、M12、M13 等）的模拟测试。

use crate::net::{FakeLink, Faults};
use crate::world::Sim;
use aigit_upstream::link::{Link, LinkError, LinkResult};
use aigit_upstream::local::State;
use aigit_upstream::up::UPSTREAM_MAIN;
use serde_json::{Value, json};

fn state(sim: &Sim, i: usize) -> State {
    State::open(&sim.ms[i].repo.join(".git/aigit")).unwrap()
}

fn alarm_kinds(sim: &Sim, i: usize) -> Vec<String> {
    state(sim, i)
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect()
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

fn clear_server_db(sim: &Sim) {
    let up = sim.w.server.join("aigit/upstream");
    for name in ["server.db", "server.db-wal", "server.db-shm"] {
        let _ = std::fs::remove_file(up.join(name));
    }
}

// S4(1)：人照 rewound 警报手工 `git reset --keep refs/aigit/upstream/main` 之后、
// 到下次同步之间服务器又退回一次：必须靠旧 UPSTREAM_MAIN 认出第二次退掉的提交，
// 绝不把第二次退掉的提交推回服务器。
#[test]
fn s4_manual_reset_then_second_rewind_before_sync_is_blocked() {
    let mut sim = Sim::new("s4-reset-race", 3, 41);
    let s0 = sim.w.main_of(&sim.w.server);

    // M1 推 C1，M0 同步跟上（lmain=C1, UPSTREAM_MAIN=C1, SEEN_MAIN=C1）。
    let c1 = commit_on_main(&sim, 1, "c1.txt", "c1\n");
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), c1);

    // 第一次退回：服务器退到 S0，M2 推上 C2。
    rewind_server(&sim, &s0);
    let c2 = commit_on_main(&sim, 2, "c2.txt", "c2\n");
    sim.pass(2, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), c2);

    // M0 同步：报 rewound（UPSTREAM_MAIN=C2, SEEN_MAIN 仍停在 C1）。
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    // 人手工 `git reset --keep refs/aigit/upstream/main`（不改 SEEN_MAIN），此时 lmain=C2。
    let repo0 = sim.ms[0].repo.clone();
    sim.w.git(&repo0, &["reset", "-q", "--keep", UPSTREAM_MAIN]);
    sim.w.ok(&repo0, &["status"]);
    assert_eq!(sim.w.main_of(&repo0), c2);

    // 在 M0 下次同步之前，服务器又把 C2 退回到 S0（并清掉 server.db 专测本机侧防线）。
    rewind_server(&sim, &s0);
    clear_server_db(&sim);
    sim.net.borrow_mut().ops.clear();

    // M0 同步：本机必须靠旧 UPSTREAM_MAIN 直接拦截 C2，绝不发 main_in 也不撤销第二次退回。
    sim.pass(0, Faults::none(), None).unwrap();
    let ops = std::mem::take(&mut sim.net.borrow_mut().ops);
    assert!(
        !ops.iter().any(|o| o == "main_in"),
        "本机应在推之前拦住第二次退掉的 C2，不能发 main_in：{ops:?}"
    );
    assert_eq!(
        sim.w.main_of(&sim.w.server),
        s0,
        "reset 后到下次同步间的二次退回绝不能被本机推回撤销"
    );
    assert!(
        alarm_kinds(&sim, 0).contains(&"rewound".to_string()),
        "二次退回必须报 rewound：{:?}",
        alarm_kinds(&sim, 0)
    );
    assert_eq!(
        sim.machine(0).run.rev(UPSTREAM_MAIN).unwrap().as_deref(),
        Some(s0.as_str()),
        "单引用 UPSTREAM_MAIN 已跟到最新服务器主干 s0，rewound 警报已持久化拦截后续推送"
    );
    // 再同步一次：rewound 警报仍在，不得把 C2 推回服务器。
    sim.net.borrow_mut().ops.clear();
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(!sim.net.borrow().ops.iter().any(|o| o == "main_in"));
    assert_eq!(sim.w.main_of(&sim.w.server), s0);
}

struct FailAfterMainIn<'a> {
    inner: FakeLink<'a>,
    saw_main_in: bool,
}

impl Link for FailAfterMainIn<'_> {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if self.saw_main_in {
            return Err(LinkError::Down("main_in 之后立刻断线".into()));
        }
        let is_main_in = req["op"] == "main_in";
        let ans = self.inner.call(req)?;
        if is_main_in && ans["ok"] == true {
            self.saw_main_in = true;
        }
        Ok(ans)
    }
    fn pushes(&mut self) -> Vec<Value> {
        self.inner.pushes()
    }
    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        self.inner.push(refspecs)
    }
    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        self.inner.fetch(refspecs)
    }
}

// S4(2)：`main_in` 成功后立刻把 `UPSTREAM_MAIN` 和 `SEEN_MAIN` 落盘，
// 即使后续步骤失败、未跑到 `follow_main`，再遇服务器退回也不会重推。
#[test]
fn s4_main_in_persists_seen_main_immediately_before_follow_main() {
    let mut sim = Sim::new("s4-main-in-persist", 1, 42);
    let s0 = sim.w.main_of(&sim.w.server);
    sim.pass(0, Faults::none(), None).unwrap();

    let c1 = commit_on_main(&sim, 0, "m.txt", "c1\n");
    // 顺手造一个改动，确保 main_in 之后立刻会有 publish/events 调用触发断线。
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "dirty");
    {
        let mut m = sim.machine(0);
        let mut link = FailAfterMainIn {
            inner: FakeLink::new(&sim.net, &sim.server, m.run.clone()),
            saw_main_in: false,
        };
        assert!(m.pass(&mut link).is_err(), "应在 main_in 后断线");
        assert!(link.saw_main_in, "main_in 应已收到成功回答");
    }
    assert_eq!(sim.w.main_of(&sim.w.server), c1);
    let m0 = sim.machine(0);
    assert_eq!(
        m0.run.rev(UPSTREAM_MAIN).unwrap().as_deref(),
        Some(c1.as_str()),
        "main_in 成功后 UPSTREAM_MAIN 应立即落盘"
    );

    // 服务器退回到 s0（且删 server.db 专测本机 SEEN_MAIN 防线）：下次同步不得重推 c1。
    rewind_server(&sim, &s0);
    clear_server_db(&sim);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.w.server), s0, "不得重推 c1");
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));
}

// M12：本机处在 apart 时远端改动被 revert 重开并发了新版 v2（基线在旧主干上，本机中心说已关闭）：
// `import_one` 不能记成已导入，解除 apart 跟上主干后必须补导 v2。
#[test]
fn m12_reopened_remote_change_while_apart_is_not_swallowed() {
    let mut sim = Sim::new("m12-apart-reopen", 2, 43);
    // M1 落地 CB@v1，M0 和 M1 同步；服务器关掉 CB 让 M0 同步成 closed（保持 M1 工作目录在原基线）。
    let v1 = sim.w.edit(&sim.ms[1], "f1.txt", 1, "beta-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let cb = sim.w.change(&sim.ms[1]);
    sim.w.ok(&sim.ms[1].wt, &["land", "--no-wait"]);
    sim.w.local_queue_run(&sim.ms[1]);
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    sim.w.server_queue_run();
    let landing = sim.w.main_of(&sim.w.server);
    // 先让 M1 同步认出落地（队列条已结为 landed），再按 landed 关掉 CB；
    // 否则 `ask_cancel` 会因服务器已落而正确拒绝 `close`。
    sim.pass(1, Faults::none(), None).unwrap();
    let close_landed = json!({"op": "close", "change": cb, "reason": "landed"}).to_string();
    assert_eq!(
        sim.w
            .aigit_in(&sim.ms[1].repo, &["request"], Some(&close_landed))
            .code,
        0
    );
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.ms[0].repo, &["show", &cb])["change"]["state"],
        "closed"
    );
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), landing);

    // M0 在本地 main 上做一个冲突提交（与随后服务器 revert f1.txt 冲突），让 M0 陷入 apart。
    let content = std::fs::read_to_string(sim.ms[0].repo.join("f1.txt")).unwrap();
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    lines[0] = "alpha-main-conflict".into();
    commit_on_main(&sim, 0, "f1.txt", &(lines.join("\n") + "\n"));

    // 服务器 revert L1 重开 CB，M1 同步认出重开（工作目录仍在原基线，在 M0 主干历史里），
    // 在原工作目录继续发新版 v2 并送上服务器。
    sim.w.ok(&sim.w.server, &["revert", &landing, "--no-wait"]);
    sim.w.server_queue_run();
    assert_eq!(
        sim.w.ok(&sim.w.server, &["show", &cb])["change"]["state"],
        "open"
    );
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.ms[1].repo, &["show", &cb])["change"]["state"],
        "open"
    );
    let v2 = sim.w.edit(&sim.ms[1], "f1.txt", 2, "beta-v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        sim.w.change(&sim.ms[1]),
        cb,
        "应在重开的同一个改动 CB 上发 v2"
    );
    assert_ne!(v1, v2);
    sim.pass(1, Faults::none(), None).unwrap();
    assert_eq!(
        sim.w.ok(&sim.w.server, &["show", &cb])["version"]["commit"],
        v2.as_str()
    );

    // M0 在 main_conflict 状态下同步一次：本机 main 与服务器 revert 冲突，CB 在 M0 仍是 closed，
    // M0 的 publish(CB, v2) 返回 closed；不能误记成已导入。
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(
        alarm_kinds(&sim, 0).contains(&"main_conflict".to_string()),
        "M0 应处于 main_conflict：{:?}",
        alarm_kinds(&sim, 0)
    );

    // 解除 M0 的 apart（退回服务器主干）后再同步：M0 必须补导 v2。
    let repo0 = sim.ms[0].repo.clone();
    sim.w.git(&repo0, &["reset", "-q", "--keep", UPSTREAM_MAIN]);
    sim.w.ok(&repo0, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();

    let shown = sim.w.ok(&repo0, &["show", &cb]);
    assert_eq!(
        shown["change"]["state"], "open",
        "解除 apart 后 CB 应重开：{shown}"
    );
    assert_eq!(
        shown["version"]["commit"],
        v2.as_str(),
        "解除 apart 后必须补导 v2，不能被吞掉：{shown}"
    );
}

// M13：本机 `show` 遇到瞬时错误（如 busy）时，不能永久误报成 `dir_gone`，
// 应留待下一次同步重试并正常执行。
#[test]
fn m13_transient_local_show_error_does_not_report_dir_gone() {
    let mut sim = Sim::new("m13-show-busy", 1, 44);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let change = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();
    let put = aigit_upstream::at::at_with(
        &sim.server.run,
        &data,
        &change,
        &["count".into(), "retry-ok".into()],
    )
    .unwrap();
    let mail_id = put["mail"].as_i64().unwrap();

    // 造一个包装脚本：只在收到 `op == "show"` 的 request 时返回 busy，其余正常转给真 aigit。
    let busy_flag = sim.w.root.join("busy-show");
    std::fs::write(&busy_flag, "1").unwrap();
    let fake_aigit = sim.w.root.join("bin/aigit-busy-show");
    let real_aigit = crate::common::aigit_bin();
    crate::common::write_exec(
        &fake_aigit,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ] && [ -f '{flag}' ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"show\"'*) echo '{{\"ok\":false,\"error\":\"busy\",\"message\":\"模拟锁忙\",\"data\":null}}' ;;\n\
                   *) printf '%s\\n' \"$line\" | '{real}' request ;;\n\
                 esac\n\
               done\n\
               exit 0\n\
             elif [ \"$1\" = \"request\" ] && [ -f '{flag}' ]; then\n\
               body=$(cat)\n\
               case \"$body\" in\n\
                 *'\"op\":\"show\"'*) echo '{{\"ok\":false,\"error\":\"busy\",\"message\":\"模拟锁忙\",\"data\":null}}'; exit 0;;\n\
               esac\n\
               printf '%s' \"$body\" | '{real}' \"$@\"\n\
             else\n\
               exec '{real}' \"$@\"\n\
             fi\n",
            flag = busy_flag.display(),
            real = real_aigit.display(),
        ),
    );

    // 第一次同步：show 报 busy -> 不得回报 dir_gone，服务器信箱里仍是 new。
    {
        let mut m = sim.machine(0);
        m.run.exe = Some(fake_aigit.into_os_string());
        let mut link = FakeLink::new(&sim.net, &sim.server, m.run.clone());
        let _ = m.pass(&mut link);
    }
    let mb = aigit_upstream::mail::MailBox::open(&data).unwrap();
    assert_eq!(
        mb.show(mail_id).unwrap().map(|m| m.state).as_deref(),
        Some("new"),
        "show 瞬时 busy 绝不能把信判死为 dir_gone"
    );
    assert!(sim.w.count_log().is_empty());

    // 清除 busy 故障后再同步：信正常跑一次并回报 done。
    let _ = std::fs::remove_file(&busy_flag);
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.count_log().len(), 1, "恢复后信应正常跑一次");
    assert_eq!(
        mb.show(mail_id).unwrap().map(|m| m.state).as_deref(),
        Some("done")
    );
    let _ = json!({});
}

// S4(3)：`aigit upstream reset` 一次对齐本机 main 分支、refs/aigit/main 与 SEEN_MAIN 并清警报；
// 即使 reset 后到下次同步间服务器再次退回，SEEN_MAIN 已对齐到 C2，照样能拦住第二次退回。
#[test]
fn s4_upstream_reset_updates_main_and_seen_atomically() {
    let mut sim = Sim::new("s4-cmd-reset", 3, 45);
    let s0 = sim.w.main_of(&sim.w.server);

    let c1 = commit_on_main(&sim, 1, "c1.txt", "c1\n");
    sim.pass(1, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.main_of(&sim.ms[0].repo), c1);

    rewind_server(&sim, &s0);
    let c2 = commit_on_main(&sim, 2, "c2.txt", "c2\n");
    sim.pass(2, Faults::none(), None).unwrap();
    sim.pass(0, Faults::none(), None).unwrap();
    let alarms = state(&sim, 0).alarms().unwrap();
    let rewound_text = alarms
        .iter()
        .find(|(k, _, _)| k == "rewound")
        .map(|(_, t, _)| t.clone())
        .expect("应记 rewound 警报");
    assert!(
        rewound_text.contains("aigit upstream reset"),
        "rewound 警报应提示运行 aigit upstream reset：{rewound_text}"
    );

    // 运行 `aigit upstream reset --json`：一次改好 main、refs/aigit/main、SEEN_MAIN 并清警报。
    let repo0 = sim.ms[0].repo.clone();
    let r = sim.w.aigit(&repo0, &["upstream", "reset", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true);
    assert_eq!(r.json["main"], c2.as_str());
    assert_eq!(sim.w.git(&repo0, &["rev-parse", "refs/heads/main"]), c2);
    assert_eq!(sim.w.main_of(&repo0), c2);
    assert_eq!(
        sim.machine(0).run.rev(UPSTREAM_MAIN).unwrap().as_deref(),
        Some(c2.as_str()),
        "reset 后单引用 UPSTREAM_MAIN 应停在 C2"
    );
    assert!(!alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    // 服务器马上又退回到 s0（无 server.db）：下次同步直接拦住。
    rewind_server(&sim, &s0);
    clear_server_db(&sim);
    sim.net.borrow_mut().ops.clear();
    sim.pass(0, Faults::none(), None).unwrap();
    let ops = std::mem::take(&mut sim.net.borrow_mut().ops);
    assert!(!ops.iter().any(|o| o == "main_in"), "{ops:?}");
    assert_eq!(sim.w.main_of(&sim.w.server), s0);
    assert!(alarm_kinds(&sim, 0).contains(&"rewound".to_string()));

    // 再测试无工作树检出 main 时（HEAD 切到 detached）：`aigit upstream reset` 同样成功。
    sim.w.git(&repo0, &["checkout", "-q", "--detach", "HEAD"]);
    let r2 = sim.w.aigit(&repo0, &["upstream", "reset", "--json"]);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(sim.w.git(&repo0, &["rev-parse", "refs/heads/main"]), s0);
    assert_eq!(sim.w.main_of(&repo0), s0);
    assert_eq!(
        sim.machine(0).run.rev(UPSTREAM_MAIN).unwrap().as_deref(),
        Some(s0.as_str())
    );
}

// M9 第 2 点：经 `down/mail.rs` 的测试故障点真实覆盖“取信后执行前崩溃”和“执行后落盘前崩溃”
// 两个窗口：`before_exec` 跑 0 次、`after_exec` 跑 1 次，两者均报 `aborted` 且出现在服务器警报，
// 稳定后通过 `invariants::settled` 校验。
#[test]
fn m9_mail_crash_fault_points_abort_at_most_once_and_settle() {
    let mut sim = Sim::new("m9-mail-fault", 1, 46);
    sim.w.edit(&sim.ms[0], "f0.txt", 1, "a");
    sim.pass(0, Faults::none(), None).unwrap();
    let ca = sim.w.change(&sim.ms[0]);
    let data = sim.server.git.data_dir.clone();

    let srv_run = sim.server.run.clone();
    let put = |tag: &str| -> i64 {
        let v =
            aigit_upstream::at::at_with(&srv_run, &data, &ca, &["count".into(), tag.to_string()])
                .unwrap();
        v["mail"].as_i64().unwrap()
    };

    // 1. 故障点 mail_before_exec：已记 running，还没执行命令就被杀 -> 0 次执行，aborted 进警报。
    let id1 = put("before-exec");
    sim.mail.push((id1, "before-exec".into()));
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.crash_at = Some("mail_before_exec".into());
        assert!(m0.pass(&mut link).is_err());
    }
    assert!(sim.w.count_log().is_empty(), "执行前崩溃应跑 0 次");
    sim.pass(0, Faults::none(), None).unwrap();
    assert!(sim.w.count_log().is_empty(), "重连后绝不补跑第二遍");

    // 2. 故障点 mail_after_exec：已执行完命令，finish_mail 落盘前被杀 -> 1 次执行，aborted 进警报。
    let id2 = put("after-exec");
    sim.mail.push((id2, "after-exec".into()));
    {
        let mut m0 = sim.machine(0);
        let mut link = FakeLink::new(&sim.net, &sim.server, m0.run.clone());
        link.crash_at = Some("mail_after_exec".into());
        assert!(m0.pass(&mut link).is_err());
    }
    assert_eq!(sim.w.count_log().len(), 1, "执行后崩溃应已跑 1 次");
    sim.pass(0, Faults::none(), None).unwrap();
    assert_eq!(sim.w.count_log().len(), 1, "重连后绝不再跑第二遍");

    // 3. 正常未中断的一封信 -> 跑 1 次，done。
    let id3 = put("normal-ok");
    sim.mail.push((id3, "normal-ok".into()));

    // stabilize() 会运行 invariants::settled 严格核对 3 封信的状态、执行次数与服务器警报。
    sim.stabilize();
}
