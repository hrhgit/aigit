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

fn pending(
    order: u64,
    agent: Option<&str>,
    submitted_at_ms: u64,
    estimated_ms: Option<u64>,
) -> Job {
    Job {
        agent: agent.map(str::to_owned),
        submitted_at_ms,
        estimated_ms,
        ..job(order, None, State::Waiting, build(&format!("out-{order}")))
    }
}

fn assert_selected(jobs: &[Job], limit: usize, expected: &[u64]) {
    let selected: Vec<_> = jobs
        .iter()
        .filter(|job| job.state == State::Waiting && can_start(job, jobs, limit).unwrap())
        .map(|job| job.order)
        .collect();
    assert_eq!(selected, expected);
}

#[test]
fn shorter_jobs_win_until_the_older_job_has_waited_out_the_difference() {
    let long = pending(0, Some("a"), 100, Some(100));
    for (arrival, winner) in [(110, 1), (189, 1), (190, 0), (191, 0)] {
        let short = pending(1, Some("b"), arrival, Some(10));
        assert_eq!(
            can_start(&short, std::slice::from_ref(&long), 1).unwrap(),
            winner == 1
        );
        assert_selected(&[long.clone(), short], 1, &[winner]);
    }
}

#[test]
fn one_agent_can_fill_spare_slots_but_each_pick_changes_the_next_choice() {
    let jobs = [
        pending(0, Some("a"), 100, Some(10)),
        pending(1, Some("a"), 100, Some(11)),
        pending(2, Some("b"), 100, Some(15)),
    ];
    assert_selected(&jobs, 1, &[0]);
    assert_selected(&jobs, 2, &[0, 2]);
    assert_selected(&jobs, 3, &[0, 1, 2]);
    assert_selected(&jobs[..2], 2, &[0, 1]);
}

#[test]
fn charge_each_running_root_once_and_let_waiting_outweigh_the_charge() {
    let mut root = job(0, None, State::Running, build("root"));
    root.agent = Some("a".into());
    let mut child = job(1, Some(&root), State::Running, build("child"));
    child.agent = root.agent.clone();
    let older = pending(2, Some("a"), 100, Some(10));
    let newer = pending(3, Some("b"), 101, Some(10));
    let mut jobs = [root, child, older, newer];
    assert_selected(&jobs, 2, &[3]);
    jobs[3].submitted_at_ms = 111;
    assert_selected(&jobs, 2, &[2]);
    jobs[1] = job(1, None, State::Running, build("second"));
    jobs[1].agent = Some("a".into());
    assert_selected(&jobs, 3, &[3]);
}

#[test]
fn no_history_uses_tickets_and_anonymous_jobs_do_not_share_a_charge() {
    let jobs = [
        pending(0, None, 110, None),
        pending(1, None, 100, None),
        pending(2, Some("a"), 120, None),
        pending(3, Some("a"), 120, None),
        pending(4, Some("b"), 120, None),
    ];
    assert_selected(&jobs, 1, &[0]);
    assert_selected(&jobs, 2, &[0, 1]);
    assert_selected(&jobs, 4, &[0, 1, 2, 4]);
}

#[test]
fn a_legacy_waiter_and_new_controllers_agree_until_the_queue_drains() {
    let mut legacy = serde_json::to_value(pending(1, None, 200, None)).unwrap();
    for key in [
        "submitted_at_ms",
        "estimated_ms",
        "agent",
        "test_key",
        "started_at_ms",
        "wait_ms",
    ] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    let first = pending(0, Some("a"), 100, Some(500));
    let last = pending(2, Some("b"), 300, Some(1));
    let old: Job = serde_json::from_value(legacy).unwrap();
    assert_selected(&[first.clone(), old, last.clone()], 1, &[0]);
    assert_selected(&[first, last], 1, &[2]);
}

#[test]
fn either_winner_can_wake_first_without_changing_the_other_place() {
    let jobs = [
        pending(0, Some("a"), 100, Some(1)),
        pending(1, Some("a"), 100, Some(3)),
        pending(2, Some("b"), 100, Some(10)),
    ];
    assert_selected(&jobs, 2, &[0, 1]);
    for first in [0, 1] {
        let mut after = jobs.clone();
        after[first].started = true;
        after[first].state = State::Running;
        assert_selected(&after, 2, &[1 - first as u64]);
    }
}

#[test]
fn a_second_winner_does_not_cost_its_agent_a_contested_output() {
    let first = pending(0, Some("a"), 100, Some(1));
    let second = pending(1, Some("a"), 100, Some(3));
    let mut rival = pending(2, Some("b"), 100, Some(2));
    rival.resource = first.resource.clone();
    let mut jobs = [first, second, rival];
    // The second caller polls first. It must let the faster job take X
    // before the agent incurs its extra charge for taking Y.
    assert!(!can_start(&jobs[1], &jobs, 2).unwrap());
    assert_selected(&jobs, 2, &[0]);
    jobs[0].state = State::Running;
    jobs[0].started = true;
    assert_selected(&jobs, 2, &[1]);
}

#[test]
fn planning_is_not_a_continuation_and_unknown_durations_still_age() {
    let mut running = job(0, None, State::Running, build("busy"));
    running.agent = Some("a".into());
    let waiting = pending(1, Some("a"), 100, None);
    let mut planned = pending(2, Some("b"), 1000, None);
    planned.started = true;
    planned.source = "local".into();
    planned.resource = waiting.resource.clone();
    assert_selected(&[running, waiting, planned], 2, &[1]);
}

#[test]
fn an_unknown_duration_uses_the_median_and_ties_go_to_the_earlier_ticket() {
    let jobs = [
        pending(0, None, 100, Some(1000)),
        pending(1, None, 100, None),
        pending(2, None, 100, Some(20)),
        pending(3, None, 100, Some(10)),
    ];
    assert_selected(&jobs, 1, &[3]);
    assert_selected(&jobs, 2, &[1, 3]);
    assert_selected(&jobs, 3, &[1, 2, 3]);
}

#[test]
fn blocked_short_jobs_cost_no_slot_or_agent_charge_and_outputs_stay_exclusive() {
    let running = job(0, None, State::Running, build("busy"));
    let mut blocked = pending(1, Some("a"), 100, Some(1));
    blocked.resource = running.resource.clone();
    let mut slow = pending(2, Some("b"), 100, Some(11));
    let fast = pending(3, Some("a"), 100, Some(10));
    slow.resource = fast.resource.clone();
    let free = pending(4, Some("c"), 100, Some(50));
    let jobs = [running, blocked, slow, fast, free];
    assert_selected(&jobs, 2, &[3]);
    assert_selected(&jobs, 3, &[3, 4]);
    assert_selected(&jobs, 0, &[3, 4]);
}

#[test]
fn a_short_new_job_cannot_displace_a_resource_switch_or_a_nested_request() {
    let running = job(0, None, State::Running, build("old"));
    let short = pending(1, None, 101, Some(1));
    let mut switching = running.clone();
    switching.submitted_at_ms = 100;
    switching.estimated_ms = Some(1000);
    switching.resource = short.resource.clone();
    let jobs = [running, short];
    assert!(can_start(&switching, &jobs, 1).unwrap());
    switching.state = State::Waiting;
    assert_selected(&[switching, jobs[1].clone()], 0, &[0]);

    let mut child = job(2, Some(&jobs[0]), State::Waiting, build("out-1"));
    child.submitted_at_ms = 102;
    child.estimated_ms = Some(1000);
    let [parent, short] = jobs;
    assert_selected(&[parent, short, child], 2, &[2]);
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
