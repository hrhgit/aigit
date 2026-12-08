//! What a `pre-land` plugin may say besides its decision (`paths`,
//! `ask_cancel`), and the cancel that asks the plugin holding a request
//! first (docs/plugins/pre-land.md; docs/core/acceptance.md #174-#176).
mod common;
use common::*;
use serde_json::json;

const ASK: &str = "aigit.preLand";

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// A plugin that holds every request elsewhere: it says to wait, names
/// `f.txt` and asks to be asked before a cancel. Asked about a cancel, it
/// answers what the file `<root>/cancel` says (a whole JSON answer), and
/// keeps every input in `<root>/asked`.
fn holder(lab: &Lab) {
    let script = format!(
        "input=$(cat)\nprintf '%s\\n' \"$input\" >> '{asked}'\n\
         case \"$input\" in *'\"stage\":\"cancel\"'*) cat '{answer}'; exit 0;; esac\n\
         echo '{{\"decision\":\"pending\",\"reason\":\"在别处排队\",\"paths\":[\"f.txt\"],\"ask_cancel\":true}}'",
        asked = lab.root.join("asked").display(),
        answer = lab.root.join("cancel").display(),
    );
    lab.plugin("holder", &script);
    lab.name_plugin(ASK, "holder");
}

fn answer(lab: &Lab, said: serde_json::Value) {
    std::fs::write(lab.root.join("cancel"), said.to_string()).unwrap();
}

fn asked_to_cancel(lab: &Lab) -> usize {
    let asked = std::fs::read_to_string(lab.root.join("asked")).unwrap_or_default();
    asked.matches("\"stage\":\"cancel\"").count()
}

// 174. `pre-land` 的回答可以带 `paths`（文件名列表）：还要等、不放行时记在请求的 `detail.paths`
//      和 `waiting`、`rejected` 事件里；`paths` 不是文件名列表时按不放行，原因里说清。
#[test]
fn a_plugin_names_the_files_its_answer_is_about() {
    let lab = quiet_lab("said-paths");
    holder(&lab);
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let id = entry["entry"].as_i64().unwrap();
    let now = lab.entry(id);
    assert_eq!(now["state"], "waiting", "{now}");
    assert_eq!(now["detail"]["paths"], json!(["f.txt"]), "{now}");
    assert_eq!(now["detail"]["ask_cancel"], true, "{now}");
    let waiting = lab.events().into_iter().rfind(|e| e["kind"] == "waiting");
    let waiting = waiting.expect("waiting event");
    assert_eq!(waiting["change"], change.as_str());
    assert_eq!(waiting["data"]["paths"], json!(["f.txt"]), "{waiting}");

    let lab = quiet_lab("said-bad-paths");
    lab.plugin(
        "odd",
        "cat >/dev/null\necho '{\"decision\":\"deny\",\"reason\":\"x\",\"paths\":\"f.txt\"}'",
    );
    lab.name_plugin(ASK, "odd");
    let (_, _, entry) = queued(&lab, "a", 2, "a");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let now = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(now["state"], "rejected", "{now}");
    let why = now["detail"]["message"].as_str().unwrap_or("");
    assert!(why.contains("paths"), "{now}");
}

// 175. 插件答还要等时带 `ask_cancel: true`：取消这个请求之前先问它（`stage: "cancel"`）。它不放行，
//      取消报 `cancel_refused`、请求照旧等着；它答还要等，报 `cancel_pending`；放行才取消。
//      没带 `ask_cancel` 的请求、没登记在 `aigit.preLand` 了的插件不问。
#[test]
fn a_cancel_asks_the_plugin_that_holds_the_request() {
    let lab = quiet_lab("cancel-asks");
    holder(&lab);
    let (_, _, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap().to_string();
    lab.quiet(&lab.repo(), &["queue", "run"]);

    answer(
        &lab,
        json!({"decision": "deny", "reason": "服务器上已经在落"}),
    );
    let ran = lab.run(&lab.repo(), &["queue", "cancel", &id], &[], None);
    assert_ne!(ran.code, 0, "{}", ran.out);
    assert_eq!(ran.json["error"], "cancel_refused", "{}", ran.out);
    assert!(
        ran.json["message"]
            .as_str()
            .unwrap()
            .contains("服务器上已经在落")
    );
    assert_eq!(lab.entry(id.parse().unwrap())["state"], "waiting");

    answer(
        &lab,
        json!({"decision": "pending", "reason": "已转给服务器"}),
    );
    let ran = lab.run(&lab.repo(), &["queue", "cancel", &id], &[], None);
    assert_eq!(ran.json["error"], "cancel_pending", "{}", ran.out);
    assert_eq!(ran.json["data"]["by"], "holder", "{}", ran.out);
    assert_eq!(lab.entry(id.parse().unwrap())["state"], "waiting");

    answer(&lab, json!({"decision": "allow"}));
    let ran = lab.ok(&lab.repo(), &["queue", "cancel", &id]);
    assert_eq!(ran["state"], "canceled", "{ran}");
    assert_eq!(asked_to_cancel(&lab), 3);

    // Uninstalled: it holds nothing any more.
    let (_, _, entry) = queued(&lab, "b", 5, "b");
    let id = entry["entry"].as_i64().unwrap().to_string();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    answer(&lab, json!({"decision": "deny", "reason": "no"}));
    lab.ok(&lab.repo(), &["plugin", "remove", "holder"]);
    let ran = lab.ok(&lab.repo(), &["queue", "cancel", &id]);
    assert_eq!(ran["state"], "canceled", "{ran}");
    assert_eq!(asked_to_cancel(&lab), 3, "not asked");
}

// 176. 关掉改动（`aigit close`、`close` 请求）取消它排着的请求，走同一条路：先问拿着请求的插件，
//      不放行时整个关闭不做、改动还开着；放行才关，取消的回答落盘之后才交出去。
#[test]
fn closing_a_change_asks_the_same_way() {
    let lab = quiet_lab("close-asks");
    holder(&lab);
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);

    answer(
        &lab,
        json!({"decision": "deny", "reason": "服务器上已经在落"}),
    );
    let ran = lab.request(json!({"op": "close", "change": change}));
    assert_eq!(ran.json["error"], "cancel_refused", "{}", ran.out);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    assert_eq!(lab.entry(id)["state"], "waiting");

    answer(&lab, json!({"decision": "allow"}));
    let ran = lab.request(json!({"op": "close", "change": change}));
    assert_eq!(ran.code, 0, "{}", ran.out);
    assert_eq!(lab.entry(id)["state"], "canceled");
    let main = lab.request(json!({"op": "main"})).json;
    let last = lab.events().last().unwrap()["seq"].as_i64().unwrap();
    assert_eq!(main["last_event"], last, "{main}");
}
