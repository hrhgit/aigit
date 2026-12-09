//! `aigit <name> …` runs the plugin `aigit-<name>`; the global `--json`
//! goes to it wherever it is written.
mod common;

use common::Lab;

// 146. `aigit --json <插件> …` 和 `aigit <插件> --json …`：插件收到的参数一样；
// 两处都写了只给一个。
#[test]
fn json_before_the_plugin_name_is_handed_to_it() {
    let lab = Lab::new("external-json");
    lab.plugin("args", "printf '%s|' \"$@\"; echo");
    let before = lab.text(&lab.repo(), &["--json", "args", "status", "x"]);
    let after = lab.text(&lab.repo(), &["args", "--json", "status", "x"]);
    assert_eq!(before.trim(), "--json|status|x|");
    assert_eq!(before, after);
    let both = lab.text(&lab.repo(), &["--json", "args", "--json", "status"]);
    assert_eq!(both.trim(), "--json|status|");
    let none = lab.text(&lab.repo(), &["args", "status"]);
    assert_eq!(none.trim(), "status|");
    // `--json` after `--` is a literal argument to the plugin, not a global flag.
    let after_dd = lab.text(&lab.repo(), &["--json", "args", "status", "--", "--json"]);
    assert_eq!(after_dd.trim(), "--json|status|--|--json|");
}

#[test]
fn external_with_dash_c_clears_git_location_vars_while_plain_preserves_them() {
    let mut lab = Lab::new("external-dash-c-env");
    lab.plugin(
        "showenv",
        "printf 'git_dir=%s prefix=%s obj=%s aigit_dir=%s\\n' \"${GIT_DIR:-}\" \"${GIT_PREFIX:-}\" \"${GIT_OBJECT_DIRECTORY:-}\" \"${AIGIT_DIR:-}\"",
    );
    let other = lab.root.join("outside");
    std::fs::create_dir_all(&other).unwrap();

    lab.env.push(("GIT_DIR".into(), "/poison/git".into()));
    lab.env.push(("GIT_PREFIX".into(), "sub/".into()));
    lab.env
        .push(("GIT_OBJECT_DIRECTORY".into(), "/poison/obj".into()));
    lab.env.push(("AIGIT_DIR".into(), "/poison/aigit".into()));

    // Without `-C`, user's git env vars are preserved (only `AIGIT_DIR` is stripped).
    let plain = lab.text(&lab.repo(), &["showenv"]);
    assert_eq!(
        plain.trim(),
        "git_dir=/poison/git prefix=sub/ obj=/poison/obj aigit_dir="
    );

    // With explicit `-C <repo>`, all 7 git location vars and `AIGIT_DIR` are cleared.
    let repo_str = lab.repo().to_string_lossy().into_owned();
    let switched = lab.text(&other, &["-C", &repo_str, "showenv"]);
    assert_eq!(switched.trim(), "git_dir= prefix= obj= aigit_dir=");
}
