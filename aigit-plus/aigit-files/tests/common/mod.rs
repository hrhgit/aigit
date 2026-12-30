use aigit_test_kit::TestRepo;
use serde_json::Value;
use std::path::Path;

pub fn files_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-files")
}

pub fn repo(name: &str) -> TestRepo {
    let mut repo = TestRepo::new("aigit-files", name, files_bin());
    repo.link_bin(files_bin(), "aigit-files");
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "initial"]);
    repo
}

pub fn list(repo: &TestRepo, dir: &Path) -> Value {
    let out = repo.aigit_plain(
        &repo.repo,
        &["-C", dir.to_str().unwrap(), "files", "--json"],
        &[],
        None,
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    out.json
}

pub fn find<'a>(rows: &'a Value, path: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == path)
        .unwrap_or_else(|| panic!("{path:?} missing from {rows}"))
}
