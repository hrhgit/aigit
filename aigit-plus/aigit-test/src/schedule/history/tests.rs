use super::*;
use tempfile::tempdir;

fn sample(key: &str, run_ms: Option<u64>) -> Sample {
    Sample {
        test_key: key.into(),
        source: "exec".into(),
        program: Some("cargo".into()),
        agent: Some("agent-3".into()),
        submitted_at_ms: 1_800_000_000_000,
        started_at_ms: Some(1_800_000_000_042),
        finished_at_ms: 1_800_000_000_042 + run_ms.unwrap_or_default(),
        wait_ms: 42,
        run_ms,
        estimated_ms: None,
    }
}

#[test]
fn empty_queries_create_nothing() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path().join("queue");
    assert_eq!(estimate(&home, "a")?, None);
    assert!(recent(&home, 10)?.is_empty());
    assert!(!home.try_exists()?);
    Ok(())
}

#[test]
fn learns_per_key_from_actual_runs_and_keeps_the_submission_snapshot() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path();
    record(home, &sample("a", Some(120)))?;
    assert_eq!(estimate(home, "a")?, Some(120));
    assert_eq!(estimate(home, "b")?, None);
    record(home, &sample("b", Some(0)))?;

    let mut next = sample("a", Some(301));
    next.estimated_ms = Some(90);
    record(home, &next)?;
    assert_eq!(estimate(home, "a")?, Some(241));
    assert_eq!(estimate(home, "b")?, Some(0));
    let latest = recent(home, 1)?;
    let saved = &latest[0];
    assert_eq!(saved.agent, next.agent);
    assert_eq!(saved.program, next.program);
    assert_eq!(saved.source, next.source);
    assert_eq!(saved.submitted_at_ms, next.submitted_at_ms);
    assert_eq!(saved.started_at_ms, next.started_at_ms);
    assert_eq!(saved.finished_at_ms, next.finished_at_ms);
    assert_eq!(saved.wait_ms, next.wait_ms);
    assert_eq!(saved.run_ms, Some(301));
    assert_eq!(saved.estimated_ms, Some(90));

    record(home, &sample("a", Some(100)))?;
    assert_eq!(estimate(home, "a")?, Some(147));
    Ok(())
}

#[test]
fn missing_run_is_visible_but_neither_seeds_nor_updates_an_estimate() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path();
    let mut cancelled = sample("a", None);
    cancelled.started_at_ms = None;
    cancelled.program = None;
    cancelled.agent = None;
    record(home, &cancelled)?;
    assert_eq!(estimate(home, "a")?, None);
    record(home, &sample("a", Some(60)))?;
    let mut reused = sample("a", None);
    reused.estimated_ms = Some(200);
    record(home, &reused)?;
    assert_eq!(estimate(home, "a")?, Some(60));

    let jobs = recent(home, 10)?;
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1].run_ms, None);
    assert_eq!(jobs[1].estimated_ms, Some(200));
    assert_eq!(jobs[2].started_at_ms, None);
    assert_eq!(jobs[2].wait_ms, 42);
    Ok(())
}

#[test]
fn recent_orders_by_finish_then_by_insertion_and_reads_only_requested_rows() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path();
    record(home, &sample("first", Some(20)))?;
    record(home, &sample("tie", Some(20)))?;
    record(home, &sample("older", Some(10)))?;
    // A malformed older row must only fail requests that include it.
    let db = Connection::open(home.join(DB_FILE))?;
    db.execute("UPDATE samples SET sample = '' WHERE id = 3", [])?;
    assert!(recent(home, 0)?.is_empty());
    let jobs = recent(home, 2)?;
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].test_key, "tie");
    assert_eq!(jobs[1].test_key, "first");
    assert!(recent(home, 3).is_err());
    Ok(())
}

#[test]
fn concurrent_first_writers_keep_both_samples_and_use_the_latest_estimate() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for run_ms in [30, 120] {
            let start = &start;
            scope.spawn(move || {
                let mut job = sample("a", Some(run_ms));
                job.finished_at_ms = 1_800_000_000_200;
                start.wait();
                record(home, &job).unwrap();
            });
        }
    });
    let jobs = recent(home, 3)?;
    assert_eq!(jobs.len(), 2);
    let expected = match (jobs[0].run_ms, jobs[1].run_ms) {
        (Some(30), Some(120)) => 60,
        (Some(120), Some(30)) => 90,
        _ => panic!("unexpected samples: {jobs:?}"),
    };
    assert_eq!(estimate(home, "a")?, Some(expected));
    Ok(())
}

#[test]
fn failed_estimate_update_rolls_back_the_sample_and_returns_an_error() -> Result<()> {
    let dir = tempdir()?;
    let home = dir.path();
    record(home, &sample("a", Some(120)))?;
    Connection::open(home.join(DB_FILE))?.execute_batch(
        "CREATE TRIGGER reject_update BEFORE UPDATE ON estimates
         BEGIN SELECT RAISE(ABORT, 'failed update'); END;",
    )?;
    assert!(record(home, &sample("a", Some(300))).is_err());
    assert_eq!(estimate(home, "a")?, Some(120));
    assert_eq!(recent(home, 2)?.len(), 1);
    Ok(())
}
