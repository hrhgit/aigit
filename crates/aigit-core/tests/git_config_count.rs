//! Only transport settings leave local repository discovery and reads unchanged.
mod common;

use aigit_core::Git;
use common::{How, MAIN, Repo, library_is_off};
use std::process::Command;

#[test]
fn config_from_environment() {
    const CHILD: &str = "AIGIT_CHECK_CONFIG_COUNT";
    if let Ok(case) = std::env::var(CHILD) {
        check(&case);
        return;
    }

    let root = Repo::new("config-child");
    for case in [
        "remote",
        "zero",
        "disabled",
        "mixed",
        "invalid",
        "missing",
        "bad_key",
        "parameters",
    ] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .env(CHILD, case)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.root.join("gitconfig"))
            .env_remove("GIT_CONFIG")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env("GIT_CONFIG_COUNT", "4")
            .env("GIT_CONFIG_KEY_0", "credential.https://Example.test.Helper")
            .env("GIT_CONFIG_VALUE_0", "")
            .env(
                "GIT_CONFIG_KEY_1",
                "HTTP.https://Other.test.followRedirects",
            )
            .env("GIT_CONFIG_VALUE_1", "false")
            .env("GIT_CONFIG_KEY_2", "credential.https://Example.test.helper")
            .env("GIT_CONFIG_VALUE_2", "!dummy \"hello\"\\end\nsecond")
            .env(
                "GIT_CONFIG_KEY_3",
                "credential.https://Example.test.useHttpPath",
            )
            .env("GIT_CONFIG_VALUE_3", "yes");
        match case {
            "zero" => child.env("GIT_CONFIG_COUNT", "0"),
            "disabled" => child.env("AIGIT_NO_LIB", "1"),
            "mixed" => child
                .env("GIT_CONFIG_KEY_3", "aigit.from-environment")
                .env("GIT_CONFIG_VALUE_3", "visible"),
            "invalid" => child.env("GIT_CONFIG_COUNT", "bad"),
            "missing" => child.env_remove("GIT_CONFIG_VALUE_3"),
            "bad_key" => child.env("GIT_CONFIG_KEY_3", "http.https://Example.test.bad_key"),
            "parameters" => child.env("GIT_CONFIG_PARAMETERS", "'aigit.from-environment=visible'"),
            _ => &mut child,
        };
        let out = child.output().unwrap();
        assert!(out.status.success(), "{case}: {out:?}");
    }
}

fn check(case: &str) {
    let repo = Repo::new("config-count");
    let commit = repo.commit("base");
    let helper = "credential.https://Example.test.helper";
    repo.git(&["config", helper, "previous"]);
    let git = repo.open(How::Library);
    let local_unchanged = matches!(case, "remote" | "zero" | "disabled");
    assert_eq!(aigit_core::git::local_config_unchanged(), local_unchanged);
    let enabled = local_unchanged && !library_is_off();
    assert_eq!(git.has_library(), enabled);
    assert_eq!(Git::around(&repo.dir()).locate().is_some(), enabled);
    match case {
        "invalid" | "missing" | "bad_key" => assert!(git.config("core.bare").is_err()),
        "mixed" | "parameters" => {
            assert_eq!(
                git.config("aigit.from-environment").unwrap().as_deref(),
                Some("visible")
            );
            assert_eq!(git.started(), 1);
        }
        _ => {
            let external = repo.open(How::Program);
            assert_eq!(git.ref_commit(MAIN).unwrap(), Some(commit));
            for key in [
                "core.bare",
                helper,
                "http.https://Other.test.followRedirects",
                "credential.https://Example.test.useHttpPath",
            ] {
                assert_eq!(git.config(key).unwrap(), external.config(key).unwrap());
                assert_eq!(
                    git.config_all(key).unwrap(),
                    external.config_all(key).unwrap()
                );
                assert_eq!(
                    git.config_bool(key, false),
                    external.config_bool(key, false)
                );
            }
            assert_eq!(git.started() == 0, enabled);
        }
    }
}
