//! 核对 `aigit crosscheck status` 对完整登记、缺单个插件点与未登记的统一报告。

mod common;
use common::Lab;
use serde_json::json;

#[test]
fn partial_plugin_remove_reports_missing_point_and_fix_command() {
    let lab = Lab::new("partial-reg");
    let inst = lab.crosscheck(&["install"]);
    assert_eq!(inst["installed"], true, "{inst}");
    assert_eq!(lab.status()["installed"], true);

    lab.aigit(&lab.repo(), &["plugin", "remove", "crosscheck", "--status"]);
    let st = lab.status();
    assert_eq!(st["installed"], false, "{st}");
    assert_eq!(st["registration"]["any"], true, "{st}");
    assert_eq!(
        st["registration"]["missing"],
        json!(["aigit.status"]),
        "{st}"
    );
    assert_eq!(st["registration"]["fix"], "aigit crosscheck install");

    let text = lab.crosscheck_text(&["status"]);
    assert!(
        text.contains("登记不全")
            && text.contains("aigit.status")
            && text.contains("aigit crosscheck install"),
        "{text}"
    );
}
