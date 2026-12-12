//! 远端命令超时、进程树回收、`status` 卡住提示、常驻退避恢复、异常退出无残留进程与每轮远端命令合并测试。

mod common;
use aigit_plugin_kit::platform;
use common::{
    Cluster, Machine, WAIT_LIMIT, collect_git_trace, residual_cluster_processes, spawn_daemon,
    spawn_paused, wait_for_ok, wait_until,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct FakeSsh {
    script: PathBuf,
    hang_all: PathBuf,
    hang_push: PathBuf,
    hang_push_nth: PathBuf,
    delay_secs: PathBuf,
    pid_file: PathBuf,
    hung_marker: PathBuf,
    push_count: PathBuf,
}

impl FakeSsh {
    fn create(root: &Path) -> Self {
        let dir = root.join("fake-ssh");
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh-wrapper.sh");
        let hang_all = dir.join("hang-all");
        let hang_push = dir.join("hang-push");
        let hang_push_nth = dir.join("hang-push-nth");
        let delay_secs = dir.join("delay-secs");
        let pid_file = dir.join("pids.txt");
        let hung_marker = dir.join("hung");
        let push_count = dir.join("push-count");

        let body = format!(
            "#!/bin/sh\n\
             set -eu\n\
             cmd=\"$2\"\n\
             should_hang=0\n\
             if [ -f '{hang_all}' ]; then\n\
               should_hang=1\n\
             fi\n\
             case \"$cmd\" in\n\
               *git-receive-pack*)\n\
                 n=0\n\
                 if [ -f '{push_count}' ]; then n=$(cat '{push_count}'); fi\n\
                 n=$((n + 1))\n\
                 printf '%s' \"$n\" > '{push_count}'\n\
                 if [ -f '{hang_push}' ]; then should_hang=1; fi\n\
                 if [ -f '{hang_push_nth}' ] && [ \"$(cat '{hang_push_nth}')\" = \"$n\" ]; then\n\
                   should_hang=1\n\
                 fi\n\
                 ;;\n\
             esac\n\
             if [ \"$should_hang\" = 1 ]; then\n\
               sleep 60 &\n\
               gc=$!\n\
               printf '%s %s\\n' \"$$\" \"$gc\" > '{pid_file}'\n\
               printf '1' > '{hung_marker}'\n\
               wait\n\
               exit 0\n\
             fi\n\
             if [ -f '{delay_secs}' ]; then\n\
               sleep \"$(cat '{delay_secs}')\"\n\
             fi\n\
             exec sh -c \"$cmd\"\n",
            hang_all = hang_all.display(),
            hang_push = hang_push.display(),
            hang_push_nth = hang_push_nth.display(),
            delay_secs = delay_secs.display(),
            pid_file = pid_file.display(),
            hung_marker = hung_marker.display(),
            push_count = push_count.display(),
        );
        aigit_plugin_kit::testing::write_exec(&script, &body);
        Self {
            script,
            hang_all,
            hang_push,
            hang_push_nth,
            delay_secs,
            pid_file,
            hung_marker,
            push_count,
        }
    }

    fn remote_url(remote: &Path) -> String {
        format!("ssh://fakehost{}", remote.display())
    }

    fn env_pair(&self) -> (&'static str, String) {
        (
            "GIT_SSH_COMMAND",
            self.script.to_string_lossy().into_owned(),
        )
    }

    fn clear_markers(&self) {
        for p in [
            &self.hang_all,
            &self.hang_push,
            &self.hang_push_nth,
            &self.delay_secs,
            &self.pid_file,
            &self.hung_marker,
            &self.push_count,
        ] {
            let _ = fs::remove_file(p);
        }
    }

    fn assert_recorded_tree_dead(&self) {
        let raw = fs::read_to_string(&self.pid_file).expect("fake ssh must have written pids.txt");
        let pids: Vec<u32> = raw
            .split_whitespace()
            .map(|s| s.parse::<u32>().expect("valid pid"))
            .collect();
        assert_eq!(
            pids.len(),
            2,
            "expected ssh + grandchild pids, got: {raw:?}"
        );
        for pid in pids {
            let deadline = Instant::now() + Duration::from_secs(3);
            while platform::is_process_alive(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
            }
            let alive = platform::is_process_alive(pid);
            if alive {
                let _ = platform::kill_pid(pid);
            }
            assert!(!alive, "timeout must have killed process tree pid {pid}");
        }
    }
}

fn batch_publish(m: &Machine, prefix: &str, count: usize) {
    let git = platform::git_program();
    let base = m.main_commit();
    let tree = m
        .inner
        .git(m.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
    let mid = m.machine_id();
    let mut reqs = String::new();
    for i in 0..count {
        let cid = format!("{prefix}{i:016x}");
        let cid = &cid[..32.min(cid.len())];
        let msg = format!(
            "batch {i}\n\nAigit-Change: {cid}\nAigit-Machine: {mid} {}\n",
            m.name
        );
        let c = m.inner.exec(
            git,
            m.repo(),
            &["commit-tree", tree.trim(), "-p", &base],
            &[],
            Some(msg.as_bytes()),
        );
        assert_eq!(c.code, 0, "commit-tree {i}: {}", c.err);
        reqs.push_str(
            &json!({"protocol": 2, "op": "publish", "change": cid, "commit": c.out.trim(), "dir": null})
                .to_string(),
        );
        reqs.push('\n');
    }
    let out = m.inner.aigit_plain(
        m.repo(),
        &["request", "--stream"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(reqs.as_bytes()),
    );
    assert_eq!(out.code, 0, "batch publish: {} {}", out.out, out.err);
}

#[test]
fn remote_timeout_kills_process_tree_records_timeout_and_recovers() {
    let cluster = Cluster::new("timeout-tree", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let ssh = FakeSsh::create(&cluster.root);
    let ssh_url = FakeSsh::remote_url(&cluster.remote);
    a.inner
        .git(a.repo(), &["remote", "set-url", "origin", &ssh_url]);
    a.config("aigit-multi.remoteTimeout", "1");
    let (ssh_k, ssh_v) = ssh.env_pair();

    let wa = a.connect("wa");
    a.write(&wa, "t.txt", "hang test\n");
    let cid = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. ls-remote 挂住：超时后杀干净 ssh + 孙进程，记 timeout 与 offline_since，不另报警。
    fs::write(&ssh.hang_all, "1").unwrap();
    let r1 = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_ne!(r1.code, 0, "hung ls-remote must time out: {}", r1.out);
    assert_eq!(r1.json["error"], "timeout", "{}", r1.out);
    let msg1 = r1.json["message"].as_str().unwrap_or("");
    assert!(
        msg1.contains("git ls-remote") && msg1.contains("1 秒"),
        "timeout text must name command and wait time: {msg1}"
    );
    ssh.assert_recorded_tree_dead();

    let st1 = a.status_json();
    assert_eq!(st1["last_round"]["ok"], false);
    assert_eq!(st1["last_round"]["error_code"], "timeout");
    assert!(
        st1["last_round"]["error"]
            .as_str()
            .unwrap()
            .contains("git ls-remote")
    );
    let first_offline = st1["offline_since"]
        .as_i64()
        .expect("timeout sets offline_since");
    assert_eq!(
        st1["alarms"],
        json!([]),
        "timeout must not emit new alarm kind"
    );
    assert!(st1["current_round"].is_null());

    // 2. push 挂住：同样超限杀整棵树，记 timeout 且保留同一远端的 offline_since。
    ssh.clear_markers();
    fs::write(&ssh.hang_push, "1").unwrap();
    let r2 = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_ne!(r2.code, 0, "hung push must time out: {}", r2.out);
    assert_eq!(r2.json["error"], "timeout", "{}", r2.out);
    let msg2 = r2.json["message"].as_str().unwrap_or("");
    assert!(
        msg2.contains("git push") && msg2.contains("1 秒"),
        "push timeout text: {msg2}"
    );
    ssh.assert_recorded_tree_dead();

    let st2 = a.status_json();
    assert_eq!(st2["last_round"]["error_code"], "timeout");
    assert_eq!(st2["offline_since"].as_i64(), Some(first_offline));
    assert_eq!(st2["alarms"], json!([]));

    // 3. 远端恢复后下一轮照常同步，清掉 offline_since，对端拿到改动。
    ssh.clear_markers();
    let r3 = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_eq!(r3.code, 0, "recovery failed: {} {}", r3.out, r3.err);
    assert_eq!(r3.json["pushed_versions"], 1);
    let st3 = a.status_json();
    assert_eq!(st3["last_round"]["ok"], true);
    assert!(st3["last_round"]["error_code"].is_null());
    assert!(st3["offline_since"].is_null());
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|c| c["id"] == cid));
}

#[test]
fn remote_timeout_zero_allows_slow_remote_and_chunked_push_timeout_recovers() {
    let cluster = Cluster::new("timeout-batch", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    let a_id = a.machine_id();

    let ssh = FakeSsh::create(&cluster.root);
    let ssh_url = FakeSsh::remote_url(&cluster.remote);
    a.inner
        .git(a.repo(), &["remote", "set-url", "origin", &ssh_url]);
    let (ssh_k, ssh_v) = ssh.env_pair();

    // 1. remoteTimeout=0 不限时：远端慢 2 秒也能跑完。
    a.config("aigit-multi.remoteTimeout", "0");
    fs::write(&ssh.delay_secs, "2").unwrap();
    let slow_ok = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_eq!(
        slow_ok.code, 0,
        "remoteTimeout=0 should not time out: {} {}",
        slow_ok.out, slow_ok.err
    );
    ssh.clear_markers();

    // 2. 分批推（160 个改动 -> 第 1 批 150 条、第 2 批 10 条）在第 2 批超时 -> 下一轮幂等补齐。
    batch_publish(a, "dd00000000000001", 160);
    a.config("aigit-multi.remoteTimeout", "1");
    fs::write(&ssh.hang_push_nth, "2").unwrap();
    let mid = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_ne!(mid.code, 0, "2nd push chunk should time out: {}", mid.out);
    assert_eq!(mid.json["error"], "timeout", "{}", mid.out);
    ssh.assert_recorded_tree_dead();

    ssh.clear_markers();
    let rec = a.multi_env(&["run", "--once", "--json"], &[(ssh_k, ssh_v.as_str())]);
    assert_eq!(
        rec.code, 0,
        "recovery after chunk timeout: {} {}",
        rec.out, rec.err
    );
    let manifest = cluster.remote_manifest_json(&a_id);
    assert_eq!(manifest["changes"].as_object().unwrap().len(), 160);
}

#[test]
fn status_reports_stuck_round_while_running_and_clears_after_finish_or_sigkill() {
    let cluster = Cluster::new("status-stuck", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.remoteTimeout", "1");

    let pdir = cluster.root.join("p-stuck");
    fs::create_dir_all(&pdir).unwrap();
    let ch = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_ask:1={}", pdir.display()),
        &[],
    );
    wait_until("stuck pause reached", WAIT_LIMIT, || {
        pdir.join("reached").exists()
    });

    // 等这一轮的耗时严格超过 remoteTimeout=1 秒，status JSON 与文字都要说出来。
    let stuck_st = wait_for_ok("status reports current_round.stuck", || {
        let st = a.status_json();
        if st["current_round"]["stuck"] == true {
            Ok(st)
        } else {
            Err(format!("current_round={}", st["current_round"]))
        }
    });
    assert!(stuck_st["current_round"]["started_at"].as_i64().unwrap() > 0);
    assert!(stuck_st["current_round"]["elapsed_secs"].as_u64().unwrap() > 1);
    assert_eq!(stuck_st["current_round"]["timeout_secs"], 1);
    let rendered = aigit_multi::status::render(&stuck_st);
    assert!(
        rendered.contains("卡住") && rendered.contains("1 秒"),
        "rendered status must highlight stuck round:\n{rendered}"
    );

    // 放行结束后 current_round 清空为 null。
    fs::write(pdir.join("go"), "").unwrap();
    let out = ch.wait_output("stuck round release", WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(a.status_json()["current_round"].is_null());

    // SIGKILL 强杀进行中的一轮后（round_started_at 留在 state.json 里），status 见 round.lock 无人拿，不误报卡住。
    let pdir2 = cluster.root.join("p-kill");
    fs::create_dir_all(&pdir2).unwrap();
    let mut ch2 = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_ask:1={}", pdir2.display()),
        &[],
    );
    wait_until("kill pause reached", WAIT_LIMIT, || {
        pdir2.join("reached").exists()
    });
    ch2.kill_and_wait();
    assert!(
        a.status_json()["current_round"].is_null(),
        "stale round_started_at after SIGKILL must not report stuck"
    );
}

#[test]
fn daemon_backs_off_on_timeout_and_recovers_when_remote_returns() {
    let cluster = Cluster::new("daemon-timeout", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    let ssh = FakeSsh::create(&cluster.root);
    let ssh_url = FakeSsh::remote_url(&cluster.remote);
    a.inner
        .git(a.repo(), &["remote", "set-url", "origin", &ssh_url]);
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "2");
    a.config("aigit-multi.remoteTimeout", "1");

    let wa = a.connect("wa");
    a.write(&wa, "d.txt", "daemon recover\n");
    let p = a.publish(&wa);
    let cid = p["status"]["change"]["id"].as_str().unwrap().to_string();
    let ver = p["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let vref = format!("refs/aigit/v/{cid}/{ver}");

    fs::write(&ssh.hang_all, "1").unwrap();
    let (ssh_k, ssh_v) = ssh.env_pair();
    let daemon = spawn_daemon(a, &[(ssh_k, ssh_v.as_str())]);

    wait_for_ok("daemon records timeout and stays running", || {
        let st = a.status_json();
        if st["running"] == true
            && st["last_round"]["error_code"] == "timeout"
            && st["offline_since"].is_number()
        {
            Ok(())
        } else {
            Err(st.to_string())
        }
    });
    ssh.assert_recorded_tree_dead();

    ssh.clear_markers();
    wait_until("daemon recovers and pushes version", WAIT_LIMIT, || {
        cluster.remote_refs().contains_key(&vref)
    });
    a.config_unset("aigit-multi.remote");
    let out = daemon.wait_output("daemon timeout exit", WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    cluster.stop_and_assert_clean();
}

#[test]
fn panic_cleanup_stops_detached_and_direct_daemons_with_zero_residuals() {
    let mut captured_roots: Vec<PathBuf> = Vec::new();
    let mut captured_locks: Vec<PathBuf> = Vec::new();
    let mut direct_pid: Option<u32> = None;

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let c = Cluster::new("panic-clean", &["alpha", "beta"]);
        let (ma, mb) = (&c.machines[0], &c.machines[1]);
        ma.install_origin();
        mb.install_origin();
        ma.config_unset("aigit-multi.paused");
        mb.config_unset("aigit-multi.paused");
        ma.config("aigit-multi.idleExit", "180");
        mb.config("aigit-multi.idleExit", "180");
        captured_roots = c.all_roots();
        captured_locks = c.all_multi_locks();

        // alpha 经 on-event 脱开拉起常驻；beta 直接 spawn_daemon。
        let w = ma.connect("w");
        ma.write(&w, "x.txt", "trigger\n");
        ma.publish_live(&w);
        let pr = ma.inner.aigit_raw(ma.repo(), &["plugin", "run"], &[], None);
        assert_eq!(pr.code, 0, "{} {}", pr.out, pr.err);
        wait_until("alpha detached daemon running", WAIT_LIMIT, || {
            ma.status_json()["running"] == true
        });

        let beta_daemon = spawn_daemon(mb, &[]);
        direct_pid = beta_daemon.id();
        wait_until("beta direct daemon running", WAIT_LIMIT, || {
            mb.status_json()["running"] == true
        });

        panic!("intentional assertion failure to verify daemon cleanup");
    }));
    assert!(panicked.is_err());

    let residual = residual_cluster_processes(&captured_roots, &captured_locks);
    if let Some(pid) = direct_pid {
        assert!(
            !platform::is_process_alive(pid),
            "direct daemon pid {pid} leaked after panic"
        );
    }
    for r in &captured_roots {
        let _ = fs::remove_dir_all(r);
    }
    assert!(
        residual.is_empty(),
        "panic cleanup must leave 0 residual processes/locks, found: {residual:?}"
    );
}

fn trace_remote_cmds(m: &Machine, root: &Path, tag: &str, args: &[&str]) -> Vec<String> {
    let dir = root.join(format!("trace-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let r = m.multi_env(args, &[("GIT_TRACE2_EVENT", dir.to_str().unwrap())]);
    assert_eq!(r.code, 0, "{tag}: {} {}", r.out, r.err);
    collect_git_trace(&dir)
        .into_iter()
        .filter(|c| matches!(c.as_str(), "ls-remote" | "fetch" | "push"))
        .collect()
}

#[test]
fn remote_command_counts_merge_fetches_and_avoid_duplicate_ask() {
    let cluster = Cluster::new("ssh-counts", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );

    // 1. 首次 install（本地已有远端主干提交）：不重复 ls-remote，也不重复 fetch main。
    let inst_a = trace_remote_cmds(a, &cluster.root, "inst-a", &["install", "origin", "--json"]);
    assert_eq!(
        inst_a,
        vec!["ls-remote", "push", "ls-remote"],
        "1st install should skip redundant fetch main and 2nd ask: {inst_a:?}"
    );
    a.stop_sync();
    a.config("aigit-multi.pushInterval", "0");
    let inst_b = trace_remote_cmds(b, &cluster.root, "inst-b", &["install", "origin", "--json"]);
    assert_eq!(
        inst_b,
        vec!["ls-remote", "fetch", "push", "ls-remote"],
        "2nd install should fetch peer manifest once without duplicate ask: {inst_b:?}"
    );
    b.stop_sync();
    b.config("aigit-multi.pushInterval", "0");
    g.install_origin();

    for _ in 0..2 {
        for m in [a, b, g] {
            m.run_once_ok();
        }
    }

    // 2. 空转一轮：1 次 ls-remote。
    let idle = trace_remote_cmds(a, &cluster.root, "idle", &["run", "--once", "--json"]);
    assert_eq!(idle, vec!["ls-remote"]);

    // 3. 推一次新版本（v1）：1 ls-remote + 2 push（加版本、换单）。
    let wa = a.connect("wa");
    a.write(&wa, "v.txt", "v1\n");
    a.publish(&wa);
    let push_v1 = trace_remote_cmds(a, &cluster.root, "push-v1", &["run", "--once", "--json"]);
    assert_eq!(push_v1, vec!["ls-remote", "push", "push"]);

    // 4. 拿到一次落地的一轮：main + 对端现状单合并成 1 次 fetch（共 3 条：ls-remote, fetch, push）。
    a.land(&wa);
    a.run_once_ok();
    let recv_land = trace_remote_cmds(b, &cluster.root, "recv-land", &["run", "--once", "--json"]);
    assert_eq!(
        recv_land,
        vec!["ls-remote", "fetch", "push"],
        "receiving landing must merge main + peer manifest into 1 fetch: {recv_land:?}"
    );

    // 5. 两台对端同时有新版本：合并成 1 次拉现状单 + 1 次批量拉全部对端版本（共 2 次 fetch）。
    g.run_once_ok();
    let wb = b.connect("wb");
    a.write(&wa, "a2.txt", "a2\n");
    a.publish(&wa);
    a.run_once_ok();
    b.write(&wb, "b2.txt", "b2\n");
    b.publish(&wb);
    b.run_once_ok();
    let recv_two = trace_remote_cmds(g, &cluster.root, "recv-2", &["run", "--once", "--json"]);
    assert_eq!(
        recv_two,
        vec!["ls-remote", "fetch", "fetch"],
        "receiving from 2 peers must batch manifests and versions into 2 fetches: {recv_two:?}"
    );
}
