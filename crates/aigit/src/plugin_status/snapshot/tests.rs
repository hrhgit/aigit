use super::*;
use aigit_plugin_kit::{git::MAIN_REF, snapshot as kit};
use serde_json::json;

#[test]
fn readers_agree_when_each_part_of_the_basis_changes() {
    let root = tempfile::tempdir().unwrap();
    let common = root.path().canonicalize().unwrap();
    let plugin_dir = common.join("aigit/demo");
    let git = Git::new(&common);
    let plugin_git = aigit_plugin_kit::git::Git {
        common_dir: common.clone(),
        data_dir: common.join("aigit"),
        config_error: None,
    };
    let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
    let fingerprint = stamp(&fs::metadata(&executable).unwrap()).unwrap();
    let reference = common.join(MAIN_REF);
    fs::create_dir_all(reference.parent().unwrap()).unwrap();
    let oid = "1".repeat(40);
    fs::write(&reference, &oid).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();
    let input = plugin_dir.join("input");
    fs::write(&input, "1").unwrap();
    let lock = plugin_dir.join("worker.lock");
    let guard = plugin_dir.join("probe.lock");
    let path = plugin_dir.join(kit::FILE);
    let answer = json!({"ok": true, "count": 1});
    let good = json!({
        "format": 2,
        "read_at": platform::now(),
        "basis": {
            "program": [&executable, fingerprint],
            "env": config_env(),
            "refs": {(MAIN_REF): oid},
            "files": {(input.to_str().unwrap()): stamp(&fs::metadata(&input).unwrap()).unwrap()},
            "locks": [{"path": &lock, "probe_guard": &guard}]
        },
        "answer": answer
    });

    let save = |value: &Value| fs::write(&path, value.to_string()).unwrap();
    let check = |case: &str, exe: &Path, answer: Option<&Value>| {
        let cli = read(&git, &plugin_dir, exe);
        let web = kit::read(&plugin_git, &plugin_dir, exe);
        assert_eq!(cli.as_ref(), answer, "CLI: {case}");
        assert_eq!(web.as_ref(), answer, "kit: {case}");
    };
    save(&good);
    check("both lock files absent", &executable, Some(&answer));
    let worker = File::create(&lock).unwrap();
    check("probe guard absent", &executable, None);
    let probe = File::create(&guard).unwrap();
    check("locks idle", &executable, Some(&answer));
    worker.lock().unwrap();
    check("worker lock held", &executable, None);
    worker.unlock().unwrap();
    probe.lock().unwrap();
    check("probe guard held", &executable, None);
    probe.unlock().unwrap();
    check("locks released", &executable, Some(&answer));
    check("different executable", &input, None);
    for (case, pointer, value) in [
        ("program changed", "/basis/program/1/1", json!(0)),
        (
            "environment changed",
            "/basis/env",
            json!({"HOME": "elsewhere"}),
        ),
        ("version unknown", "/format", json!(3)),
        ("expired", "/read_at", json!(platform::now() - 61)),
    ] {
        let mut edited = good.clone();
        *edited.pointer_mut(pointer).unwrap() = value;
        save(&edited);
        check(case, &executable, None);
    }
    fs::write(&path, "{").unwrap();
    check("malformed snapshot", &executable, None);
    save(&good);
    fs::remove_file(&reference).unwrap();
    check("ref removed", &executable, None);
    fs::write(common.join("packed-refs"), format!("{oid} {MAIN_REF}\n")).unwrap();
    check("same ref, packed", &executable, Some(&answer));
    fs::write(&input, "more data").unwrap();
    check("file changed", &executable, None);
}
