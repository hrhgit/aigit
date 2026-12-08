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
