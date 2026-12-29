//! 两个中心走真实同步，测试程序模拟停下插件对提交尾注的响应。

use crate::common::{Cluster, Machine, has_alarm};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const BASE: &str = "base line 1\nbase line 2\n";
const BROKEN: &str = "broken line 1\nbase line 2\n";
const FIXED: &str = "fixed line 1\nbase line 2\n";

fn install_hook(machine: &Machine, name: &str, script: &str) -> PathBuf {
    let program = machine.inner.bin_dir.join(format!("aigit-{name}"));
    machine.inner.write_exec(&program, script);
    machine.config(&format!("aigit-multi.beforeAdvance.{name}"), "v1");
    program
}

fn land_with_message(machine: &Machine, dir: &Path, message: &str) -> String {
    let out = machine.inner.aigit_raw(
        dir,
        &["land", "--no-wait", "-m", message],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    machine.sync_workdir(dir);
    machine.main_commit()
}

fn file_in_main(machine: &Machine, file: &str) -> String {
    machine.inner.git(
        machine.repo(),
        &["show", &format!("refs/aigit/main:{file}")],
    )
}

#[test]
fn before_fast_forward_the_author_can_keep_the_parked_content() {
    check_parked_author(false);
}

#[test]
fn after_reconnecting_the_merge_calls_the_hook_before_updating_local_main() {
    check_parked_author(true);
}

#[test]
fn after_reconnecting_the_hook_holds_the_author_before_an_automatic_yield() {
    let cluster = Cluster::new("before-advance-yield", &["alpha", "beta"]);
    let (alpha, beta) = (&cluster.machines[0], &cluster.machines[1]);
    alpha.install_origin();
    beta.install_origin();
    let author = beta.connect("author");
    beta.write(&author, "shared.txt", BROKEN);
    beta.land(&author);
    let bad = beta.main_commit();
    beta.run_once_ok();
    alpha.run_once_ok();
    assert_eq!(alpha.main_commit(), bad);

    // 乙还没收到甲的停下决定，在同一个文件上先落了修复。
    beta.write(&author, "shared.txt", FIXED);
    beta.land(&author);
    let offline_fix = beta.main_commit();
    let tester = alpha.connect("tester");
    alpha.write(&tester, "shared.txt", BASE);
    let parked = land_with_message(
        alpha,
        &tester,
        &format!("park from alpha\n\nAigit-Park: cross-machine\nAigit-Parked: {bad}"),
    );
    alpha.run_once_ok();

    let hook = install_author_hook(beta, &author);
    let round = beta.run_once_ok();
    assert_eq!(round["yielded"], true, "{round}");
    beta.run_queue();
    assert_ne!(beta.main_commit(), offline_fix);
    assert_eq!(file_in_main(beta, "shared.txt"), BROKEN.trim_end());
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        FIXED
    );
    let input: Value =
        serde_json::from_slice(&fs::read(hook.with_extension("input")).unwrap()).unwrap();
    assert_eq!(input, json!({"version":1,"from":offline_fix,"to":parked}));
    assert_eq!(
        fs::read_to_string(hook.with_extension("main"))
            .unwrap()
            .trim(),
        offline_fix
    );

    assert_eq!(beta.run_once_ok()["advanced_main"], true);
    assert_eq!(file_in_main(beta, "shared.txt"), BASE.trim_end());
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        FIXED
    );
}

fn check_parked_author(offline: bool) {
    let cluster = Cluster::new("before-advance", &["alpha", "beta"]);
    let (alpha, beta) = (&cluster.machines[0], &cluster.machines[1]);
    alpha.install_origin();
    beta.install_origin();
    let author = beta.connect("author");
    beta.write(&author, "shared.txt", BROKEN);
    beta.land(&author);
    let bad = beta.main_commit();
    beta.run_once_ok();
    alpha.run_once_ok();
    assert_eq!(alpha.main_commit(), bad);
    let tester = alpha.connect("tester");

    if offline {
        let unavailable = cluster.root.join("offline.git");
        beta.set_remote_url(unavailable.to_str().unwrap());
        assert_ne!(beta.run_once().code, 0);
        let other = beta.connect("offline-work");
        beta.write(&other, "offline.txt", "local progress\n");
        beta.land(&other);
    }
    let from = beta.main_commit();
    let observer = beta.connect("observer");
    assert_eq!(
        fs::read_to_string(observer.join("shared.txt")).unwrap(),
        BROKEN
    );

    alpha.write(&tester, "shared.txt", BASE);
    let parked = land_with_message(
        alpha,
        &tester,
        &format!("park from alpha\n\nAigit-Park: cross-machine\nAigit-Parked: {bad}"),
    );
    alpha.write(&tester, "checked.txt", "testing machine continued\n");
    alpha.land(&tester);
    let shared = alpha.main_commit();
    assert_ne!(parked, shared);
    alpha.run_once_ok();
    assert_eq!(beta.main_commit(), from);
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        BROKEN
    );

    let hook = install_author_hook(beta, &author);
    if offline {
        beta.set_remote_url(cluster.remote.to_str().unwrap());
    }
    let brought_in = beta.run_once_ok();
    assert_eq!(brought_in["advanced_main"], true, "{brought_in}");
    assert_eq!(brought_in["merged_main"], offline, "{brought_in}");
    let to = beta.main_commit();
    let input: Value =
        serde_json::from_slice(&fs::read(hook.with_extension("input")).unwrap()).unwrap();
    assert_eq!(input, json!({"version":1,"from":from,"to":to}));
    assert_eq!(
        fs::read_to_string(hook.with_extension("main"))
            .unwrap()
            .trim(),
        from
    );
    let hold: Value =
        serde_json::from_slice(&fs::read(hook.with_extension("hold")).unwrap()).unwrap();
    assert_eq!(hold["holds"][0]["key"], "park-cross-machine", "{hold}");
    assert_eq!(file_in_main(beta, "shared.txt"), BASE.trim_end());
    beta.sync_workdir(&observer);
    assert_eq!(
        fs::read_to_string(observer.join("shared.txt")).unwrap(),
        BASE
    );
    beta.publish(&author);
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        BROKEN
    );

    beta.write(&author, "shared.txt", FIXED);
    let published = beta.publish(&author);
    let version = published["published"]
        .as_str()
        .expect("recorded author version");
    assert_eq!(beta.main_commit(), to);
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        FIXED
    );

    // 测试夹具从作者记下的版本造放回落地，走与普通落地相同的多机同步路径。
    let repaired = beta
        .inner
        .git(beta.repo(), &["show", &format!("{version}:shared.txt")]);
    let restore = beta.connect("restore");
    beta.write(&restore, "shared.txt", &format!("{repaired}\n"));
    let restored = land_with_message(
        beta,
        &restore,
        "restore from beta\n\nAigit-Unpark: cross-machine",
    );
    let released = beta.inner.aigit_raw(
        &author,
        &["hold", "--release", "park-cross-machine"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(released.code, 0, "{released:?}");
    beta.run_once_ok();
    alpha.run_once_ok();
    assert_eq!(alpha.main_commit(), restored);
    assert_eq!(file_in_main(alpha, "shared.txt"), FIXED.trim_end());
    if offline {
        assert_eq!(file_in_main(alpha, "offline.txt"), "local progress");
    }
    beta.sync_workdir(&author);
    assert_eq!(
        fs::read_to_string(author.join("shared.txt")).unwrap(),
        FIXED
    );
}

fn install_author_hook(beta: &Machine, author: &Path) -> PathBuf {
    let hook = install_hook(
        beta,
        "protect-author",
        &format!(
            r#"#!/bin/sh
set -eu
test "$1" = before-advance
test "$2" = --json
cat > "$0.input"
to=$(sed -n 's/.*"to":"\([0-9a-f]*\)".*/\1/p' "$0.input")
from=$(git rev-parse refs/aigit/main)
printf '%s\n' "$from" > "$0.main"
for commit in $(git rev-list "$from..$to"); do
    test "$(git show -s --format='%(trailers:key=Aigit-Park,valueonly)' "$commit")" = cross-machine || continue
    target=$(git show -s --format='%(trailers:key=Aigit-Parked,valueonly)' "$commit")
    machine=$(git show -s --format='%(trailers:key=Aigit-Machine,valueonly)' "$target")
    test "${{machine%% *}}" = '{beta_id}'
    "$AIGIT_EXE" -C "$(cat "$0.dir")" hold park-cross-machine --for 900 --json > "$0.hold"
done
printf '%s\n' '{{"ok":true}}'
"#,
            beta_id = beta.machine_id()
        ),
    );
    fs::write(hook.with_extension("dir"), author.to_str().unwrap()).unwrap();
    hook
}

#[test]
fn before_advance_retries_and_warns_when_it_advances_without_a_reply() {
    let cluster = Cluster::new("before-advance-retry", &["alpha", "beta"]);
    let (alpha, beta) = (&cluster.machines[0], &cluster.machines[1]);
    alpha.install_origin();
    beta.install_origin();
    let before = beta.main_commit();
    let work = alpha.connect("work");
    alpha.write(&work, "new.txt", "new\n");
    alpha.land(&work);
    let target = alpha.main_commit();
    alpha.run_once_ok();

    let failing = install_hook(beta, "no-reply", "#!/bin/sh\ncat > \"$0.input\"\n");
    let ack = "#!/bin/sh\ncat > \"$0.input\"\nprintf '%s\\n' '{\"ok\":true}'\n";
    let healthy = install_hook(beta, "observer", ack);
    for _ in 0..2 {
        assert_eq!(beta.run_once_ok()["advanced_main"], false);
        assert_eq!(beta.main_commit(), before);
        assert!(!has_alarm(&beta.status_json(), "before_advance"));
    }
    assert_eq!(beta.run_once_ok()["advanced_main"], true);
    assert_eq!(beta.main_commit(), target);
    assert!(has_alarm(&beta.status_json(), "before_advance"));
    assert_eq!(
        fs::read(failing.with_extension("input")).unwrap(),
        fs::read(healthy.with_extension("input")).unwrap()
    );
    beta.run_once_ok();
    assert!(has_alarm(&beta.status_json(), "before_advance"));

    alpha.write(&work, "new.txt", "next\n");
    alpha.land(&work);
    alpha.run_once_ok();
    assert_eq!(beta.run_once_ok()["advanced_main"], false);
    assert_eq!(beta.main_commit(), target);
    beta.inner.write_exec(&failing, ack);
    assert_eq!(beta.run_once_ok()["advanced_main"], true);
    assert_eq!(beta.main_commit(), alpha.main_commit());
    assert!(!has_alarm(&beta.status_json(), "before_advance"));
}

#[test]
fn only_active_requirements_for_the_receiving_machine_block_advancement() {
    let cluster = Cluster::new("required-range", &["alpha", "beta"]);
    let (alpha, beta) = (&cluster.machines[0], &cluster.machines[1]);
    alpha.install_origin();
    beta.install_origin();
    let work = alpha.connect("work");
    alpha.write(&work, "file.txt", "first\n");
    let other = land_with_message(
        alpha,
        &work,
        &format!(
            "require local hook\n\nAigit-Before-Advance: sample {} first",
            alpha.machine_id()
        ),
    );
    alpha.run_once_ok();
    beta.run_once_ok();
    assert_eq!(beta.main_commit(), other);
    alpha.write(&work, "file.txt", "second\n");
    land_with_message(
        alpha,
        &work,
        &format!(
            "require receiver\n\nAigit-Before-Advance: sample {} second",
            beta.machine_id()
        ),
    );
    alpha.run_once_ok();
    assert_eq!(beta.run_once_ok()["advanced_main"], false);
    assert_eq!(beta.main_commit(), other);
    assert!(has_alarm(&beta.status_json(), "before_advance"));
    alpha.write(&work, "file.txt", "settled\n");
    let done = land_with_message(
        alpha,
        &work,
        "settled\n\nAigit-Before-Advance-Done: sample second",
    );
    alpha.run_once_ok();
    assert_eq!(beta.run_once_ok()["advanced_main"], true);
    assert_eq!(beta.main_commit(), done);
    assert!(!has_alarm(&beta.status_json(), "before_advance"));
}
