//! Real black-box counterexamples for checkless landings while a slow
//! `followCommand` is paused: both direct landing completion and exact
//! `landed` event delivery must happen before `followCommand` returns, without
//! any query command or manual `plugin run` kicking event delivery.
use super::common::{Lab, Run, wait_locks_free};
use super::{before_follow_returns, head, lock_free, slow_follow};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const LAND_TIMEOUT: Duration = Duration::from_secs(15);
const RUNNER_TIMEOUT: Duration = Duration::from_secs(60);

/// Release the callback even when an assertion panics in a scoped thread.
pub(super) struct ReleaseGate<'a>(pub(super) &'a Path);

impl Drop for ReleaseGate<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), "");
    }
}

/// Observe the shared lock and per-subscriber locks without kicking delivery.
pub(super) fn event_locks_free(lab: &Lab) -> bool {
    wait_locks_free(&lab.data(), &["event.lock"], Duration::from_millis(100)).is_ok()
}

/// True when `got` contains a delivered `landed` event matching both `entry`
/// and `commit` (`data.main`). Reads only the subscriber's output file.
pub(super) fn landed_event_received(got: &Path, entry: i64, commit: &str) -> bool {
    let Ok(text) = fs::read_to_string(got) else {
        return false;
    };
    text.lines().any(|line| {
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        ev["kind"] == "landed"
            && ev["data"]["entry"].as_i64() == Some(entry)
            && ev["data"]["main"].as_str() == Some(commit)
    })
}

fn wait_bounded(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < limit,
            "timed out after {limit:?} waiting for: {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run a direct `aigit land --no-wait` command with a bounded deadline and
/// verify the command itself finishes before `followCommand` returns, so a
/// stalled landing command is clearly distinguished from missing event wakeup.
fn direct_land_before_follow_returns(lab: &Lab, dir: &Path, gate: &Path, what: &str) -> Run {
    let run = lab.run_timeout(dir, &["land", "--no-wait"], &[], None, LAND_TIMEOUT);
    assert!(
        !gate.join("returned").exists(),
        "{what}: direct land command only finished after followCommand returned"
    );
    assert_eq!(
        run.code, 0,
        "{what}: direct land command failed: {} {}",
        run.out, run.err
    );
    run
}

fn landed_entry(lab: &Lab, report: &Value, what: &str) -> (i64, String) {
    assert_eq!(
        report["entry"]["state"], "landed",
        "{what}: expected immediate checkless landing, got {report}"
    );
    let entry = report["entry"]["entry"]
        .as_i64()
        .unwrap_or_else(|| panic!("{what}: missing entry id: {report}"));
    let commit = report["entry"]["candidate"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("{what}: missing landed commit: {report}"))
        .to_string();
    assert_eq!(
        lab.main(),
        commit,
        "{what}: refs/aigit/main did not advance to {commit}"
    );
    (entry, commit)
}

// 反例 1：无 pre-land 时，第一个 followCommand 已持 spread.lock 暂停；
// 第二笔无需检查的直接落地应在放行前既完成也投递对应提交的 landed 事件，
// 期间禁止调用查询命令或手动 `plugin run` 触发投递。
#[test]
fn a_slow_follow_command_does_not_hold_up_a_checkless_second_landing_or_its_event() {
    let lab = Lab::new("slow-follow-checkless-second");
    let repo = lab.repo();
    let got = lab.root.join("got-events");
    lab.plugin("rec", &format!("cat >> '{}'", got.display()));
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.settle();
    lab.quiet(&repo, &["plugin", "add", "rec", "--on-event"]);
    let gate = lab.root.join("gate");
    slow_follow(&lab, &w3, &gate, "");

    lab.write(&w1, "a.txt", "a\n");
    let r1 = lab.quiet(&w1, &["land", "--no-wait"]);
    let (e1, c1) = landed_entry(&lab, &r1, "first checkless land");

    std::thread::scope(|s| {
        let runner =
            s.spawn(|| lab.run_timeout(&repo, &["queue", "run"], &[], None, RUNNER_TIMEOUT));
        let release = ReleaseGate(&gate);
        wait_bounded(
            START_TIMEOUT,
            "the walk to stop in w3's followCommand",
            || gate.join("started").exists(),
        );
        assert!(
            !lock_free(&lab, "spread.lock"),
            "first followCommand must hold spread.lock while paused"
        );
        before_follow_returns(
            &lab,
            &gate,
            &format!("first landing's event (entry {e1}, commit {c1}) handed over"),
            || landed_event_received(&got, e1, &c1),
        );
        before_follow_returns(
            &lab,
            &gate,
            "first event delivery finishes before second landing",
            || event_locks_free(&lab),
        );

        lab.write(&w2, "b.txt", "b\n");
        let r2 = direct_land_before_follow_returns(
            &lab,
            &w2,
            &gate,
            "second checkless direct land command completes",
        );
        let (e2, c2) = landed_entry(&lab, &r2.json, "second checkless land");
        assert_ne!(c2, c1);
        // Do not invoke any query command or `plugin run`; observe delivery
        // solely from the subscriber's output file.
        before_follow_returns(
            &lab,
            &gate,
            &format!(
                "second checkless landing's event (entry {e2}, commit {c2}) delivered after direct land completed"
            ),
            || landed_event_received(&got, e2, &c2),
        );
        drop(release);
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    lab.settle();
    assert_eq!(head(&lab, &w3), lab.main());
    assert_eq!(lab.read(&w3, "a.txt"), "a\n");
    assert_eq!(lab.read(&w3, "b.txt"), "b\n");
    assert_eq!(lab.commits_on_main(), 3);
}

// 反例 2：主检出已接入且配置了慢 followCommand 时，首笔无检查落地应在主检出回调
// 返回前既完成也送达对应提交的 landed 事件，不依赖查询命令或手动 `plugin run`。
#[test]
fn a_slow_main_checkout_follow_command_does_not_hold_up_the_first_checkless_landing_event() {
    let lab = Lab::new("slow-main-follow-checkless-first");
    let repo = lab.repo();
    let got = lab.root.join("got-events");
    lab.plugin("rec", &format!("cat >> '{}'", got.display()));
    lab.quiet(&repo, &["connect", repo.to_str().unwrap()]);
    let w1 = lab.connect("w1");
    lab.settle();
    lab.quiet(&repo, &["plugin", "add", "rec", "--on-event"]);
    let gate = lab.root.join("gate");
    slow_follow(&lab, &repo, &gate, "");

    let release = ReleaseGate(&gate);
    lab.write(&w1, "a.txt", "a\n");
    let r1 = direct_land_before_follow_returns(
        &lab,
        &w1,
        &gate,
        "first checkless direct land command completes",
    );
    let (e1, c1) = landed_entry(&lab, &r1.json, "first checkless land");
    wait_bounded(
        START_TIMEOUT,
        "enlisted main checkout's followCommand to start",
        || gate.join("started").exists(),
    );
    // Do not invoke any query command or `plugin run`; observe delivery
    // solely from the subscriber's output file.
    before_follow_returns(
        &lab,
        &gate,
        &format!(
            "first checkless landing's event (entry {e1}, commit {c1}) delivered after direct land completed"
        ),
        || landed_event_received(&got, e1, &c1),
    );
    drop(release);
    lab.settle();
    assert_eq!(head(&lab, &repo), c1);
    assert_eq!(lab.branch_main(), c1);
    assert_eq!(lab.read(&repo, "a.txt"), "a\n");
    assert_eq!(lab.commits_on_main(), 2);
}
