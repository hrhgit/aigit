//! Existing-center repair through `aigit setup`.

mod common;

use common::Env;

fn step_status<'a>(json: &'a serde_json::Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|step| step["id"].as_str() == Some(id))
        .and_then(|step| step["status"].as_str())
}

#[test]
fn setup_repairs_an_outdated_main_checkout_hook() {
    let env = Env::new("main-hook-refresh");
    let hook = env.repo.repo.join(".git/hooks/post-commit");

    let stale =
        "#!/bin/sh\n# aigit-main-hook\n# stale wrapper from an older installation\nexit 0\n";
    std::fs::write(&hook, stale).unwrap();

    let repaired = env.setup(&[]);
    assert_eq!(repaired.code, 0, "{} {}", repaired.out, repaired.err);
    assert_eq!(repaired.json["changed"], true);
    assert_eq!(step_status(&repaired.json, "init"), Some("done"));
    let repaired_hook = std::fs::read_to_string(&hook).unwrap();
    assert_ne!(repaired_hook, stale);
    assert!(repaired_hook.contains("# aigit-main-hook"));

    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(step_status(&rerun.json, "init"), Some("skip"));
}
