//! 验收 19：在原来的等待连接上订阅 Git 增量，断线后回到普通轮询。
#[cfg(unix)]
#[path = "notify_link.rs"]
mod link;
use crate::common::{Cluster, wait_for_ok};
use std::time::Instant;

#[test]
fn idle_receiver_wakes_before_its_next_poll_then_reverts_to_polling() {
    let c = Cluster::new("wait", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    b.config("aigit-multi.pollInterval", "180");
    b.config("aigit-multi.notify", "true");
    b.start_sync();
    wait_for_ok("receiver acknowledges v2 subscription", || {
        let status = b.status_json();
        if status["notification"] == "listening" && status["current_round"].is_null() {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    let wa = a.connect("work");
    a.write(&wa, "new.txt", "first\n");
    let id = a.publish_id(&wa);
    let start = Instant::now();
    a.run_once_ok();
    wait_for_ok(
        "notice wakes a machine with a long polling interval",
        || {
            if b.open_changes().iter().any(|v| v["id"] == id) {
                Ok(())
            } else {
                Err(b.status_json().to_string())
            }
        },
    );
    eprintln!("first delivery including sender: {:?}", start.elapsed());
    b.config("aigit-multi.pollInterval", "1");
    b.config("aigit-multi.waitCommand", "exit 3");
    wait_for_ok("failed notification stream falls back to polling", || {
        let status = b.status_json();
        if status["notification"] == "unavailable" {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    a.land(&wa);
    let target = a.main_commit();
    a.run_once_ok();
    wait_for_ok("polling discovers new main", || {
        if b.main_commit() == target {
            Ok(())
        } else {
            Err(b.status_json().to_string())
        }
    });
    b.stop_sync();
    c.stop_and_assert_clean();
}

#[test]
fn direct_source_wakes_a_receiver_while_the_primary_is_offline() {
    let c = Cluster::new("direct-wait", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    for m in [a, b] {
        m.install_origin();
        m.set_remote_url(c.root.join("missing-origin").to_str().unwrap());
    }
    b.inner.git(
        b.repo(),
        &["remote", "add", "lan", a.repo().to_str().unwrap()],
    );
    b.config("aigit-multi.also", "lan");
    b.config("aigit-multi.notify", "true");
    b.config("aigit-multi.pollInterval", "180");
    b.start_sync();
    wait_for_ok("direct connection while primary is offline", || {
        let status = b.status_json();
        if status["last_round"]["error_code"] == "offline"
            && status["sources"]["lan"]["error_code"].is_null()
            && status["notification"] == "unavailable"
        {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    let wa = a.connect("work");
    a.write(&wa, "direct.txt", "without primary\n");
    let id = a.publish_id(&wa);
    let start = Instant::now();
    assert_ne!(a.run_once().code, 0);
    wait_for_ok("notice arrives from a pull-only source", || {
        if b.open_changes().iter().any(|v| v["id"] == id) {
            Ok(())
        } else {
            Err(b.status_json().to_string())
        }
    });
    eprintln!("direct delivery including sender: {:?}", start.elapsed());
    c.stop_and_assert_clean();
}

#[test]
fn a_disconnected_stream_reconnects_on_an_ordinary_poll() {
    let c = Cluster::new("reconnect-wait", &["a"]);
    let a = &c.machines[0];
    a.install_origin();
    a.config("aigit-multi.waitCommand",r#"test -e ready && exec aigit-multi wait --connected "$(git remote get-url "$AIGIT_MULTI_REMOTE")""#);
    a.start_sync();
    wait_for_ok("notification unavailable before marker", || {
        let status = a.status_json();
        if status["notification"] == "unavailable" {
            Ok(())
        } else {
            Err(status.to_string())
        }
    });
    std::fs::write(a.repo().join(".git/ready"), "").unwrap();
    wait_for_ok(
        "connection re-established without changing configuration",
        || {
            let status = a.status_json();
            if status["notification"] == "listening" {
                Ok(())
            } else {
                Err(status.to_string())
            }
        },
    );
    c.stop_and_assert_clean();
}
