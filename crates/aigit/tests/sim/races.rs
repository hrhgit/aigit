//! Pause-point concurrent races (`AIGIT_TEST_PAUSE`): process ordering is
//! determined strictly by `reached`/`go` gate files, never by sleep timing.
use crate::faults::with_forced_allow;
use crate::rng::PauseRace;
use crate::runner::SimState;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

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

pub fn inject_pause_race(
    sim: &mut SimState,
    race: PauseRace,
    stack_fault: bool,
) -> Result<(), String> {
    let gate = sim.lab.root.join("sim-pause-gate");
    let _ = fs::remove_dir_all(&gate);
    fs::create_dir_all(&gate).unwrap();
    match race {
        PauseRace::ClaimReplace | PauseRace::ClaimCancel => race_claim(sim, &gate, race),
        PauseRace::MainReadLand => race_main_read(sim, &gate, stack_fault),
        PauseRace::RequestCheckedDup => race_request_checked(sim, &gate),
        PauseRace::MergeWhileMainAdvances => race_merge(sim, &gate, stack_fault),
        PauseRace::SpreadWhileEnqueue | PauseRace::FollowWhileEnqueue => {
            race_mirror(sim, &gate, race)
        }
    }
}

fn race_claim(sim: &mut SimState, gate: &Path, race: PauseRace) -> Result<(), String> {
    // Drain pre-existing `queued` entries so our prep entry is paused at `claim`
    // (any `waiting` entries remain in place).
    let _ = sim.lab.run(
        &sim.lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    sim.record_main();
    let entry_id = sim.enqueue_clean_prep("race-claim-1")?;
    let pause = format!("claim={}", gate.display());
    let repo = sim.lab.repo();
    let prep_path = sim.prep_wd();
    let (reached, res) = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            sim.lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        let reached = wait_gate_reached(gate, || runner.is_finished());
        if reached {
            if matches!(race, PauseRace::ClaimReplace) {
                sim.lab
                    .write(&prep_path, "prep.txt", "race-claim-replaced\n");
                let _ = sim.lab.run(
                    &prep_path,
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
        release_gate_until(gate, || runner.is_finished());
        (reached, runner.join().unwrap())
    });
    sim.sync_recorded_from_db();
    sim.record_main();
    if !reached {
        return Err(format!("pause point `claim` never reached for {race:?}"));
    }
    if res.code != 0 {
        return Err(format!(
            "queue run failed during {race:?}: {} {}",
            res.out, res.err
        ));
    }
    sim.log(format!("completed pause race {race:?} on entry {entry_id}"));
    Ok(())
}

fn race_main_read(sim: &mut SimState, gate: &Path, crash_lander: bool) -> Result<(), String> {
    sim.enqueue_clean_prep("race-main-read")?;
    let pause = format!("main_read={}", gate.display());
    let repo = sim.lab.repo();
    let (reached, lander_code, res) = std::thread::scope(|s| {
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
        let reached = wait_gate_reached(gate, || reader.is_finished());
        let mut lander_code = 0;
        if reached {
            with_forced_allow(&sim.lab, || {
                let envs: &[(&str, &str)] = if crash_lander {
                    &[("AIGIT_FAILPOINT", "after_land"), ("AIGIT_NO_RUNNER", "1")]
                } else {
                    &[("AIGIT_NO_RUNNER", "1")]
                };
                lander_code = sim.lab.run(&repo, &["queue", "run"], envs, None).code;
            });
        }
        release_gate_until(gate, || reader.is_finished());
        (reached, lander_code, reader.join().unwrap())
    });
    sim.record_main();
    if !reached {
        return Err("pause point `main_read` never reached".to_string());
    }
    if crash_lander && lander_code != 86 {
        return Err(format!(
            "stacked after_land during MainReadLand expected exit 86, got {lander_code}"
        ));
    }
    if res.code != 0 {
        return Err(format!(
            "status failed during MainReadLand: {} {}",
            res.out, res.err
        ));
    }
    sim.log(format!(
        "completed pause race MainReadLand (crash_lander={crash_lander})"
    ));
    Ok(())
}

fn race_request_checked(sim: &mut SimState, gate: &Path) -> Result<(), String> {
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
        let reached = wait_gate_reached(gate, || first.is_finished());
        let second = s.spawn(|| sim.lab.request(req.clone()));
        release_gate_until(gate, || first.is_finished());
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

fn race_merge(sim: &mut SimState, gate: &Path, commit_before_merge: bool) -> Result<(), String> {
    // Drain existing queued entries before picking a clean sync workdir so no
    // earlier shared-file edit lands concurrently and causes a pending conflict.
    let _ = sim.lab.run(
        &sim.lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    sim.record_main();
    let w_sync = sim.pick_clean_sync_wd();
    sim.land_clean_prep_now("race-merge-1")?;
    if commit_before_merge {
        let file = sim.edit_private(w_sync, "race-merge-local");
        let p = sim.wd_path(w_sync);
        sim.lab.git(&p, &["add", &file]);
        sim.lab.git(&p, &["commit", "-q", "-m", "sim race local"]);
    }
    let pause = format!("merge={}", gate.display());
    let p_sync = sim.wd_path(w_sync);
    let p_prep = sim.prep_wd();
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
        let reached = wait_gate_reached(gate, || syncing.is_finished());
        if reached {
            sim.lab.write(&p_prep, "prep.txt", "race-merge-2\n");
            let _ = sim.lab.run(
                &p_prep,
                &["land", "--no-wait"],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            with_forced_allow(&sim.lab, || {
                let _ = sim
                    .lab
                    .run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
            });
        }
        release_gate_until(gate, || syncing.is_finished());
        (reached, syncing.join().unwrap())
    });
    sim.sync_recorded_from_db();
    sim.record_main();
    if !reached {
        return Err("pause point `merge` never reached".to_string());
    }
    if res.code != 0 {
        return Err(format!(
            "sync failed during MergeWhileMainAdvances: {} {}",
            res.out, res.err
        ));
    }
    sim.log("completed pause race MergeWhileMainAdvances".to_string());
    Ok(())
}

fn race_mirror(sim: &mut SimState, gate: &Path, race: PauseRace) -> Result<(), String> {
    let w1 = sim.ensure_live_wd(0);
    sim.enqueue_clean_prep("race-mirror-1")?;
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
            let reached = wait_gate_reached(gate, || runner.is_finished());
            if reached {
                sim.lab.write(&p1, &format!("w{w1}.txt"), "race-mirror-2\n");
                let _ = sim.lab.run(
                    &p1,
                    &["land", "--no-wait"],
                    &[("AIGIT_NO_RUNNER", "1")],
                    None,
                );
            }
            release_gate_until(gate, || runner.is_finished());
            (reached, runner.join().unwrap())
        })
    });
    sim.sync_recorded_from_db();
    sim.record_main();
    if !reached {
        return Err(format!("pause point `{point}` never reached"));
    }
    if res.code != 0 {
        return Err(format!(
            "queue run failed during {race:?}: {} {}",
            res.out, res.err
        ));
    }
    sim.log(format!("completed pause race {race:?}"));
    Ok(())
}
