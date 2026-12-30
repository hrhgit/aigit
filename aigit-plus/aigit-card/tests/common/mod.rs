use aigit_test_kit::{TestRepo, build_bin};
use std::{fs, path::Path};

pub fn card_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-card")
}

pub fn install(repo: &mut TestRepo) {
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.link_bin(&repo.aigit, "aigit");
    repo.link_bin(card_bin(), "aigit-card");
    repo.init_aigit();
    repo.aigit(&repo.repo, &["card", "install"]);
}

/// 每个场景独有一个裸仓库。先从它克隆所有机器，再依次安装，避免克隆到其他机器的现状单。
pub fn machines<const N: usize>(
    prefix: &str,
    case: &str,
    names: [&str; N],
    initial_files: &[(&str, &[u8])],
    install_flags: &[&str],
) -> (TestRepo, [TestRepo; N]) {
    let seed = TestRepo::new(prefix, case, card_bin());
    if initial_files.is_empty() {
        seed.git(&seed.repo, &["commit", "--allow-empty", "-qm", "init"]);
    } else {
        for (rel, bytes) in initial_files {
            let full = seed.repo.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, bytes).unwrap();
        }
        seed.git(&seed.repo, &["add", "."]);
        seed.git(&seed.repo, &["commit", "-qm", "init"]);
    }
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "-q", "--bare", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let mut repos = names.map(|name| TestRepo::from_seed(prefix, name, card_bin(), &remote));
    for bin in ["aigit-multi", "aigit-versions"] {
        let path = build_bin(Path::new(card_bin()), bin, bin);
        for repo in &repos {
            repo.link_bin(&path, bin);
        }
    }
    let mut args = vec!["multi", "install", "origin"];
    args.extend_from_slice(install_flags);
    for (repo, name) in repos.iter_mut().zip(names) {
        repo.config("aigit.machineName", name);
        install(repo);
        repo.aigit(&repo.repo, &args);
        repo.aigit(&repo.repo, &["multi", "stop"]);
    }
    (seed, repos)
}

pub fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}
