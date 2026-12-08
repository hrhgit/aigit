//! A change ends by itself when the directory holds what main holds, also
//! when nobody runs `sync` there (docs/core/acceptance.md #154;
//! docs/core/workdir.md "改动什么时候开始和结束").
mod common;

use common::Lab;
use serde_json::json;

fn open_changes(lab: &Lab) -> usize {
    lab.ok(&lab.repo(), &["ls"])["changes"]
        .as_array()
        .map_or(0, Vec::len)
}

// 154. 只用 publish 和落地请求的目录（aigit-agent 就是这样）：落地之后目录被带着
// 跟上主干时自动关掉改动（`landed`），后续 publish 不再记一个和主干一样的版本；
// 没跟上主干但改回去了或文件已与主干一致时，publish 同样自动关（`empty`/`landed`）；
// 落地请求还在路上时不关。
#[test]
fn publish_ends_a_change_that_is_all_in_main() {
    let lab = Lab::new("close-publish");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);

    // Asked, not yet landed: the files differ from main, nothing ends.
    let r = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(r.code, 0, "{}", r.out);
    let r = lab.ok(&a, &["publish"]);
    assert!(r["closed"].is_null(), "{r}");

    // Landed, and main brought into the directory by the runner: `catch_up`
    // closes the change automatically, and a follow-up `publish` records nothing.
    lab.settle();
    lab.wait_until("the directory to catch up", || {
        lab.git(&a, &["rev-parse", "HEAD"]) == lab.main()
    });
    assert_eq!(open_changes(&lab), 0);
    let r = lab.ok(&a, &["publish"]);
    assert!(r["published"].is_null(), "{r}");
    let shown = lab.ok(&a, &["show", &change]);
    assert_eq!(shown["versions"], 1, "no version the same as main: {shown}");
    assert_eq!(shown["change"]["close_reason"], "landed");

    // Edits taken back: ends as empty.
    lab.set_line(&a, "f.txt", 3, "three");
    lab.ok(&a, &["publish"]);
    assert_eq!(open_changes(&lab), 1);
    lab.set_line(&a, "f.txt", 3, "3");
    let r = lab.ok(&a, &["publish", "--path", "f.txt"]);
    assert_eq!(r["closed"], "empty", "{r}");
    assert_eq!(open_changes(&lab), 0);
    let said = lab.text(&a, &["status"]);
    assert!(said.contains("没有进行中的改动"), "{said}");
}

// 154. 落地请求在等 hook（“还要等”）时，目录的文件就算已经和主干一样也不关：
// 那次请求的结果说了算。
#[test]
fn publish_keeps_a_change_with_a_landing_on_its_way() {
    let lab = Lab::new("close-waiting");
    let a = lab.connect("a");
    lab.set_line(&a, "f.txt", 2, "two");
    let version = lab.ok(&a, &["publish"])["published"].clone();
    let change = lab.change(&a);
    lab.hook("echo '{\"decision\":\"pending\",\"reason\":\"later\"}'");
    lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    lab.settle();
    // Edits taken back while it waits.
    lab.set_line(&a, "f.txt", 2, "2");
    let r = lab.ok(&a, &["publish"]);
    assert!(r["closed"].is_null(), "{r}");
    assert_eq!(open_changes(&lab), 1);
}
