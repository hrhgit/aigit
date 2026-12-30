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
    "agent status") cat status.json ;;
    "agent sessions")
        if [ -f sessions.json ]; then cat sessions.json; else echo '{"ok":true,"sessions":[]}'; fi
        ;;
    "agent turns") echo '{"ok":true,"turns":[]}' ;;
    "agent recent")
        test "$3 $4 $5 $6" = "demo s1 --find [aigit-message:a:1]" || exit 2
        if grep -Fxq -- "$6" transcript; then
            match=found
        elif [ -f incomplete ] || [ "${11}" = queue ]; then
            match=unknown
        elif [ "${11}" = steer ] && [ "${13}" != t1 ]; then
            exit 4
        else
            match=missing
        fi
        printf '{"ok":true,"agent":"demo","session":"s1","marker_match":"%s"}\n' "$match"
        ;;
    "-C "*)
        test "$3 $4 $5 $6 $7 $8 $9" = "agent tell --key aigit-message:a:1 --to s1 --todo" || exit 2
        test "${10}" = --text || exit 2
        printf '%s\n' "${11}" | grep -Fxq '[aigit-message:a:1]' || exit 2
        printf '%s\n' send >> calls
        if [ -f interrupt ]; then
            rm interrupt
            if [ -f accept ]; then printf '%s\n' "${11}" >> transcript; fi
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
        printf '%s\n' "${11}" >> transcript
        echo '{"ok":true,"confirmed":true}'
        ;;
    "agent host")
        cat > native-request.json
        printf '%s\n' send >> calls
        if [ "$3" = steer ]; then
            printf '{"ok":false,"error":"uncertain","turn":"t1"}\n'
        fi
        exit 71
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
            "status.json",
            &json!({"ok":true,"dirs":[{
                "agent":"demo","session":"s1","dir":self.repo.repo,"session_ended":null,
                "idle":idle,"idle_confirmed":confirmed,"held":held
            }]})
            .to_string(),
        );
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
        self.write(
            "sessions.json",
            &json!({"ok":true,"sessions":[{
                "agent":"demo","session":"s1","dir":self.repo.repo,
                "session_steer":steer,"session_queue":queue
            }]})
            .to_string(),
        );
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
    host.write("status.json", r#"{"ok":true,"dirs":[]}"#);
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
fn native_routes_keep_the_queue_uncertain_and_scope_the_steer_lookup_to_its_turn() {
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
        if steer {
            fs::remove_file(host.repo.repo.join("interrupt")).unwrap();
        }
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
        host.write("status.json", r#"{"ok":true,"dirs":[]}"#);
        host.native(false, queue);
        let result = host.receive();
        let receipt = attempt(&result.json);
        assert_eq!(receipt["outcome"]["status"], "failed", "{result:?}");
        assert_eq!(receipt["outcome"]["code"], "steer_unsupported");
        assert!(!host.repo.repo.join("calls").exists());
    }
}
