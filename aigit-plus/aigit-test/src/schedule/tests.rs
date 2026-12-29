//! Queue snapshots, in ticket order. No polling or sleeps.

use super::*;

fn job(order: u64, parent: Option<&Job>, state: State, resource: Resource) -> Job {
    let id = format!("job-{order}");
    Job {
        root: parent.map_or_else(|| id.clone(), |p| p.root.clone()),
        parent: parent.map(|p| p.id.clone()),
        id,
        order,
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

#[test]
fn crossing_outputs_let_one_side_finish_before_the_other_resumes() {
    let a = job(0, None, State::Running, build("X"));
    let b = job(1, None, State::Running, build("Y"));
    let ay = job(2, Some(&a), State::Waiting, build("Y"));
    let mut bx = job(3, Some(&b), State::Waiting, build("X"));
    let mut jobs = vec![a, b];
    assert!(!can_start(&ay, &jobs, 2).unwrap());
    jobs.push(ay.clone());
    assert!(can_start(&bx, &jobs, 2).unwrap());
    bx.started = true;
    bx.state = State::Running;
    jobs.push(bx);
    assert!(!can_start(&ay, &jobs, 2).unwrap());
    jobs.pop();
    assert!(!can_start(&ay, &jobs, 2).unwrap());
    jobs.remove(1);
    assert!(can_start(&ay, &jobs, 2).unwrap());
}

#[test]
fn siblings_share_a_slot_but_queue_for_the_same_output() {
    for output in [build("X"), Resource::Worktree("X".into())] {
        let parent = job(0, None, State::Running, output.clone());
        let peer = job(1, None, State::Waiting, output.clone());
        let first = job(2, Some(&parent), State::Waiting, output.clone());
        let next = job(3, Some(&parent), State::Waiting, output);
        let independent = job(4, Some(&parent), State::Waiting, build("Y"));
        let mut jobs = vec![parent, peer, first];
        assert!(can_start(&jobs[2], &jobs, 1).unwrap());
        assert!(!can_start(&jobs[1], &jobs, 1).unwrap());
        assert!(!can_start(&next, &jobs, 1).unwrap());
        jobs[2].started = true;
        jobs[2].state = State::Running;
        assert!(!can_start(&next, &jobs, 0).unwrap());
        assert!(can_start(&independent, &jobs, 1).unwrap());
        jobs.pop();
        assert!(can_start(&next, &jobs, 1).unwrap());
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
    assert!(!can_start(&jobs[1], &jobs, 2).unwrap());
    assert!(!can_start(&fast, &jobs, 2).unwrap());
    jobs.push(fast);
    let mut unrelated = job(4, None, State::Waiting, build("X"));
    unrelated.started = true;
    unrelated
        .held_locks
        .push(Resource::Worker(dir.path().join("other")));
    let blocked = [jobs[0].clone(), jobs[2].clone()];
    assert!(!can_start(&unrelated, &blocked, 0).unwrap());
    assert!(can_start(&jobs[1], &jobs, 2).unwrap());
    // Only a job that has already started could be holding the needed lock.
    let new_job = job(4, None, State::Waiting, build("Y"));
    assert!(!can_start(&new_job, &jobs[..1], 1).unwrap());
    assert!(!can_start(&new_job, &blocked, 1).unwrap());
    assert!(can_start(&jobs[1], &jobs, 1).unwrap());
    jobs[1].state = State::Running;
    assert!(!can_start(&new_job, &jobs, 1).unwrap());
    assert!(!can_start(&jobs[2], &jobs, 2).unwrap());
    assert!(!can_start(&check, &jobs, 2).unwrap());
    drop(shared_lock);
    assert!(can_start(&check, &jobs, 2).unwrap());
    assert!(!can_start(&jobs[2], &jobs, 2).unwrap());
    drop(worker_lock);
    assert!(!can_start(&jobs[2], &jobs, 1).unwrap());
    assert!(can_start(&jobs[2], &jobs, 2).unwrap());
    jobs.remove(1);
    assert!(can_start(&jobs[1], &jobs, 1).unwrap());
}

#[test]
fn ancestors_keep_their_outputs_against_unrelated_work_even_with_spare_capacity() {
    let outer = job(0, None, State::Running, build("X"));
    let middle = job(1, Some(&outer), State::Running, build("Y"));
    let peer = job(2, None, State::Waiting, build("X"));
    let inner = job(3, Some(&middle), State::Waiting, build("X"));
    let independent = job(4, None, State::Waiting, build("Y"));
    let jobs = [outer, middle, peer, inner];
    for limit in [0, 2] {
        assert!(!can_start(&jobs[2], &jobs, limit).unwrap());
        assert!(can_start(&jobs[3], &jobs, limit).unwrap());
        assert!(!can_start(&independent, &jobs, limit).unwrap());
        // After the innermost call exits the outer job is still using X.
        assert!(!can_start(&jobs[2], &jobs[..3], limit).unwrap());
        assert!(can_start(&jobs[2], &[], limit).unwrap());
    }
}

#[test]
fn a_nested_child_does_not_release_its_parents_output_to_a_sibling() {
    let root = job(0, None, State::Running, build("root"));
    let first = job(1, Some(&root), State::Running, build("X"));
    let sibling = job(2, Some(&root), State::Waiting, build("X"));
    let child = job(3, Some(&first), State::Waiting, build("Y"));
    let jobs = [root, first, sibling, child];
    assert!(!can_start(&jobs[2], &jobs, 1).unwrap());
    assert!(can_start(&jobs[3], &jobs, 1).unwrap());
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
    let expected = direct(&["cargo-nextest", "nextest", "run", "--target-dir", "my output"]);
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
