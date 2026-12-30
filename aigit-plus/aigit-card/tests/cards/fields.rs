//! 卡上的字段：没做完的单独记，新卡接替旧卡，目标写太长时提示。
use super::*;

impl Lab {
    fn refused(&self, args: &[&str]) -> Value {
        let out = self
            .repo
            .aigit_raw(&self.a, args, &[("AIGIT_AGENT", "codex/a")], None);
        assert_ne!(out.code, 0, "{out:?}");
        out.json
    }

    /// 不带 `--json`，看给人看的列表。
    fn listed(&self, id: &str) -> String {
        let out = self.repo.exec(
            card_bin(),
            &self.a,
            &["ls", "--all"],
            &[("AIGIT_AGENT", "codex/a")],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
        let line = out.out.lines().find(|line| line.starts_with(id));
        line.unwrap_or_else(|| panic!("{out:?}")).to_owned()
    }
}

#[test]
fn unfinished_items_stay_visible_after_the_card_closes() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    let id = a["card"]["id"].as_str().unwrap();
    assert_eq!(a["card"]["left"], json!([]));
    let b = lab.card("codex/b", &["new", "--goal", "乙", "--after", id]);
    let args = [
        "done",
        "--result",
        "写完了",
        "--left",
        "测试没跑",
        "--left",
        "没实测",
    ];
    lab.card("codex/a", &args);
    let show = lab.show(&a["card"]["id"]);
    assert_eq!(show["reason"], "done");
    assert_eq!(show["left"], json!(["测试没跑", "没实测"]));
    assert!(lab.listed(id).contains("还剩 2 项"));
    // 只标出来，不拦后面的卡。
    assert_eq!(lab.show(&b["card"]["id"])["state"], "active");
}

#[test]
fn writing_the_result_again_replaces_what_was_left() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    lab.change(false);
    lab.card(
        "codex/a",
        &["done", "--result", "写完了", "--left", "没测试"],
    );
    assert_eq!(lab.show(&a["card"]["id"])["left"], json!(["没测试"]));
    lab.card("codex/a", &["done", "--result", "写完了"]);
    assert_eq!(lab.show(&a["card"]["id"])["left"], json!([]));
}

#[test]
fn a_new_card_closes_the_one_it_replaces() {
    let lab = Lab::new();
    let old = lab.card("codex/b", &["new", "--goal", "旧"]);
    let id = old["card"]["id"].as_str().unwrap();
    lab.card("codex/b", &["stop", "--blocked", "登录过期"]);
    let mine = lab.card("codex/a", &["new", "--goal", "新", "--replaces", &id[..6]]);
    let show = lab.show(&old["card"]["id"]);
    assert_eq!(show["state"], "closed");
    assert_eq!(show["reason"], "replaced");
    assert_eq!(show["replaced_by"], mine["card"]["id"]);
    // 停下的原因留着，接手的人还用得上。
    assert_eq!(show["result"], "登录过期");

    let again = lab.refused(&["card", "new", "--goal", "再来", "--replaces", id]);
    assert_eq!(again["error"], "closed");
    let list = lab.repo.aigit(&lab.a, &["card", "ls", "--all"]);
    assert_eq!(list["cards"].as_array().unwrap().len(), 2, "{list}");
    assert_eq!(lab.show(&mine["card"]["id"])["state"], "active");
}

#[test]
fn the_next_card_of_a_session_is_recorded_on_the_old_one() {
    let lab = Lab::new();
    for extra in [false, true] {
        let old = lab.card("codex/a", &["new", "--goal", "旧"]);
        let mut args = vec!["new", "--goal", "新"];
        if extra {
            args.extend(["--replaces", old["card"]["id"].as_str().unwrap()]);
        }
        let new = lab.card("codex/a", &args);
        let show = lab.show(&old["card"]["id"]);
        assert_eq!(show["reason"], "replaced");
        assert_eq!(show["replaced_by"], new["card"]["id"]);
    }
}

/// 回归：2026-12-30-card-result-lost-on-next-card。
#[test]
fn a_written_result_survives_the_next_card_and_closes_on_landing() {
    let lab = Lab::new();
    let old = lab.card("codex/a", &["new", "--goal", "旧"])["card"]["id"].clone();
    let id = old.as_str().unwrap();
    let next = lab.card("codex/b", &["new", "--goal", "后续", "--after", id]);
    lab.change(false);
    let args = [
        "done",
        "--result",
        "写完了",
        "--lesson",
        "别绕路",
        "--left",
        "没实测",
    ];
    assert_eq!(lab.card("codex/a", &args)["card"]["state"], "active");

    let new = lab.card("codex/a", &["new", "--goal", "新"])["card"]["id"].clone();
    let waiting = lab.show(&old);
    assert_eq!(waiting["state"], "active", "{waiting}");
    assert_eq!(waiting["result"], "写完了");
    assert_eq!(lab.show(&next["card"]["id"])["state"], "waiting");
    // 不写卡号时动的是新卡，再开一张时换掉的也是它。
    let edited = lab.card("codex/a", &["edit", "--plan", "分两步"]);
    assert_eq!(edited["card"]["id"], new);
    let third = lab.card("codex/a", &["new", "--goal", "再新"])["card"]["id"].clone();
    assert_eq!(lab.show(&new)["replaced_by"], third);

    lab.change(true);
    let closed = lab.show(&old);
    assert_eq!(closed["reason"], "done", "{closed}");
    assert_eq!(closed["result"], "写完了");
    assert_eq!(closed["lessons"], json!(["别绕路"]));
    assert_eq!(closed["left"], json!(["没实测"]));
    assert_eq!(lab.show(&third)["state"], "active");
    assert_eq!(lab.show(&next["card"]["id"])["state"], "active");
}

#[test]
fn a_long_goal_is_kept_and_only_hinted_at() {
    let lab = Lab::new();
    let short = lab.card("codex/a", &["new", "--goal", "一行目标"]);
    assert!(short["note"].is_null(), "{short}");
    for goal in ["目标\n1. 第一步", &"长".repeat(200)] {
        let card = lab.card("codex/a", &["new", "--goal", goal]);
        assert_eq!(card["card"]["goal"], goal);
        assert!(card["note"].as_str().unwrap().contains("--plan"), "{card}");
    }
}

#[test]
fn removed_options_are_refused() {
    let lab = Lab::new();
    for option in ["--test", "--minutes"] {
        let out = lab.refused(&["card", "new", "--goal", "甲", option, "5"]);
        assert_eq!(out["error"], "usage", "{out}");
    }
}
