//! Hook installation, failpoint injection, power-cut simulation, and
//! pause-point concurrent races for randomized kernel scenarios.
use crate::common::Lab;
use crate::rng::{FaultPlan, HookPlan, KernelFailpoint, PauseRace, PowerCut, WorkdirFailpoint};
use crate::runner::SimState;
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const HOOK_SCRIPT: &str = r#"cat > /dev/null
if [ -f "$AIGIT_DIR/sim-hook-force-allow" ]; then
  exit 0
fi
n=0
if [ -f "$AIGIT_DIR/sim-hook-n" ]; then
  n=$(cat "$AIGIT_DIR/sim-hook-n")
fi
n=$((n + 1))
echo "$n" > "$AIGIT_DIR/sim-hook-n"
total=$(wc -l < "$AIGIT_DIR/sim-hook-plan")
idx=$(( (n - 1) % total + 1 ))
act=$(sed -n "${idx}p" "$AIGIT_DIR/sim-hook-plan")
case "$act" in
  allow) exit 0 ;;
  deny) echo "sim-deny-$n" >&2; exit 1 ;;
  pending_allow)
    if [ -f "$AIGIT_DIR/sim-hook-unblock" ]; then exit 0; fi
    printf '{"decision":"pending","reason":"sim-wait-%s"}\n' "$n"
    exit 0
    ;;
  pending_deny)
    if [ -f "$AIGIT_DIR/sim-hook-unblock" ]; then echo "sim-deny-$n" >&2; exit 1; fi
    printf '{"decision":"pending","reason":"sim-wait-%s"}\n' "$n"
    exit 0
    ;;
esac
exit 0"#;

/// Install the deterministic pre-land hook (or none) dictated by the scenario.
pub fn install_hook(lab: &Lab, plan: &HookPlan) {
    let HookPlan::Script(decisions) = plan else {
        return;
    };
    let mut text = String::new();
    for d in decisions {
        text.push_str(d.as_plan_line());
        text.push('\n');
    }
    fs::write(lab.data().join("sim-hook-plan"), text).unwrap();
    lab.hook(HOOK_SCRIPT);
}

/// Signal that any `pending_*` hook decisions now resolve to their final allow/deny.
pub fn unblock_hook(lab: &Lab) {
    let _ = fs::write(lab.data().join("sim-hook-unblock"), "");
}

/// Run `f` with the pre-land hook temporarily forced to allow, then restore it.
fn with_forced_allow<T>(lab: &Lab, f: impl FnOnce() -> T) -> T {
    let flag = lab.data().join("sim-hook-force-allow");
    fs::write(&flag, "").unwrap();
    let res = f();
    let _ = fs::remove_file(&flag);
    res
}

/// Dispatch the scenario's selected fault injection.
pub fn inject_fault(sim: &mut SimState, fault: FaultPlan) -> Result<(), String> {
    sim.log(format!("=== INJECT FAULT: {fault:?} ==="));
    match fault {
        FaultPlan::KernelFp(fp) => inject_kernel_fp(sim, fp),
        FaultPlan::WorkdirFp(fp) => inject_workdir_fp(sim, fp),
        FaultPlan::Power(cut) => inject_power_cut(sim, cut),
        FaultPlan::Pause {
            race,
            commit_before_merge,
        } => inject_pause_race(sim, race, commit_before_merge),
    }
}

fn inject_kernel_fp(sim: &mut SimState, fp: KernelFailpoint) -> Result<(), String> {
    let name = fp.name();
    match fp {
        KernelFailpoint::AfterVersion => {
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "fp-after-version");
            let path = sim.wd_path(wd);
            let r = sim.lab.run(
                &path,
                &["publish"],
                &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                None,
            );
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            // `after_version` runs after SQLite committed the version; record all
            // versions currently in DB so we verify it is never lost later.
            sim.sync_recorded_from_db();
            sim.record_main();
            sim.log(format!("hit {name} (code 86) on w{wd}"));
            Ok(())
        }
        KernelFailpoint::AfterCandidate
        | KernelFailpoint::BeforeLand
        | KernelFailpoint::AfterLand
        | KernelFailpoint::AfterMain => {
            // Ensure there is a clean queued entry guaranteed to reach the failpoint.
            let wd = sim.ensure_live_wd(0);
            sim.enqueue_clean_private(wd, &format!("fp-{name}"))?;
            let needs_allow = !matches!(fp, KernelFailpoint::AfterCandidate);
            let run_it = || {
                sim.lab.run(
                    &sim.lab.repo(),
                    &["queue", "run"],
                    &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                    None,
                )
            };
            let r = if needs_allow {
                with_forced_allow(&sim.lab, run_it)
            } else {
                run_it()
            };
            sim.record_main();
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            sim.log(format!("hit {name} (code 86) during queue run"));
            Ok(())
        }
    }
}

fn inject_workdir_fp(sim: &mut SimState, fp: WorkdirFailpoint) -> Result<(), String> {
    let name = fp.name();
    match fp {
        WorkdirFailpoint::PublishFullIndex => {
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "fp-full-idx");
            let path = sim.wd_path(wd);
            let r = sim.lab.run(
                &path,
                &["publish"],
                &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                None,
            );
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            sim.log(format!("hit {name} (code 86) on w{wd}"));
            Ok(())
        }
        WorkdirFailpoint::PublishPathsIndex => {
            let wd = sim.ensure_live_wd(0);
            // First publish populates private index_tree on the current base/HEAD.
            sim.edit_private(wd, "fp-paths-prep");
            sim.publish_wd(wd, false)?;
            let file = sim.edit_private(wd, "fp-paths-hit");
            let path = sim.wd_path(wd);
            let r = sim.lab.run(
                &path,
                &["publish", "--path", &file],
                &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                None,
            );
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            sim.log(format!("hit {name} (code 86) on w{wd} ({file})"));
            Ok(())
        }
        WorkdirFailpoint::MergeFiles
        | WorkdirFailpoint::MergeIndex
        | WorkdirFailpoint::MergeHead => {
            let (w_land, w_sync) = sim.ensure_two_live_wds();
            // Advance main via w_land while follow=false so w_sync is behind main.
            sim.land_clean_now(w_land, &format!("prep-{name}"))?;
            // Half the time give w_sync a local commit so finalize() builds a merge commit.
            if sim.seed % 8 >= 4 {
                let file = sim.edit_private(w_sync, &format!("local-{name}"));
                let p = sim.wd_path(w_sync);
                sim.lab.git(&p, &["add", &file]);
                sim.lab.git(&p, &["commit", "-q", "-m", "sim local commit"]);
            }
            let p = sim.wd_path(w_sync);
            let r = sim.lab.run(
                &p,
                &["sync"],
                &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                None,
            );
            sim.sync_recorded_from_db();
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            sim.log(format!("hit {name} (code 86) during sync on w{w_sync}"));
            Ok(())
        }
        WorkdirFailpoint::RequestBeforeRecord => {
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "fp-req-before");
            let (change, ver) = sim.publish_wd(wd, false)?;
            let req = json!({
                "op": "enqueue",
                "change": change,
                "version": ver,
                "message": "sim-req-fp",
                "request_id": format!("sim-fp-{}", sim.seed),
            });
            let r = sim.lab.run(
                &sim.lab.repo(),
                &["request"],
                &[("AIGIT_FAILPOINT", name), ("AIGIT_NO_RUNNER", "1")],
                Some(&req.to_string()),
            );
            if r.code != 86 {
                return Err(format!(
                    "expected failpoint {name} exit 86, got {}: {} {}",
                    r.code, r.out, r.err
                ));
            }
            // Replaying the same request_id must succeed cleanly (previous tx rolled back).
            let replay1 = sim.lab.request(req.clone());
            if replay1.code != 0 {
                return Err(format!(
                    "replaying request after {name} failed: {} {}",
                    replay1.out, replay1.err
                ));
            }
            let replay2 = sim.lab.request(req);
            if replay2.code != 0 || replay2.json != replay1.json {
                return Err(format!(
                    "idempotent replay mismatch: first={} second={}",
                    replay1.out, replay2.out
                ));
            }
            sim.log(format!("hit {name} (code 86) and verified replay"));
            Ok(())
        }
    }
}

fn inject_power_cut(sim: &mut SimState, cut: PowerCut) -> Result<(), String> {
    match cut {
        PowerCut::LostNewestVersion => {
            let wd = sim.ensure_live_wd(0);
            let marker = format!("power-ver-{}", sim.seed);
            let file = format!("power-v-w{wd}.txt");
            let p = sim.wd_path(wd);
            sim.lab.write(&p, &file, &format!("{marker}\n"));
            let (_, ver) = sim.publish_wd(wd, false)?;
            let db = Connection::open(sim.lab.data().join("state.db")).unwrap();
            let deleted = db
                .execute("DELETE FROM versions WHERE commit_sha=?1", [&ver])
                .unwrap();
            if deleted != 1 {
                return Err(format!("expected to delete 1 version row, got {deleted}"));
            }
            sim.power_lost_commits.insert(ver.clone());
            sim.power_expected_files.push((wd, file, marker));
            sim.log(format!("power cut: deleted newest version {ver} on w{wd}"));
            Ok(())
        }
        PowerCut::LostNewestChange => {
            let wd = sim.ensure_live_wd(0);
            let p = sim.wd_path(wd);
            // Start a fresh unqueued change on this workdir.
            let _ = sim.lab.run(&p, &["close"], &[("AIGIT_NO_RUNNER", "1")], None);
            let marker = format!("power-chg-{}", sim.seed);
            let file = format!("power-c-w{wd}.txt");
            sim.lab.write(&p, &file, &format!("{marker}\n"));
            let (change, ver) = sim.publish_wd(wd, false)?;
            let db = Connection::open(sim.lab.data().join("state.db")).unwrap();
            db.execute("DELETE FROM versions WHERE change_id=?1", [&change])
                .unwrap();
            db.execute("DELETE FROM changes WHERE id=?1", [&change])
                .unwrap();
            sim.power_lost_commits.insert(ver);
            sim.power_expected_files.push((wd, file, marker));
            sim.power_expected_changes.push((wd, change.clone()));
            sim.log(format!("power cut: deleted newest change {change} on w{wd}"));
            Ok(())
        }
        PowerCut::CutWorkStateFile | PowerCut::RemoveWorkStateFile => {
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "power-state-file");
            let (change, _) = sim.publish_wd(wd, false)?;
            let p = sim.wd_path(wd);
            let gitdir = sim.lab.git(&p, &["rev-parse", "--absolute-git-dir"]);
            let file = Path::new(&gitdir).join("aigit-work.json");
            if matches!(cut, PowerCut::CutWorkStateFile) {
                fs::write(&file, "{\"change\": \"").unwrap();
            } else {
                let _ = fs::remove_file(&file);
            }
            sim.power_expected_changes.push((wd, change.clone()));
            sim.log(format!("power cut: {cut:?} on w{wd} (change={change})"));
            Ok(())
        }
        PowerCut::StaleSqliteMain => {
            let wd = sim.ensure_live_wd(0);
            sim.land_clean_now(wd, "power-stale-main")?;
            let tip = sim.lab.main();
            let parent = sim.lab.git(&sim.lab.repo(), &["rev-parse", &format!("{tip}~1")]);
            let db = Connection::open(sim.lab.data().join("state.db")).unwrap();
            let durable: i64 = db
                .query_row(
                    "SELECT value FROM meta WHERE key='events_durable'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            db.execute(
                "INSERT INTO meta(key, value) VALUES('last_main', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=?1",
                [&parent],
            )
            .unwrap();
            db.execute("DELETE FROM landings WHERE main_commit=?1", [&tip])
                .unwrap();
            db.execute("DELETE FROM reverted WHERE main_commit=?1", [&tip])
                .unwrap();
            db.execute(
                "UPDATE queue SET state='landing' WHERE candidate=?1 AND state='landed'",
                [&tip],
            )
            .unwrap();
            db.execute("DELETE FROM events WHERE seq > ?1", [durable])
                .unwrap();
            sim.log(format!(
                "power cut: rewound SQLite last_main to {parent} (git main={tip}, durable_events={durable})"
            ));
            Ok(())
        }
        PowerCut::LostUnflushedEvents => {
            // Establish durable watermark by polling events, then emit unflushed events and drop them.
            sim.poll_events();
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "power-unflushed-ev");
            sim.publish_wd(wd, false)?;
            let db = Connection::open(sim.lab.data().join("state.db")).unwrap();
            let durable: i64 = db
                .query_row(
                    "SELECT value FROM meta WHERE key='events_durable'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let dropped = db
                .execute("DELETE FROM events WHERE seq > ?1", [durable])
                .unwrap();
            if dropped == 0 {
                return Err("expected at least 1 unflushed event above events_durable".to_string());
            }
            sim.log(format!(
                "power cut: dropped {dropped} unflushed events above seq {durable}"
            ));
            Ok(())
        }
    }
}

/// Wait until `gate/reached` appears or the spawned thread exits.
fn wait_gate_reached(gate: &Path, finished: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(30);
    while !gate.join("reached").exists() {
        if finished() || Instant::now() >= until {
            return gate.join("reached").exists();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Release a paused command, handling multiple hits of the same pause point.
fn release_gate_until(gate: &Path, finished: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    let _ = fs::remove_file(gate.join("reached"));
    let _ = fs::write(gate.join("go"), "");
    while !finished() && Instant::now() < until {
        if fs::remove_file(gate.join("reached")).is_ok() {
            let _ = fs::write(gate.join("go"), "");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn inject_pause_race(
    sim: &mut SimState,
    race: PauseRace,
    commit_before_merge: bool,
) -> Result<(), String> {
    let gate = sim.lab.root.join("sim-pause-gate");
    let _ = fs::remove_dir_all(&gate);
    fs::create_dir_all(&gate).unwrap();

    match race {
        PauseRace::ClaimReplace | PauseRace::ClaimCancel => {
            let wd = sim.ensure_live_wd(0);
            let entry_id = sim.enqueue_clean_private(wd, "race-claim-1")?;
            let pause = format!("claim={}", gate.display());
            let repo = sim.lab.repo();
            let wd_path = sim.wd_path(wd);
            let (reached, res) = std::thread::scope(|s| {
                let runner = s.spawn(|| {
                    sim.lab.run(
                        &repo,
                        &["queue", "run"],
                        &[("AIGIT_TEST_PAUSE", pause.as_str())],
                        None,
                    )
                });
                let reached = wait_gate_reached(&gate, || runner.is_finished());
                if reached {
                    if matches!(race, PauseRace::ClaimReplace) {
                        let file = format!("w{wd}.txt");
                        sim.lab.write(&wd_path, &file, "race-claim-replaced\n");
                        let _ = sim.lab.run(
                            &wd_path,
                            &["land", "--no-wait"],
                            &[("AIGIT_NO_RUNNER", "1")],
                            None,
                        );
                    } else {
                        let _ = sim.lab.run(
                            &repo,
                            &["queue", "cancel", &entry_id.to_string()],
                            &[("AIGIT_NO_RUNNER", "1")],
                            None,
                        );
                    }
                }
                release_gate_until(&gate, || runner.is_finished());
                (reached, runner.join().unwrap())
            });
            sim.sync_recorded_from_db();
            sim.record_main();
            if !reached {
                return Err(format!("pause point `claim` never reached for {race:?}"));
            }
            if res.code != 0 {
                return Err(format!("queue run failed during {race:?}: {} {}", res.out, res.err));
            }
            sim.log(format!("completed pause race {race:?} on entry {entry_id}"));
            Ok(())
        }
        PauseRace::MainReadLand => {
            let wd = sim.ensure_live_wd(0);
            sim.enqueue_clean_private(wd, "race-main-read")?;
            let pause = format!("main_read={}", gate.display());
            let repo = sim.lab.repo();
            let (reached, res) = std::thread::scope(|s| {
                let reader = s.spawn(|| {
                    sim.lab.run(
                        &repo,
                        &["status"],
                        &[
                            ("AIGIT_TEST_PAUSE", pause.as_str()),
                            ("AIGIT_NO_RUNNER", "1"),
                        ],
                        None,
                    )
                });
                let reached = wait_gate_reached(&gate, || reader.is_finished());
                if reached {
                    with_forced_allow(&sim.lab, || {
                        let _ = sim.lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
                    });
                }
                release_gate_until(&gate, || reader.is_finished());
                (reached, reader.join().unwrap())
            });
            sim.record_main();
            if !reached {
                return Err("pause point `main_read` never reached".to_string());
            }
            if res.code != 0 {
                return Err(format!("status failed during MainReadLand: {} {}", res.out, res.err));
            }
            sim.log("completed pause race MainReadLand".to_string());
            Ok(())
        }
        PauseRace::RequestCheckedDup => {
            let wd = sim.ensure_live_wd(0);
            sim.edit_private(wd, "race-req-dup");
            let (change, ver) = sim.publish_wd(wd, false)?;
            let req = json!({
                "op": "enqueue",
                "change": change,
                "version": ver,
                "message": "sim-race-dup",
                "request_id": format!("sim-race-dup-{}", sim.seed),
            });
            let pause = format!("request_checked={}", gate.display());
            let repo = sim.lab.repo();
            let req_s = req.to_string();
            let (reached, r1, r2) = std::thread::scope(|s| {
                let first = s.spawn(|| {
                    sim.lab.run(
                        &repo,
                        &["request"],
                        &[
                            ("AIGIT_TEST_PAUSE", pause.as_str()),
                            ("AIGIT_NO_RUNNER", "1"),
                        ],
                        Some(&req_s),
                    )
                });
                let reached = wait_gate_reached(&gate, || first.is_finished());
                let second = s.spawn(|| sim.lab.request(req.clone()));
                release_gate_until(&gate, || first.is_finished());
                (reached, first.join().unwrap(), second.join().unwrap())
            });
            if !reached {
                return Err("pause point `request_checked` never reached".to_string());
            }
            if r1.code != 0 || r2.code != 0 || r1.json != r2.json {
                return Err(format!(
                    "RequestCheckedDup mismatch: r1=({}, {}) r2=({}, {})",
                    r1.code, r1.out, r2.code, r2.out
                ));
            }
            sim.log("completed pause race RequestCheckedDup".to_string());
            Ok(())
        }
        PauseRace::MergeWhileMainAdvances => {
            let (w_land, w_sync) = sim.ensure_two_live_wds();
            sim.land_clean_now(w_land, "race-merge-1")?;
            if commit_before_merge {
                let file = sim.edit_private(w_sync, "race-merge-local");
                let p = sim.wd_path(w_sync);
                sim.lab.git(&p, &["add", &file]);
                sim.lab.git(&p, &["commit", "-q", "-m", "sim race local"]);
            }
            let pause = format!("merge={}", gate.display());
            let p_sync = sim.wd_path(w_sync);
            let p_land = sim.wd_path(w_land);
            let repo = sim.lab.repo();
            let (reached, res) = std::thread::scope(|s| {
                let syncing = s.spawn(|| {
                    sim.lab.run(
                        &p_sync,
                        &["sync"],
                        &[
                            ("AIGIT_TEST_PAUSE", pause.as_str()),
                            ("AIGIT_NO_RUNNER", "1"),
                        ],
                        None,
                    )
                });
                let reached = wait_gate_reached(&gate, || syncing.is_finished());
                if reached {
                    sim.lab.write(&p_land, &format!("w{w_land}.txt"), "race-merge-2\n");
                    let _ = sim.lab.run(
                        &p_land,
                        &["land", "--no-wait"],
                        &[("AIGIT_NO_RUNNER", "1")],
                        None,
                    );
                    with_forced_allow(&sim.lab, || {
                        let _ = sim.lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
                    });
                }
                release_gate_until(&gate, || syncing.is_finished());
                (reached, syncing.join().unwrap())
            });
            sim.sync_recorded_from_db();
            sim.record_main();
            if !reached {
                return Err("pause point `merge` never reached".to_string());
            }
            if res.code != 0 {
                return Err(format!("sync failed during MergeWhileMainAdvances: {} {}", res.out, res.err));
            }
            sim.log("completed pause race MergeWhileMainAdvances".to_string());
            Ok(())
        }
        PauseRace::SpreadWhileEnqueue | PauseRace::FollowWhileEnqueue => {
            let (w0, w1) = sim.ensure_two_live_wds();
            sim.enqueue_clean_private(w0, "race-mirror-1")?;
            let point = if matches!(race, PauseRace::SpreadWhileEnqueue) {
                "spread"
            } else {
                "follow"
            };
            let pause = format!("{point}={}", gate.display());
            let repo = sim.lab.repo();
            let p1 = sim.wd_path(w1);
            let (reached, res) = with_forced_allow(&sim.lab, || {
                std::thread::scope(|s| {
                    let runner = s.spawn(|| {
                        sim.lab.run(
                            &repo,
                            &["queue", "run"],
                            &[("AIGIT_TEST_PAUSE", pause.as_str())],
                            None,
                        )
                    });
                    let reached = wait_gate_reached(&gate, || runner.is_finished());
                    if reached {
                        sim.lab.write(&p1, &format!("w{w1}.txt"), "race-mirror-2\n");
                        let _ = sim.lab.run(
                            &p1,
                            &["land", "--no-wait"],
                            &[("AIGIT_NO_RUNNER", "1")],
                            None,
                        );
                    }
                    release_gate_until(&gate, || runner.is_finished());
                    (reached, runner.join().unwrap())
                })
            });
            sim.sync_recorded_from_db();
            sim.record_main();
            if !reached {
                return Err(format!("pause point `{point}` never reached"));
            }
            if res.code != 0 {
                return Err(format!("queue run failed during {race:?}: {} {}", res.out, res.err));
            }
            sim.log(format!("completed pause race {race:?}"));
            Ok(())
        }
    }
}
