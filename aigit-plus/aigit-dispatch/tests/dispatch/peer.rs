use crate::dispatch_bin;
use aigit_test_kit::{TestRepo, build_bin};
use std::path::Path;

pub fn peer(source: &TestRepo) -> TestRepo {
    let remote = source.root.join("move.git");
    let remote = remote.to_str().unwrap();
    source.git(
        &source.repo,
        &["init", "-q", "--bare", "-b", "main", remote],
    );
    source.git(&source.repo, &["push", "-q", remote, "main"]);
    source.git(&source.repo, &["remote", "add", "origin", remote]);
    let mut target = TestRepo::from_seed("dispatch", "peer", dispatch_bin(), &source.repo);
    target.set_env("AIGIT_NO_RUNNER", "1");
    target.git(&target.repo, &["remote", "set-url", "origin", remote]);
    target.link_bin(&target.aigit, "aigit");
    target.link_bin(
        build_bin(Path::new(dispatch_bin()), "aigit-card", "aigit-card"),
        "aigit-card",
    );
    for (repo, name) in [(source, "source"), (&target, "target")] {
        repo.config("aigit.machineName", name);
        for bin in ["aigit-multi", "aigit-versions"] {
            repo.link_bin(build_bin(Path::new(dispatch_bin()), bin, bin), bin);
        }
        repo.init_aigit();
        repo.aigit(&repo.repo, &["card", "install"]);
        repo.aigit(&repo.repo, &["multi", "install", "origin"]);
        repo.aigit(&repo.repo, &["multi", "stop"]);
    }
    sync(&target);
    sync(source);
    target
}

pub fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}
