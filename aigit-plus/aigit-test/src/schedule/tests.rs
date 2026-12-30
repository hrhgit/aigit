//! Queue snapshots, in ticket order. No polling or sleeps.

use super::*;

fn job(order: u64, parent: Option<&Job>, state: State, resource: Resource) -> Job {
    let id = format!("job-{order}");
    let mut timing = Timing::default();
    timing.started_at_ms = (state == State::Running).then_some(1);
    Job {
        root: parent.map_or_else(|| id.clone(), |p| p.root.clone()),
        parent: parent.map(|p| p.id.clone()),
        id,
        order,
        agent: None,
        submitted_at_ms: 1,
        estimated_ms: None,
        timing,
        pid: 0,
        directory: String::new(),
        source: "exec".into(),
        requested_commit: None,
        requested_command: None,
        started: state == State::Running,
        held_locks: vec![],
        state,
        resource: Some(resource),
        waiting_for_shared_check: false,
        command: None,
    }
}

fn build(output: &str) -> Resource {
    Resource::Build(output.into())
}

fn pending(order: u64, submitted_at_ms: u64, estimated_ms: Option<u64>) -> Job {
    Job {
        submitted_at_ms,
        estimated_ms,
        ..job(order, None, State::Waiting, build(&format!("out-{order}")))
    }
}

fn assert_selected(jobs: &[Job], expected: &[u64]) {
    let selected: Vec<_> = jobs
        .iter()
        .filter(|job| job.state == State::Waiting && can_start(job, jobs).unwrap())
        .map(|job| job.order)
        .collect();
    assert_eq!(selected, expected);
}

/// All want the same output.
fn rivals<const N: usize>(mut jobs: [Job; N]) -> [Job; N] {
    for job in &mut jobs {
        job.resource = Some(build("shared"));
    }
    jobs
}

#[test]
fn everything_with_its_own_output_starts_at_once() {
    let mut jobs: Vec<_> = (0..20).map(|i| pending(i, 100, Some(1000 - i))).collect();
    jobs.push(job(20, None, State::Running, build("busy")));
    assert_selected(&jobs, &(0..20).collect::<Vec<_>>());
}

#[test]
fn a_shorter_job_gets_the_output_until_the_older_one_has_waited_out_the_difference() {
    for (arrival, winner) in [(110, 1), (189, 1), (190, 0), (191, 0)] {
        let jobs = rivals([pending(0, 100, Some(100)), pending(1, arrival, Some(10))]);
        assert_selected(&jobs, &[winner]);
    }
}

#[test]
fn an_unknown_duration_counts_as_typical_and_ties_go_to_the_earlier_ticket() {
    let known = [pending(0, 100, Some(1000)), pending(2, 100, Some(20))];
    let [slow, typical] = known;
    let quick = pending(3, 100, Some(10));
    let unknown = pending(1, 100, None);
    assert_selected(
        &rivals([slow.clone(), unknown.clone(), quick.clone()]),
        &[3],
    );
    assert_selected(&rivals([slow, unknown, typical, quick]), &[3]);
    assert_selected(
        &rivals([pending(0, 110, None), pending(1, 100, None)]),
        &[1],
    );
    assert_selected(
        &rivals([pending(0, 100, None), pending(1, 100, None)]),
        &[0],
    );
}

#[test]
fn planning_is_not_a_continuation() {
    let mut planned = pending(0, 1000, None);
    planned.started = true;
    planned.source = "local".into();
    assert_selected(&rivals([planned, pending(1, 100, None)]), &[1]);
}

#[test]
fn a_short_new_job_cannot_displace_a_resource_switch_or_a_nested_request() {
    let running = job(0, None, State::Running, build("old"));
    let short = pending(1, 101, Some(1));
    let mut switching = running.clone();
    switching.submitted_at_ms = 100;
    switching.estimated_ms = Some(1000);
    switching.resource = short.resource.clone();
    let jobs = [running, short];
    assert!(can_start(&switching, &jobs).unwrap());
    switching.state = State::Waiting;
    assert_selected(&[switching, jobs[1].clone()], &[0]);

    let mut child = job(2, Some(&jobs[0]), State::Waiting, build("out-1"));
    child.submitted_at_ms = 102;
    child.estimated_ms = Some(1000);
    let [parent, short] = jobs;
    assert_selected(&[parent, short, child], &[2]);
}

#[test]
fn crossing_outputs_let_one_side_finish_before_the_other_resumes() {
    let a = job(0, None, State::Running, build("X"));
    let b = job(1, None, State::Running, build("Y"));
    let ay = job(2, Some(&a), State::Waiting, build("Y"));
    let mut bx = job(3, Some(&b), State::Waiting, build("X"));
    let mut jobs = vec![a, b];
    assert!(!can_start(&ay, &jobs).unwrap());
    jobs.push(ay.clone());
    assert!(can_start(&bx, &jobs).unwrap());
    bx.started = true;
    bx.state = State::Running;
    jobs.push(bx);
    assert!(!can_start(&ay, &jobs).unwrap());
    jobs.pop();
    assert!(!can_start(&ay, &jobs).unwrap());
    jobs.remove(1);
    assert!(can_start(&ay, &jobs).unwrap());
}

#[test]
fn siblings_queue_for_the_same_output() {
    for output in [build("X"), Resource::Worktree("X".into())] {
        let parent = job(0, None, State::Running, output.clone());
        let peer = job(1, None, State::Waiting, output.clone());
        let first = job(2, Some(&parent), State::Waiting, output.clone());
        let next = job(3, Some(&parent), State::Waiting, output);
        let independent = job(4, Some(&parent), State::Waiting, build("Y"));
        let mut jobs = vec![parent, peer, first];
        assert!(can_start(&jobs[2], &jobs).unwrap());
        assert!(!can_start(&jobs[1], &jobs).unwrap());
        assert!(!can_start(&next, &jobs).unwrap());
        jobs[2].started = true;
        jobs[2].state = State::Running;
        assert!(!can_start(&next, &jobs).unwrap());
        assert!(can_start(&independent, &jobs).unwrap());
        jobs.pop();
        assert!(can_start(&next, &jobs).unwrap());
    }
}

#[test]
fn a_waiting_lock_owner_can_run_before_the_nested_lock_request() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.lock");
    let worker_lock = WorkerLock::try_acquire(dir.path()).unwrap().unwrap();
    let shared_lock = fsutil::lock_exclusive(&shared).unwrap();
    let parent = job(0, None, State::Running, build("X"));
    let mut owner = job(1, None, State::Waiting, build("X"));
    owner.started = true;
    let worker = Resource::Worker(dir.path().to_owned());
    owner.held_locks.push(worker.clone());
    let fast = job(2, Some(&parent), State::Waiting, worker);
    let check = job(3, Some(&parent), State::Waiting, Resource::Shared(shared));
    let mut jobs = vec![parent, owner];
    assert!(!can_start(&jobs[1], &jobs).unwrap());
    assert!(!can_start(&fast, &jobs).unwrap());
    jobs.push(fast);
    let mut unrelated = job(4, None, State::Waiting, build("X"));
    unrelated.started = true;
    unrelated
        .held_locks
        .push(Resource::Worker(dir.path().join("other")));
    let blocked = [jobs[0].clone(), jobs[2].clone()];
    assert!(!can_start(&unrelated, &blocked).unwrap());
    assert!(can_start(&jobs[1], &jobs).unwrap());
    jobs[1].state = State::Running;
    assert!(!can_start(&jobs[2], &jobs).unwrap());
    assert!(!can_start(&check, &jobs).unwrap());
    drop(shared_lock);
    assert!(can_start(&check, &jobs).unwrap());
    assert!(!can_start(&jobs[2], &jobs).unwrap());
    drop(worker_lock);
    assert!(can_start(&jobs[2], &jobs).unwrap());
    jobs.remove(1);
    assert!(can_start(&jobs[1], &jobs).unwrap());
}

#[test]
fn ancestors_keep_their_outputs_against_unrelated_work() {
    let outer = job(0, None, State::Running, build("X"));
    let middle = job(1, Some(&outer), State::Running, build("Y"));
    let peer = job(2, None, State::Waiting, build("X"));
    let inner = job(3, Some(&middle), State::Waiting, build("X"));
    let independent = job(4, None, State::Waiting, build("Y"));
    let jobs = [outer, middle, peer, inner];
    assert!(!can_start(&jobs[2], &jobs).unwrap());
    assert!(can_start(&jobs[3], &jobs).unwrap());
    assert!(!can_start(&independent, &jobs).unwrap());
    // After the innermost call exits the outer job is still using X.
    assert!(!can_start(&jobs[2], &jobs[..3]).unwrap());
    assert!(can_start(&jobs[2], &[]).unwrap());
}

#[test]
fn a_nested_child_does_not_release_its_parents_output_to_a_sibling() {
    let root = job(0, None, State::Running, build("root"));
    let first = job(1, Some(&root), State::Running, build("X"));
    let sibling = job(2, Some(&root), State::Waiting, build("X"));
    let child = job(3, Some(&first), State::Waiting, build("Y"));
    let jobs = [root, first, sibling, child];
    assert!(!can_start(&jobs[2], &jobs).unwrap());
    assert!(can_start(&jobs[3], &jobs).unwrap());
}

#[test]
fn nextest_and_cargo_agree_on_literal_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let direct = |args: &[&str]| {
        let argv = args.iter().copied().map(OsString::from).collect::<Vec<_>>();
        Resource::initial(dir.path(), "exec", Some(&argv))
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        direct(&[
            "cargo-nextest",
            "nextest",
            "run",
            "--workspace",
            "--profile",
            "ci",
            "--no-tests=pass",
        ]),
        direct(&["cargo", "test"])
    );
    let expected = direct(&[
        "cargo-nextest",
        "nextest",
        "run",
        "--target-dir",
        "my output",
    ]);
    let mut cmd = Command::new("sh");
    cmd.current_dir(dir.path()).env("CARGO_TARGET_DIR", "env");
    for script in [
        "cargo check --target-dir 'my output'",
        r#"cargo nextest run --target-dir="my output""#,
        "cargo-nextest nextest run --target-dir='my output' -E 'test(foo) & test(bar)'",
    ] {
        assert_eq!(Resource::configured(&cmd, script), expected);
    }
    let default = Resource::configured(&cmd, "cargo build");
    assert_ne!(expected, default);
    for script in [
        "cargo-nextest nextest run --workspace --profile ci --no-tests=pass",
        "cargo test -- --target-dir other",
        "cargo build && cargo check --target-dir other",
        "cargo check --target-dir \"$OUTPUT\"",
        "cargo check --target-dir 'unfinished",
    ] {
        assert_eq!(Resource::configured(&cmd, script), default);
    }
}
