use super::{Lab, fs, json, now};
use aigit_test_kit::RunOut;

fn write(lab: &Lab, session: &str) -> RunOut {
    let input = json!({
        "v":1,"type":"tool.start","id":"write","seq":1,"actor":null,"repo":lab.repo.repo,"session":format!("codex/{session}"),
        "dir":lab.a, "at":now()*1000, "data":{"writes":["src/a.rs"]}
    });
    let out = lab.repo.aigit_raw(
        &lab.a,
        &["card", "agent-event"],
        &[],
        Some(input.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    out
}

#[test]
fn current_card_skips_unrelated_files_but_checks_the_record_again() {
    let lab = Lab::new();
    let open = lab.card("codex/a", &["new", "--goal", "甲"]);
    let root = lab.repo.data_dir().join("card");
    let bad = root.join("unrelated.json");
    fs::write(&bad, "{").unwrap();
    let hit = write(&lab, "a");
    assert!(hit.err.is_empty(), "{hit:?}");
    assert!(hit.json["text"].is_null());
    fs::remove_file(&bad).unwrap();
    // 已有中心或索引丢失时从真实文件恢复；下一次又能直接查到。
    fs::remove_dir_all(root.join("current")).unwrap();
    assert!(write(&lab, "a").json["text"].is_null());
    fs::write(&bad, "{").unwrap();
    assert!(write(&lab, "a").err.is_empty());
    fs::remove_file(bad).unwrap();
    // 保留指向旧卡的提示，模拟换会话和并发更新。
    let path = root.join(format!("{}.json", open["card"]["id"].as_str().unwrap()));
    let mut row: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    row["agent"] = json!("codex/other");
    fs::write(&path, row.to_string()).unwrap();
    assert!(write(&lab, "a").json["text"].is_string());
    assert!(write(&lab, "other").json["text"].is_null());
    let listed = lab.repo.aigit(&lab.a, &["card", "ls"]);
    assert_eq!(listed["cards"].as_array().unwrap().len(), 2);
}

#[test]
fn concurrent_first_write_creates_one_card_and_closed_cards_are_not_reused() {
    let lab = Lab::new();
    let created = std::thread::scope(|s| {
        let a = s.spawn(|| write(&lab, "a"));
        let b = s.spawn(|| write(&lab, "a"));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(
        created
            .iter()
            .filter(|out| out.json["text"].is_string())
            .count(),
        1
    );
    lab.card("codex/a", &["drop"]);
    assert!(write(&lab, "a").json["text"].is_string());
}
