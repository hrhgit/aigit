use super::*;
use aigit_plugin_kit::now;

const MARKER: &str = "[aigit-message:a:1]";

struct Host {
    repo: TestRepo,
    state: Value,
}

impl Host {
    fn new(name: &str) -> Self {
        let mut repo = TestRepo::new("aigit-message", name, message_bin());
        let script = repo.root.join("fake-aigit");
        repo.write_exec(
            &script,
            r#"#!/bin/sh
case "$1 $2" in
    "agent sessions") cat sessions.json ;;
    "agent turns") echo '{"ok":true,"turns":[]}' ;;
    "agent messages")
        test "$3 $4" = "--to demo/s1" || exit 2
        if [ "$5" != --all ]; then cat pending.json; exit; fi
        if [ -s transcript ]; then state=delivered
        elif [ -f incomplete ]; then state=unsure
        else state=dropped; fi
        printf '{"ok":true,"messages":[{"at":%s000,"from":"message","key":"aigit-message:a:1","to":"demo/s1","state":"%s"}]}\n' "$(($(date +%s)+1))" "$state"
        ;;
    "agent say"|"-C "*)
        if [ "$1" = -C ]; then shift 2; fi
        test "$*" = "agent say --input --json" || exit 2
        cat > native-request.json
        grep -Fq '"to":"demo/s1"' native-request.json || exit 2
        grep -Fq '"key":"aigit-message:a:1"' native-request.json || exit 2
        grep -Fq '[aigit-message:a:1]' native-request.json || exit 2
        printf '%s\n' send >> calls
        if [ -f interrupt ]; then
            rm interrupt
            if [ -f accept ]; then cat native-request.json >> transcript; fi
            if [ -f crash ]; then kill -KILL "$PPID"; fi
            exit 71
        fi
        if [ -f block ]; then
            touch handing-off
            for i in $(seq 1 250); do
                if [ -f proceed ]; then break; fi
                sleep 0.02
            done
            test -f proceed || exit 72
        fi
        cat native-request.json >> transcript
        echo '{"ok":true,"confirmed":true}'
        ;;
    *) exit 3 ;;
esac
"#,
        );
        repo.set_env("AIGIT_EXE", script.to_string_lossy().into_owned());
        let mut state = mail("a");
        state["messages"]["a:1"]["to_agent"] = json!("demo");
        state["messages"]["a:1"]["to_session"] = json!("s1");
        let host = Self { repo, state };
        host.live(Some(now()), true, false);
        host.write("transcript", "");
        host.write("interrupt", "");
        host
    }

    fn write(&self, name: &str, contents: &str) {
        self.repo.write(&self.repo.repo, name, contents);
    }

    fn live(&self, idle: Option<i64>, confirmed: bool, pending: bool) {
        let held = if pending {
            json!([{"from":"tell","key":"aigit-message:a:1"}])
        } else {
            json!([])
        };
        self.write(
            "pending.json",
            &json!({"ok":true,"messages":held}).to_string(),
        );
        let can = if self.repo.repo.join("can-interrupt").exists() {
            json!(["interrupt"])
        } else {
            json!([])
        };
        self.write("sessions.json",&json!({"ok":true,"sessions":[{"session":"demo/s1","dir":self.repo.repo,"phase":if idle.is_some()&&confirmed{"idle"}else{"busy"},"idle_at":idle.map(|t|t*1000),"can":can}]}).to_string());
    }

    fn receive(&self) -> RunOut {
        receive(&self.repo, &[("a", self.state.clone())])
    }

    fn refresh(&self, machine: &str) -> Value {
        let request = json!({"protocol":1,"op":"refresh","machine":machine});
        let out = self.repo.exec(
            message_bin(),
            &self.repo.repo,
            &["multi-facts", "--json"],
            &[],
            Some(&serde_json::to_vec(&request).unwrap()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        out.json
    }

    fn start(&self) -> Value {
        let out = self.receive();
        assert_eq!(out.code, 0, "{out:?}");
        let attempt = attempt(&out.json);
        assert_eq!(attempt["outcome"]["status"], "uncertain", "{out:?}");
        attempt.clone()
    }

    fn calls(&self) -> usize {
        self.repo.read(&self.repo.repo, "calls").lines().count()
    }

    fn native(&self, steer: bool, queue: bool) {
        if steer {
            self.write("can-interrupt", "");
        }
        let can = if steer {
            json!(["interrupt"])
        } else if queue {
            json!(["wake"])
        } else {
            json!([])
        };
        self.write("sessions.json",&json!({"ok":true,"sessions":[{"session":"demo/s1","dir":self.repo.repo,"phase":"busy","can":can}]}).to_string());
    }
}

fn attempt(reply: &Value) -> &Value {
    &reply["result"]["deliveries"][0]["attempts"][0]
}

#[test]
fn accepted_before_reply_was_lost_is_confirmed_from_history_without_sending_again() {
    let host = Host::new("accept-drop");
    host.write("accept", "");
    host.start();
    host.live(None, true, false);
    // The original session is busy. Its saved input already proves receipt.
    for _ in 0..2 {
        let reply = host.refresh("b");
        let outcome = &attempt(&reply)["outcome"];
        assert_eq!(outcome["status"], "delivered", "{reply}");
        assert_eq!(outcome["confirmed"], true);
    }
    assert_eq!(host.calls(), 1);
    assert_eq!(
        host.repo
            .read(&host.repo.repo, "transcript")
            .matches(MARKER)
            .count(),
        1
    );
}

#[test]
fn missed_delivery_waits_until_the_recipient_finishes_then_retries_once() {
    let host = Host::new("miss-drop");
    host.start();
    host.live(None, true, false);
    let later = now() + 10;
    assert_eq!(host.refresh("a")["result"]["deliveries"], json!([]));
    let assert_waiting = || {
        let reply = host.refresh("b");
        assert_eq!(attempt(&reply)["outcome"]["status"], "uncertain", "{reply}");
        assert_eq!(host.calls(), 1);
    };
    assert_waiting();
    host.write("sessions.json", r#"{"ok":true,"sessions":[]}"#);
    assert_waiting();
    host.live(Some(now() - 10), true, false);
    assert_waiting();
    host.live(Some(later), false, false);
    assert_waiting();
    host.live(Some(later), true, true);
    assert_waiting();
    host.live(Some(later), true, false);
    for _ in 0..2 {
        let reply = host.refresh("b");
        assert_eq!(attempt(&reply)["outcome"]["status"], "delivered", "{reply}");
        assert_eq!(host.calls(), 2);
    }
    assert_eq!(
        host.repo
            .read(&host.repo.repo, "transcript")
            .matches(MARKER)
            .count(),
        1
    );
}

#[test]
fn missing_from_an_incomplete_transcript_stays_uncertain() {
    let host = Host::new("incomplete-history");
    host.start();
    host.live(Some(now() + 10), true, false);
    host.write("incomplete", "");
    let reply = host.refresh("b");
    assert_eq!(attempt(&reply)["outcome"]["status"], "uncertain", "{reply}");
    assert_eq!(host.calls(), 1);
}

#[test]
fn interrupted_receiver_keeps_the_claim_and_can_confirm_it_after_restart() {
    let host = Host::new("receiver-killed");
    host.write("crash", "");
    host.write("accept", "");
    assert_ne!(host.receive().code, 0);
    let reply = host.refresh("b");
    assert_eq!(attempt(&reply)["outcome"]["status"], "delivered", "{reply}");
    assert_eq!(host.calls(), 1);
}

#[test]
fn only_one_refresh_can_retry_a_missing_handoff() {
    use std::time::{Duration, Instant};

    let host = Host::new("concurrent-retry");
    host.start();
    host.live(Some(now() + 10), true, false);
    host.write("block", "");
    std::thread::scope(|threads| {
        let retry = threads.spawn(|| host.refresh("b"));
        let deadline = Instant::now() + Duration::from_secs(4);
        while !host.repo.repo.join("handing-off").exists() {
            assert!(Instant::now() < deadline, "retry did not call tell");
            std::thread::sleep(Duration::from_millis(10));
        }
        let concurrent = host.refresh("b");
        host.write("proceed", "");
        assert_eq!(attempt(&concurrent)["outcome"]["status"], "uncertain");
        let settled = retry.join().unwrap();
        assert_eq!(
            attempt(&settled)["outcome"]["status"],
            "delivered",
            "{settled}"
        );
    });
    assert_eq!(host.calls(), 2);
}

#[test]
fn uncertain_queue_waits_and_dropped_interrupt_retries_after_idle() {
    for (steer, queue) in [(false, true), (true, false)] {
        let host = Host::new("native-drop");
        host.native(steer, queue);
        host.live(if steer { None } else { Some(now() - 10) }, true, false);
        let initial = host.start();
        let request: Value =
            serde_json::from_str(&host.repo.read(&host.repo.repo, "native-request.json")).unwrap();
        assert!(
            request["text"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line == MARKER)
        );
        let route = if steer { "steer" } else { "queue" };
        assert_eq!(initial["route"], route);
        let active = host.refresh("b");
        assert_eq!(attempt(&active)["outcome"]["status"], "uncertain");
        assert_eq!(host.calls(), 1);
        if !steer {
            host.write("incomplete", "");
        }
        assert_eq!(
            request["when"],
            if steer {
                json!("interrupt")
            } else {
                json!(["next", "idle"])
            }
        );
        host.live(Some(now() + 10), true, false);
        for _ in 0..2 {
            let reply = host.refresh("b");
            let expected = if steer { "delivered" } else { "uncertain" };
            assert_eq!(attempt(&reply)["outcome"]["status"], expected, "{reply}");
            assert_eq!(host.calls(), if steer { 2 } else { 1 });
        }
    }
}

#[test]
fn busy_queue_only_host_cannot_accept_an_interruption() {
    let host = Host::new("busy-queue-only");
    host.live(None, true, false);
    host.native(false, true);
    let result = host.receive();
    let receipt = attempt(&result.json);
    assert_eq!(receipt["outcome"]["status"], "failed", "{result:?}");
    assert_eq!(receipt["outcome"]["code"], "steer_unsupported");
    host.live(Some(now() + 10), true, false);
    assert_eq!(attempt(&host.refresh("b")), receipt);
    assert!(!host.repo.repo.join("calls").exists());
}

#[test]
fn a_running_session_without_hooks_also_requires_interrupt_support() {
    for queue in [true, false] {
        let host = Host::new("running-without-hooks");
        host.write("sessions.json", r#"{"ok":true,"sessions":[]}"#);
        host.native(false, queue);
        let result = host.receive();
        let receipt = attempt(&result.json);
        assert_eq!(receipt["outcome"]["status"], "failed", "{result:?}");
        assert_eq!(receipt["outcome"]["code"], "steer_unsupported");
        assert!(!host.repo.repo.join("calls").exists());
    }
}
