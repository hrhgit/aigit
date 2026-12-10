//! Pause-point concurrent races (`AIGIT_TEST_PAUSE`): process ordering is
//! determined strictly by `reached`/`go` gate files, never by sleep timing.
use crate::faults::with_forced_allow;
use crate::rng::PauseRace;
use crate::runner::SimState;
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
        PauseRace::MergeWhileMainAdvances => race_merge(sim, &gate, stack_fault),
        PauseRace::SpreadWhileEnqueue | PauseRace::FollowWhileEnqueue => {
            race_mirror(sim, &gate, race)
        }
    }
}

fn race_claim(sim: &mut SimState, gate: &Path, race: PauseRace) -> Result<(), String> {
    // Drain pre-existing `queued` entries, then temporarily install a gated
    // `pre-land` hook so our prep entry pauses mid-check while we race in-place
    // replacement or cancel against `queue run`.
    let _ = sim.lab.run(
        &sim.lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    sim.record_main();
    let hook_path = sim.lab.data().join("hooks").join("pre-land");
    let prev_hook = fs::read_to_string(&hook_path).ok();
    sim.lab.hook(&format!(
        "cat > /dev/null\n\
         if [ ! -f '{g}/seen' ]; then\n\
           : > '{g}/seen'\n\
           : > '{g}/reached'\n\
           while [ ! -f '{g}/go' ]; do sleep 0.02; done\n\
         fi\n\
         exit 0\n",
        g = gate.display()
    ));
    let entry_id = sim.enqueue_clean_prep("race-claim-1")?;
    let repo = sim.lab.repo();
    let prep_path = sim.prep_wd();
    let (reached, res) = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            sim.lab
                .run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None)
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
    match prev_hook {
        Some(prev) => {
            let body = prev.strip_prefix("#!/bin/sh\n").unwrap_or(&prev);
            sim.lab.hook(body);
        }
        None => {
            let _ = fs::remove_file(&hook_path);
        }
    }
    sim.sync_recorded_from_db();
    sim.record_main();
    if !reached {
        return Err(format!("hook gate never reached for {race:?}"));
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
    let has_hook = sim.lab.data().join("hooks").join("pre-land").exists();
    if has_hook {
        sim.enqueue_clean_prep("race-main-read")?;
    }
    let pause = format!("main_read={}", gate.display());
    let repo = sim.lab.repo();
    let prep_path = sim.prep_wd();
    sim.req_seq += 1;
    let seq = sim.req_seq;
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
            let envs: &[(&str, &str)] = if crash_lander {
                &[("AIGIT_FAILPOINT", "after_land"), ("AIGIT_NO_RUNNER", "1")]
            } else {
                &[("AIGIT_NO_RUNNER", "1")]
            };
            if has_hook {
                with_forced_allow(&sim.lab, || {
                    lander_code = sim.lab.run(&repo, &["queue", "run"], envs, None).code;
                });
            } else {
                sim.lab
                    .write(&prep_path, "prep.txt", &format!("race-main-read-{seq}\n"));
                lander_code = sim
                    .lab
                    .run(&prep_path, &["land", "--no-wait"], envs, None)
                    .code;
            }
        }
        release_gate_until(gate, || reader.is_finished());
        (reached, lander_code, reader.join().unwrap())
    });
    sim.sync_recorded_from_db();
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
