//! Version deduplication with `AIGIT_AGENT` (docs/core/names.md):
//! - same tree & base, existing has no agent, new publish carries agent -> record new version;
//! - same tree & base, different agent -> record new version;
//! - both absent, both equal, or new publish omits agent -> deduplicate as before.
mod common;

use common::{Lab, MAIN, landed};

fn trailer(msg: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    let lines: Vec<&str> = msg.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |b| b + 1);
    lines[start..]
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
        .next_back()
}

#[test]
fn publish_with_agent_after_shell_sync_records_new_version_and_lands_with_agent() {
    let lab = Lab::new("dedup-agent-land");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. Agent runs `aigit sync` in its own shell without AIGIT_AGENT.
    lab.set_line(&w1, "f.txt", 2, "from shell");
    let s1 = lab.ok(&w1, &["sync"]);
    let v1 = s1["published"].as_str().unwrap().to_string();
    let c1 = s1["status"]["change"]["id"].as_str().unwrap().to_string();
    assert!(s1["status"]["version"]["who"]["agent"].is_null(), "{s1}");

    // 2. aigit-agent subsequently runs `aigit publish` with AIGIT_AGENT on the
    //    exact same tree and base: must record a new version carrying the agent.
    let p2 = lab.run(&w1, &["publish"], &[("AIGIT_AGENT", "agy/5f3a1111")], None);
    assert_eq!(p2.code, 0, "{} {}", p2.out, p2.err);
    let v2 = p2.json["published"]
        .as_str()
        .expect("publish with AIGIT_AGENT must record a new version instead of deduplicating")
        .to_string();
    assert_ne!(v2, v1);
    assert_eq!(p2.json["status"]["versions"], 2, "{}", p2.out);
    assert_eq!(
        p2.json["status"]["version"]["who"]["agent"], "agy/5f3a1111",
        "{}",
        p2.out
    );
    let v2_msg = lab.git(&repo, &["log", "-1", "--format=%B", &v2]);
    assert_eq!(
        trailer(&v2_msg, "Aigit-Agent").as_deref(),
        Some("agy/5f3a1111"),
        "{v2_msg}"
    );

    // 3. Landing (even without AIGIT_AGENT in the landing command) lands v2 and
    //    copies `Aigit-Agent` onto the landing commit on main.
    let landed_r = lab.ok(&w1, &["land"]);
    assert!(landed(&landed_r), "{landed_r}");
    let main_msg = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    assert_eq!(
        trailer(&main_msg, "Aigit-Agent").as_deref(),
        Some("agy/5f3a1111"),
        "{main_msg}"
    );
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown["landed"][0]["who"]["agent"], "agy/5f3a1111",
        "{shown}"
    );
}

#[test]
fn version_dedup_matrix_for_agent_combinations() {
    let lab = Lab::new("dedup-agent-matrix");
    let w = lab.connect("w");

    // (None -> None): deduplicates.
    lab.set_line(&w, "f.txt", 3, "matrix edit");
    let p1 = lab.quiet(&w, &["publish"]);
    let v1 = p1["published"].as_str().unwrap().to_string();
    let p1_again = lab.quiet(&w, &["publish"]);
    assert!(p1_again["published"].is_null(), "{p1_again}");
    assert_eq!(p1_again["status"]["versions"], 1, "{p1_again}");

    // (None -> Some(a)) via `--path` fast path: records new version.
    let p2 = lab.run(
        &w,
        &["publish", "--path", "f.txt"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "agy/1111aaaa")],
        None,
    );
    assert_eq!(p2.code, 0, "{} {}", p2.out, p2.err);
    let v2 = p2.json["published"]
        .as_str()
        .expect("None -> Some(agent) via --path must record new version")
        .to_string();
    assert_ne!(v2, v1);
    assert_eq!(p2.json["status"]["versions"], 2, "{}", p2.out);
    assert_eq!(
        p2.json["status"]["version"]["who"]["agent"], "agy/1111aaaa",
        "{}",
        p2.out
    );

    // (Some(a) -> Some(a)): deduplicates.
    let p2_same = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "agy/1111aaaa")],
        None,
    );
    assert_eq!(p2_same.code, 0, "{} {}", p2_same.out, p2_same.err);
    assert!(p2_same.json["published"].is_null(), "{}", p2_same.out);
    assert_eq!(p2_same.json["status"]["versions"], 2, "{}", p2_same.out);

    // (Some(a) -> None): deduplicates and preserves existing agent stamp.
    let p2_omit = lab.quiet(&w, &["publish"]);
    assert!(p2_omit["published"].is_null(), "{p2_omit}");
    assert_eq!(p2_omit["status"]["versions"], 2, "{p2_omit}");
    assert_eq!(
        p2_omit["status"]["version"]["who"]["agent"], "agy/1111aaaa",
        "{p2_omit}"
    );
    let s2_omit = lab.quiet(&w, &["sync"]);
    assert!(s2_omit["published"].is_null(), "{s2_omit}");
    assert_eq!(
        s2_omit["status"]["version"]["who"]["agent"], "agy/1111aaaa",
        "{s2_omit}"
    );

    // (Some(a) -> Some(b)): different agent records a new version.
    let p3 = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "claude/2222bbbb")],
        None,
    );
    assert_eq!(p3.code, 0, "{} {}", p3.out, p3.err);
    let v3 = p3.json["published"]
        .as_str()
        .expect("different agent must record a new version")
        .to_string();
    assert_ne!(v3, v2);
    assert_eq!(p3.json["status"]["versions"], 3, "{}", p3.out);
    assert_eq!(
        p3.json["status"]["version"]["who"]["agent"], "claude/2222bbbb",
        "{}",
        p3.out
    );

    // (Some(b) -> Some(b)): deduplicates again.
    let p3_same = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "claude/2222bbbb")],
        None,
    );
    assert_eq!(p3_same.code, 0, "{} {}", p3_same.out, p3_same.err);
    assert!(p3_same.json["published"].is_null(), "{}", p3_same.out);
    assert_eq!(p3_same.json["status"]["versions"], 3, "{}", p3_same.out);
}

#[test]
fn observer_identity_only_stamps_new_versions() {
    let lab = Lab::new("observer-identity");
    let w = lab.connect("w");
    let observe = |agent: &str, extra: &[&str]| {
        let mut args = vec!["publish", "--agent-on-change"];
        args.extend_from_slice(extra);
        lab.run(
            &w,
            &args,
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", agent)],
            None,
        )
    };
    lab.set_line(&w, "f.txt", 3, "written by a person");
    let original = lab.quiet(&w, &["publish"]);
    for args in [&[][..], &["--path", "f.txt"], &["--catch-up"]] {
        let view = observe("agy/one", args);
        assert_eq!(view.code, 0, "{} {}", view.out, view.err);
        assert!(view.json["published"].is_null());
        assert_eq!(
            view.json["status"]["version"]["commit"],
            original["published"]
        );
    }
    assert_eq!(observe("invalid", &[]).json["error"], "bad_name");
    lab.set_line(&w, "f.txt", 3, "actual edit");
    let edit = observe("agy/one", &["--path", "f.txt"]);
    assert_eq!(edit.json["status"]["version"]["who"]["agent"], "agy/one");
    let renamed = observe("codex/two", &["--title", "new title"]);
    assert_eq!(renamed.json["status"]["versions"], 3, "{}", renamed.out);
    assert_eq!(
        renamed.json["status"]["version"]["who"]["agent"],
        "codex/two"
    );
}
