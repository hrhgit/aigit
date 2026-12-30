//! 检查 `aigit-multi` 的 `--version` / `--version --json` 格式与内核一致。

use serde_json::Value;
use std::process::Command;

fn multi_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-multi")
}

#[test]
fn plugin_version_text_and_json_match_spec() {
    let run = |args: &[&str]| {
        let out = Command::new(multi_bin()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "aigit-multi {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty());
        String::from_utf8(out.stdout).unwrap()
    };

    let text = run(&["--version"]);
    assert_eq!(text, run(&["-V"]));

    for json_args in [
        &["--version", "--json"][..],
        &["--json", "--version"][..],
        &["-V", "--json"][..],
    ] {
        let raw = run(json_args);
        let v: Value = serde_json::from_str(raw.trim()).unwrap();
        let obj = v.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["commit", "dirty", "name", "ok", "version"],
            "json={v}"
        );
        assert_eq!(obj["ok"], true, "json={v}");
        assert_eq!(obj["name"], "aigit-multi");
        assert_eq!(obj["version"], env!("CARGO_PKG_VERSION"));
        let commit = obj["commit"].as_str().unwrap();
        let dirty = obj["dirty"].as_bool().unwrap();
        let expected = if dirty {
            format!(
                "aigit-multi {} ({commit}, dirty)",
                env!("CARGO_PKG_VERSION")
            )
        } else {
            format!("aigit-multi {} ({commit})", env!("CARGO_PKG_VERSION"))
        };
        assert_eq!(text.trim(), expected);
    }
}
