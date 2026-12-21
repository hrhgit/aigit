//! Randomized kernel scenario tests (docs/core/testing.md, "随机场景").
//!
//! Environment variables:
//! - `AIGIT_SIM_SEED=<u64>`: replay a specific scenario seed (or base seed when
//!   combined with `AIGIT_SIM_COUNT`).
//! - `AIGIT_SIM_COUNT=<usize>`: number of scenarios to execute (e.g. overnight).
//! - `AIGIT_TEST_LONG=1`: run the expensive tier count when `AIGIT_SIM_COUNT` is unset.
#[path = "../common/mod.rs"]
mod common;
mod faults;
mod history;
mod invariants;
mod multi;
mod ops;
mod races;
mod rng;
mod runner;
mod snapshot;
mod storage;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const DEFAULT_SCENARIOS: usize = 12;
const LONG_SCENARIOS: usize = 64;

fn plan_seeds() -> Vec<u64> {
    let explicit_seed = rng::env_seed();
    let explicit_count = rng::env_count();
    let count = match (explicit_count, explicit_seed) {
        (Some(n), _) => n,
        (None, Some(_)) => 1,
        (None, None) if common::expensive() => LONG_SCENARIOS,
        (None, None) => DEFAULT_SCENARIOS,
    };
    let base = explicit_seed.unwrap_or_else(rng::random_seed);
    (0..count).map(|i| base.wrapping_add(i as u64)).collect()
}

#[test]
fn random_kernel_scenarios() {
    let seeds = plan_seeds();
    let total = seeds.len();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4)
        .min(total);

    let next_idx = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let failure: Mutex<Option<String>> = Mutex::new(None);

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if failure.lock().unwrap().is_some() {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total {
                    break;
                }
                let seed = seeds[idx];
                let res = std::panic::catch_unwind(|| runner::run_scenario(seed));
                match res {
                    Ok(Ok(())) => {
                        let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if total >= 50 && finished.is_multiple_of(50) {
                            eprintln!("[sim] passed {finished}/{total} scenarios");
                        }
                    }
                    Ok(Err(msg)) => {
                        let mut slot = failure.lock().unwrap();
                        if slot.is_none() {
                            *slot = Some(msg);
                        }
                        break;
                    }
                    Err(payload) => {
                        let panic_msg = payload
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
                            .unwrap_or_else(|| "unknown panic".to_string());
                        let mut slot = failure.lock().unwrap();
                        if slot.is_none() {
                            *slot = Some(format!(
                                "panic on seed {seed} (replay: AIGIT_SIM_SEED={seed} cargo test --test sim -- --nocapture): {panic_msg}"
                            ));
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(msg) = failure.into_inner().unwrap() {
        panic!("{msg}");
    }
}
