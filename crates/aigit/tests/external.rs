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

#[test]
fn help_lists_installed_external_commands_sorted_deduped_and_omits_when_none() {
    let lab = Lab::new("external-help");
    let repo = lab.repo();

    // 1. No `aigit-*` on PATH or pluginPath -> no external commands section.
    for args in [&["--help"][..], &["help"][..], &["-h"][..]] {
        let out = lab.text(&repo, args);
        assert!(
            !out.contains("外部命令"),
            "{args:?} should omit external section when none found:\n{out}"
        );
        assert!(
            !out.contains("用 aigit <名字> --help 看各自的说明"),
            "{args:?}:\n{out}"
        );
    }

    // 2. Add executable `aigit-foo` and `aigit-bar` on PATH (with sentinel to ensure never executed).
    let marker = lab.root.join("must-not-run");
    let body = format!("echo ran > '{}'\n", marker.display());
    lab.plugin("foo", &body);
    lab.plugin("bar", &body);

    // Also add an extra `aigit.pluginPath` directory containing `aigit-alpha` and a duplicate `aigit-foo`.
    let extra = lab.root.join("extra-plugins");
    std::fs::create_dir_all(&extra).unwrap();
    for name in ["aigit-alpha", "aigit-foo"] {
        let p = extra.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    lab.git(
        &repo,
        &[
            "config",
            "--add",
            "aigit.pluginPath",
            extra.to_str().unwrap(),
        ],
    );

    for args in [&["--help"][..], &["help"][..]] {
        let out = lab.text(&repo, args);
        let section_pos = out
            .find("外部命令")
            .unwrap_or_else(|| panic!("{args:?} missing 外部命令 section:\n{out}"));
        let section = &out[section_pos..];
        let pos_alpha = section.find("  alpha\n").expect("alpha listed");
        let pos_bar = section.find("  bar\n").expect("bar listed");
        let pos_foo = section.find("  foo\n").expect("foo listed");
        assert!(
            pos_alpha < pos_bar && pos_bar < pos_foo,
            "external commands must be alphabetically sorted:\n{section}"
        );
        assert_eq!(
            section.matches("  foo\n").count(),
            1,
            "duplicate foo across pluginPath and PATH must be deduplicated:\n{section}"
        );
        assert!(
            section
                .trim_end()
                .ends_with("用 aigit <名字> --help 看各自的说明"),
            "missing footer line:\n{section}"
        );
    }
    assert!(
        !marker.exists(),
        "aigit --help must never execute discovered external commands"
    );

    // 3. Subcommand help must NOT append the top-level external commands section.
    for args in [&["land", "--help"][..], &["help", "land"][..]] {
        let out = lab.text(&repo, args);
        assert!(
            !out.contains("外部命令"),
            "{args:?} must not show external commands:\n{out}"
        );
    }

    // 4. Outside any git repo: PATH-only discovery works, and empty PATH omits the section.
    let plain = Lab::empty("external-help-plain");
    let without = plain.text(&plain.root, &["--help"]);
    assert!(!without.contains("外部命令"), "{without}");
    plain.plugin("foo", "exit 0");
    plain.plugin("bar", "exit 0");
    let with = plain.text(&plain.root, &["--help"]);
    let section_pos = with
        .find("外部命令")
        .expect("external section outside repo");
    let section = &with[section_pos..];
    assert!(section.find("  bar\n").unwrap() < section.find("  foo\n").unwrap());
    assert!(
        section
            .trim_end()
            .ends_with("用 aigit <名字> --help 看各自的说明")
    );
}
