//! `GIT_CONFIG_COUNT` changes what the git program reads and must bypass gix.
mod common;

use common::{How, Repo};

#[test]
fn config_from_environment_is_read_by_git_when_the_library_cannot_see_it() {
    let repo = Repo::new("config-count");
    // This integration-test binary has one test, so the process environment is
    // not changed while another test is reading it.
    unsafe {
        std::env::set_var("GIT_CONFIG_COUNT", "1");
        std::env::set_var("GIT_CONFIG_KEY_0", "aigit.from-environment");
        std::env::set_var("GIT_CONFIG_VALUE_0", "visible");
    }

    let git = repo.open(How::Library);
    assert!(
        !git.has_library(),
        "Git must answer when config comes from env"
    );
    assert_eq!(
        git.config("aigit.from-environment").unwrap().as_deref(),
        Some("visible")
    );
    assert_eq!(git.started(), 1);
}
