//! 只截取临时仓库之间真实传输的 Git 包，不能用解包后的磁盘大小代替。
use super::{Cluster, Machine, fs, json, read, receiver, write_fact};
use serde_json::Value;
use std::time::Instant;

fn messages() -> Value {
    let mut state = json!({"format":1,"clock":0,"messages":{}});
    let mut seed = 7123_u64;
    let mut bytes = 0;
    while bytes < 849_000 {
        let mut body = String::new();
        for _ in 0..40 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            body.push_str(&format!("{seed:016x}"));
        }
        bytes += append(&mut state, &body);
    }
    state
}

fn append(state: &mut Value, body: &str) -> usize {
    let clock = state["clock"].as_u64().unwrap() + 1;
    let from = "a".repeat(32);
    let id = format!("{from}:{clock}");
    let entry = json!({"id":id,"clock":clock,"body":body,"from_machine":from,
        "to_machine":"b".repeat(32),"from_agent":null,"to_agent":null,"to_session":null});
    let bytes = entry.to_string().len() + id.len() + 4;
    state["messages"][id] = entry;
    state["clock"] = json!(clock);
    bytes
}

fn measure(machine: &Machine, direction: &str) -> (usize, u32, u128) {
    let path = machine.inner.root.join(direction);
    fs::write(&path, []).unwrap();
    let key = if direction == "push" {
        "PUSH_CAPTURE"
    } else {
        "GIT_TRACE_PACKFILE"
    };
    let start = Instant::now();
    let result = machine.multi_env(
        &["run", "--once", "--json"],
        &[(key, path.to_str().unwrap())],
    );
    let elapsed = start.elapsed().as_millis();
    assert_eq!(result.code, 0, "{result:?}");
    let wire = fs::read(path).unwrap();
    let start = wire
        .windows(4)
        .position(|w| w == b"PACK")
        .expect("Git pack");
    let pack = &wire[start..];
    let objects = u32::from_be_bytes(pack[8..12].try_into().unwrap());
    assert!(objects > 0);
    (pack.len(), objects, elapsed)
}

// 单子里另有约 33 KB 版本信息。只列 head，避免引入版本提交的额外推拉。
fn offer_versions(m: &Machine) -> Value {
    let mut changes = json!({});
    let mut seed = 503_u128;
    for _ in 0..384 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        changes[format!("{seed:032x}")] = json!({"head": format!("{:040x}", seed.reverse_bits())});
    }
    assert!((33_000..35_000).contains(&changes.to_string().len()));
    let program = m.inner.bin_dir.join("aigit-bulk");
    let reply =
        json!({"protocol":1,"ok":true,"op":"offer","result":{"changes":changes,"landed":{}}});
    fs::write(program.with_extension("json"), reply.to_string()).unwrap();
    m.inner.write_exec(program, r#"#!/bin/sh
case "$(cat)" in
  *'"op":"offer"'*) cat "$0.json" ;;
  *'"op":"receive"'*) echo '{"protocol":1,"ok":true,"op":"receive","result":{"applied_updates":[],"published":[],"closed":[],"waiting":0,"peer_errors":[]}}' ;;
esac
"#);
    m.config("aigit-multi.drafts", "v1:bulk");
    changes
}

#[test]
fn short_message_transfers_only_changes_in_both_directions() {
    let c = Cluster::new("small-pack", &["sender", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    b.config("aigit-multi.drafts", "off");
    b.run_once_ok();
    a.run_once_ok();
    let changes = offer_versions(a);
    a.config("aigit-multi.fact.message", "v1:publish");
    b.config("aigit-multi.fact.message", "v1:receive");
    receiver(b, "message", 1);
    let mut state = messages();
    let initial = serde_json::to_vec(&state).unwrap();
    assert!((849_000..851_000).contains(&initial.len()));
    write_fact(a, "message", &initial);
    a.inner.write_exec(
        a.inner.bin_dir.join("measure-push"),
        "#!/bin/sh\ntee \"$PUSH_CAPTURE\" | git receive-pack \"$@\"\n",
    );
    a.config("remote.origin.receivepack", "measure-push");
    let initial_push = measure(a, "push");
    let initial_fetch = measure(b, "fetch");
    eprintln!("initial push {initial_push:?}, fetch {initial_fetch:?}");
    let sender = a.machine_id();
    assert_eq!(c.remote_manifest_json(&sender)["changes"], changes);
    let sheet_ref = format!("refs/aigit/machines/{sender}");
    let version_parts = a
        .inner
        .git(&c.remote, &["show", &format!("{sheet_ref}:manifest.json")]);
    let parts = serde_json::from_str::<Value>(&version_parts).unwrap()["versions"].clone();
    assert!(parts.as_array().unwrap().len() > 1);
    let mut runs = vec![];
    for _ in 0..5 {
        append(&mut state, "ok");
        let bytes = serde_json::to_vec(&state).unwrap();
        let oid = write_fact(a, "message", &bytes);
        let push = measure(a, "push");
        let fetch = measure(b, "fetch");
        assert_eq!(read(b, "message")["sources"][&sender], oid);
        assert_eq!(
            b.inner
                .git(b.repo(), &["cat-file", "blob", &oid])
                .as_bytes(),
            bytes
        );
        runs.push((push, fetch));
    }
    eprintln!(
        "{} bytes, (push, fetch) as (bytes, objects, ms) {runs:?}",
        initial.len()
    );
    assert_eq!(c.remote_manifest_json(&sender)["changes"], changes);
    let header = a
        .inner
        .git(&c.remote, &["show", &format!("{sheet_ref}:manifest.json")]);
    assert_eq!(
        serde_json::from_str::<Value>(&header).unwrap()["versions"],
        parts
    );
    a.inner
        .git(&c.remote, &["fsck", "--strict", "--no-dangling"]);
    for (push, fetch) in runs {
        assert!(push.1 <= 6 && fetch.1 <= 6, "{push:?} {fetch:?}");
        assert!(push.0 <= 20_000 && fetch.0 <= 20_000, "{push:?} {fetch:?}");
    }
}

#[test]
fn format_one_cannot_be_overwritten_or_delivered() {
    let c = Cluster::new("old-facts", &["sender", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    let sender = a.machine_id();
    a.config("aigit-multi.fact.custom", "v1:publish");
    b.config("aigit-multi.fact.custom", "v1:receive");
    receiver(b, "custom", 1);
    let valid = write_fact(a, "custom", b"valid");
    a.run_once_ok();
    b.run_once_ok();
    let accepted = format!("refs/aigit/remote/origin/machines/{sender}");
    let prior = b.local_refs(&accepted);
    let mut old = c.remote_manifest_json(&sender);
    old["format"] = json!(1);
    old.as_object_mut().unwrap().remove("fact_parts");
    old.as_object_mut().unwrap().remove("versions");
    old["facts"] = json!({});
    old["seq"] = json!(old["seq"].as_i64().unwrap() + 10);
    let oid = c.set_remote_manifest_json(a, &sender, &old);
    let before = c.remote_refs();
    assert_eq!(a.run_once().json["error"], "format");
    assert_eq!(before, c.remote_refs());
    b.run_once_ok();
    assert_eq!(b.local_refs(&accepted), prior);
    assert_eq!(read(b, "custom")["sources"][&sender], valid);
    assert!(crate::common::has_alarm(&b.status_json(), "format"));
    assert_eq!(
        c.remote_refs()[&format!("refs/aigit/machines/{sender}")],
        oid
    );
}

#[test]
fn skipped_rounds_reconnect_repeated_parts_and_deletion() {
    let c = Cluster::new("retry-facts", &["sender", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    let sender = a.machine_id();
    a.config("aigit-multi.fact.custom", "v1:publish");
    b.config("aigit-multi.fact.custom", "v1:receive");
    receiver(b, "custom", 1);
    let mut data = serde_json::to_vec(&messages()).unwrap();
    data.extend_from_slice(b"%00%0A%0D%25\0\n\r");
    data.extend(vec![0xff; 50_000]);
    let first = write_fact(a, "custom", &data);
    a.run_once_ok();
    b.run_once_ok();
    let reference = format!("refs/aigit/machines/{sender}");
    let before = c.remote_refs()[&reference].clone();
    a.run_once_ok();
    assert_eq!(c.remote_refs()[&reference], before);
    data.splice(425_000..425_000, [0, 1, 2]);
    write_fact(a, "custom", &data);
    a.run_once_ok();
    data[425_001] = 5;
    let last = write_fact(a, "custom", &data);
    let interrupted = |m: &Machine, point: &str| {
        m.multi_env(
            &["run", "--once", "--json"],
            &[("AIGIT_TEST_ERRORPOINT", point)],
        )
    };
    assert_ne!(interrupted(a, "push=lost_reply").code, 0);
    let head = c.remote_refs()[&reference].clone();
    a.run_once_ok();
    assert_eq!(c.remote_refs()[&reference], head);
    assert_ne!(interrupted(b, "fetch=offline").code, 0);
    assert_eq!(read(b, "custom")["sources"][&sender], first);
    a.inner
        .git(&c.remote, &["fsck", "--strict", "--no-dangling"]);
    let fetch = measure(b, "fetch");
    eprintln!("catch-up {fetch:?}");
    assert!(fetch.0 <= 20_000, "{fetch:?}");
    assert_eq!(read(b, "custom")["sources"][&sender], last);
    assert_eq!(
        b.inner.git(b.repo(), &["cat-file", "-s", &last]),
        data.len().to_string()
    );
    assert_eq!(
        b.inner
            .git(b.repo(), &["rev-list", "--min-parents=1", "--count", &head]),
        "1"
    );
    b.inner.git(b.repo(), &["gc", "--prune=now"]);
    let machines = b.multi(&["machines", "--json"]);
    assert_eq!(machines.code, 0, "{machines:?}");
    assert_eq!(
        b.inner.git(b.repo(), &["cat-file", "-s", &last]),
        data.len().to_string()
    );
    a.inner
        .git(a.repo(), &["update-ref", "-d", "refs/aigit/facts/custom"]);
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(read(b, "custom")["sources"], json!({}));
    let new = c.remote_refs()[&reference].clone();
    assert_eq!(a.inner.git(&c.remote, &["rev-list", "--count", &new]), "1");
}
