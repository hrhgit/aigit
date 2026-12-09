//! 不变式：Lean 模型（`formal/AigitFormal/Upstream/`）里证的 5 组性质 (a)–(e)，这里在每次随机模拟里查 (a)–(d)
//! （(e) 服务器主干被 git 退回不把退掉的提交送回去，由 `gaps.rs` 和 `gaps/round3.rs` 的定向测试覆盖）：
//!
//! 1. (a) 已落地只由推进主干的中心（服务器）产生：本机主干上的提交都在服务器主干上。
//! 2. (b) 除了人照警报做的 `reset`，本机主干只快进。
//! 3. (c) 信箱里的信每条最多执行一次、不无声丢掉（删去了旧模型的“恰好一次”）；
//!    稳定之后没中断的信跑一次，`aborted` 的最多跑一次且在服务器警报里。
//! 4. (d) 落地请求断线重连后不丢、不重：服务器上不会为同一个本机请求排两次，
//!    稳定之后每个本机请求都有了结果，服务器落了的本机也认作落了。

use crate::world::Sim;
use aigit_upstream::run::Runner;
use std::collections::HashMap;

/// 2. `old` 在 `new` 的历史里。
pub fn only_forward(run: &Runner, old: &str, new: &str) -> bool {
    old == new || run.is_ancestor(old, new).unwrap_or(false)
}

/// 1. 每台机器的本机主干都在服务器主干的历史里（模拟里没人在 main 分支上用 git 提交）。
pub fn landed_only_on_server(sim: &Sim) -> Result<(), String> {
    let server = sim.w.main_of(&sim.w.server);
    for m in &sim.ms {
        let local = sim.w.main_of(&m.repo);
        // 本机主干的提交拉到服务器那边比，服务器上没有就是本机自己落的。
        let run = crate::world::runner(&sim.w, &m.repo);
        let known = run.rev(&server).ok().flatten().is_some();
        if known && !run.is_ancestor(&local, &server).unwrap_or(false) {
            return Err(format!(
                "{} 的本机主干 {local} 不在服务器主干 {server} 的历史里",
                m.name
            ));
        }
    }
    Ok(())
}

/// 每封信跑了几次。
fn mail_runs(sim: &Sim) -> HashMap<String, usize> {
    let mut runs = HashMap::new();
    for line in sim.w.count_log() {
        let tag = line.split(' ').next().unwrap_or("").to_string();
        *runs.entry(tag).or_insert(0) += 1;
    }
    runs
}

/// 3. 每条最多一次。
pub fn mail_at_most_once(sim: &Sim) -> Result<(), String> {
    match mail_runs(sim).into_iter().find(|(_, n)| *n > 1) {
        Some((tag, n)) => Err(format!("信 {tag} 跑了 {n} 次")),
        None => Ok(()),
    }
}

/// 4 的一半：同一版不会在服务器主干上同时有效落地两次（允许显式 `revert` 后再次落地，L10）。
pub fn no_double_landing(sim: &Sim) -> Result<(), String> {
    let log = sim.w.git(
        &sim.w.server,
        &[
            "log",
            "--first-parent",
            "--format=%H%x1f%(trailers:key=Aigit-Version,valueonly,separator=,)%x1f%(trailers:key=Aigit-Revert,valueonly,separator=,)%x00",
            crate::common::MAIN,
        ],
    );
    let mut reverted = std::collections::HashSet::new();
    let mut active: HashMap<String, usize> = HashMap::new();
    for rec in log.split('\0') {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.split('\x1f');
        let sha = parts.next().unwrap_or("").trim();
        let ver = parts.next().unwrap_or("").trim();
        let revs = parts.next().unwrap_or("");
        for rv in revs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            reverted.insert(rv.to_string());
        }
        if !ver.is_empty() && !sha.is_empty() && !reverted.contains(sha) {
            *active.entry(ver.to_string()).or_insert(0) += 1;
        }
    }
    match active.into_iter().find(|(_, n)| *n > 1) {
        Some((v, n)) => Err(format!("版本 {v} 在服务器主干上同时有效落了 {n} 次")),
        None => Ok(()),
    }
}

/// 稳定之后：主干一致；没中断的信跑一次，`aborted` 的最多一次且在服务器警报里；
/// 每个本机请求都有结果，和服务器的对得上；服务器上为一个本机请求最多排一次。
pub fn settled(sim: &Sim) -> Result<(), String> {
    let server = sim.w.main_of(&sim.w.server);
    for m in &sim.ms {
        let local = sim.w.main_of(&m.repo);
        if local != server {
            return Err(format!(
                "稳定之后 {} 的主干 {local} 不是服务器的 {server}",
                m.name
            ));
        }
    }
    if !sim.mail.is_empty() {
        let runs = mail_runs(sim);
        let mb =
            aigit_upstream::mail::MailBox::open(&sim.server.git.data_dir).map_err(|e| e.message)?;
        let srv_status = sim
            .w
            .aigit(&sim.w.server, &["upstream", "status", "--json"])
            .json;
        let srv_alarms = srv_status["alarms"].as_array().cloned().unwrap_or_default();
        for (id, tag) in &sim.mail {
            let n = runs.get(tag).copied().unwrap_or(0);
            let state = mb.show(*id).map_err(|e| e.message)?.map(|m| m.state);
            match state.as_deref() {
                Some("aborted") => {
                    if n > 1 {
                        return Err(format!("稳定之后中断的信 {tag}（#{id}）跑了 {n} 次"));
                    }
                    let in_alarm = srv_alarms
                        .iter()
                        .any(|a| a["mail"] == *id && a["state"] == "aborted");
                    if !in_alarm {
                        return Err(format!(
                            "稳定之后中断的信 {tag}（#{id}）没出现在服务器警报里：{srv_alarms:?}"
                        ));
                    }
                }
                Some("done") => {
                    if n != 1 {
                        return Err(format!("稳定之后没中断的信 {tag}（#{id}）跑了 {n} 次"));
                    }
                }
                other => {
                    return Err(format!(
                        "稳定之后信 {tag}（#{id}）状态异常：{other:?}（跑了 {n} 次）"
                    ));
                }
            }
        }
    }
    let landed: Vec<String> = sim.w.server_landings();
    let q = sim.w.ok(&sim.w.server, &["queue", "ls", "--all"]);
    let server_entries = q["entries"].as_array().cloned().unwrap_or_default();
    for m in &sim.ms {
        let mut asked: HashMap<(String, String), usize> = HashMap::new();
        for e in sim.w.local_entries(m) {
            let state = e["state"].as_str().unwrap_or("");
            let version = e["version"].as_str().unwrap_or("").to_string();
            let change = e["change"].as_str().unwrap_or("").to_string();
            if matches!(state, "queued" | "asking" | "landing" | "waiting") {
                return Err(format!(
                    "稳定之后 {} 的请求 {} 还在 {state}",
                    m.name, e["entry"]
                ));
            }
            if state == "landed" && !version.is_empty() && !landed.contains(&version) {
                return Err(format!("{} 认作落了的 {version} 不在服务器主干上", m.name));
            }
            let is_land = e["reverts"].is_null() && e["to"].is_null();
            if is_land && !version.is_empty() {
                *asked.entry((change, version)).or_insert(0) += 1;
            }
        }
        for ((change, version), n) in asked {
            let matching: Vec<&serde_json::Value> = server_entries
                .iter()
                .filter(|e| {
                    e["reverts"].is_null()
                        && e["to"].is_null()
                        && e["change"] == change.as_str()
                        && e["version"] == version.as_str()
                })
                .collect();
            let on_server = matching.len();
            if on_server > n {
                return Err(format!(
                    "{version} 本机请求了 {n} 次，服务器上排了 {on_server} 次：{matching:?}"
                ));
            }
        }
    }
    Ok(())
}
