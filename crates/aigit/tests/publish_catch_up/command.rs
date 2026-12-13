//! External follow and failure outcomes on release of the final hold.
use super::*;

const FAKE_FOLLOW: &str = r#"#!/bin/sh
here=$(dirname "$0")
input=$(cat)
printf '%s\n' "$input" >> "$here/calls"
mode=$(cat "$here/mode")
old=$(printf '%s' "$input" | sed -n 's/.*"old_main":"\([0-9a-f]*\)".*/\1/p')
new=$(printf '%s' "$input" | sed -n 's/.*"new_main":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
case "$mode" in
corrupt) echo damaged > f.txt; exit 0 ;;
no) echo "refused" >&2; exit 1 ;;
esac
[ -n "$paths" ] || exit 0
git diff --binary "$old" "$new" -- $paths | git apply || exit 1
echo '{"ok":true}'
"#;

pub(super) fn install_follow_cmd(lab: &Lab, dir: &Path, mode: &str) {
    let fake = lab.root.join("fake").join("follow");
    write_exec(&fake, FAKE_FOLLOW);
    fs::write(lab.root.join("fake").join("mode"), mode).unwrap();
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let line = format!("'{}'", fake.display());
    lab.git(dir, &["config", "--worktree", "aigit.followCommand", &line]);
}

#[test]
fn publish_catch_up_invokes_follow_command_on_last_hold_release() {
    let (lab, a, _b, start) = setup_held_peer("pcu-follow-cmd", &["h1", "h2"], "peer-fc");
    install_follow_cmd(&lab, &a, "ok");
    let m1 = lab.main();

    lab.write(&a, "g.txt", "mine-fc\n");
    lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert!(!lab.root.join("fake").join("calls").exists());
    assert_eq!(head(&lab, &a), start);

    lab.write(&a, "g.txt", "mine-fc-2\n");
    let r = lab.quiet(&a, &["publish", "--release-hold", "h2", "--catch-up"]);
    let ver = r["published"].as_str().expect("local version published");
    assert_eq!(head(&lab, &a), m1, "{r}");
    assert_eq!(
        (lab.line(&a, "f.txt", 2), lab.read(&a, "g.txt")),
        ("peer-fc".into(), "mine-fc-2\n".into())
    );
    assert_eq!(lab.git(&a, &["show", &format!("{ver}:g.txt")]), "mine-fc-2");
    assert_eq!(
        fs::read_to_string(lab.root.join("fake").join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn publish_catch_up_preserves_local_version_when_follow_command_fails() {
    for mode in ["no", "corrupt"] {
        let (lab, a, _b, start) = setup_held_peer(&format!("pcu-fc-{mode}"), &["h1"], "peer-fail");
        install_follow_cmd(&lab, &a, mode);
        lab.write(&a, "g.txt", "clean-local\n");
        let pub_r = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
        let v = pub_r["published"]
            .as_str()
            .expect("publish must not be swallowed");
        assert_eq!(head(&lab, &a), start, "{mode}: {pub_r}");
        assert!(
            pub_r["behind"] == true && pub_r["catch_up_error"].is_string(),
            "{mode}: {pub_r}"
        );
        assert_eq!(lab.git(&a, &["show", &format!("{v}:g.txt")]), "clean-local");
        assert_eq!(
            show_line2(&lab, &a, v, "f.txt").as_deref(),
            Some("2"),
            "{mode}"
        );
    }
}
