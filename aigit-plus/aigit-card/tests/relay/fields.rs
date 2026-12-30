//! 没做完的和接替关系随卡过机器，由执行机改，发卡机跟随。
use super::*;

fn sent_to_beta(a: &TestRepo, b: &TestRepo) -> String {
    let args = [
        "card", "new", "--goal", "旧", "--on", "beta", "--to", "demo", "--model", "demo",
        "--effort", "high",
    ];
    let sent = a.aigit(&a.repo, &args);
    let id = sent["card"]["id"].as_str().unwrap().to_owned();
    sync(a);
    sync(b);
    b.aigit(
        &b.repo,
        &["card", "start", &id, "--dir", b.repo.to_str().unwrap()],
    );
    sync(b);
    sync(a);
    id
}

fn round_trip(a: &TestRepo, b: &TestRepo) {
    sync(a);
    for _ in 0..2 {
        sync(b);
    }
    sync(a);
}

#[test]
fn unfinished_items_and_replacement_follow_a_card_across_machines() {
    let names = ["alpha", "beta"];
    let (_seed, [a, b]) = machines("card-relay", "fields", names, &[], &[]);
    for repo in [&b, &a] {
        sync(repo);
    }
    let id = sent_to_beta(&a, &b);

    // 发卡机写结果，执行机记下没做完的，发卡机再跟上。
    let args = [
        "card",
        "done",
        &id,
        "--result",
        "写完了",
        "--left",
        "没实测",
    ];
    a.aigit(&a.repo, &args);
    round_trip(&a, &b);
    for repo in [&a, &b] {
        let card = show_card(repo, &id);
        assert_eq!(card["result"], "写完了", "{card}");
        assert_eq!(card["left"], json!(["没实测"]), "{card}");
    }

    // 旧卡在别的机器上：新卡先开好，旧卡等执行机答复后才关。
    let new = a.aigit(&a.repo, &["card", "new", "--goal", "新", "--replaces", &id]);
    assert!(new["note"].as_str().unwrap().contains("尚未生效"), "{new}");
    assert_eq!(show_card(&a, &id)["state"], "active");
    round_trip(&a, &b);
    for repo in [&a, &b] {
        let card = show_card(repo, &id);
        assert_eq!(card["state"], "closed", "{card}");
        assert_eq!(card["reason"], "replaced", "{card}");
        assert_eq!(card["replaced_by"], new["card"]["id"], "{card}");
        assert_eq!(card["left"], json!(["没实测"]), "{card}");
    }
}
