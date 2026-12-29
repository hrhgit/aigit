use super::{CTX, Receipt, Scene, Value, ext, held, input, start, tell, text, turn_end};
use aigit_agent::contract::Moment;
use std::collections::BTreeMap;

const GOLDEN: &str = include_str!("../../../../formal/delivery-golden.json");

#[test]
fn delivery_golden() {
    let traces: Value = serde_json::from_str(GOLDEN).unwrap();
    let cases = traces["inbox"].as_array().unwrap();
    assert!(!cases.is_empty());
    for (index, case) in cases.iter().enumerate() {
        let scene = Scene::new(&format!("delivery-{index}"), &["a"]);
        start(&scene, "s1");
        let mut tickets = BTreeMap::<u64, Receipt>::new();
        let mut issued = 0;
        for row in case.as_array().unwrap() {
            let ticket = row["ticket"].as_u64().unwrap();
            match row["op"].as_str().unwrap() {
                "put" => {
                    // Reuse the same key, recipient and words after withdrawal.
                    tell(
                        &scene,
                        "a",
                        &["--key", "k", "--todo", "--to", "s1", "--text", "same words"],
                    );
                }
                "withdraw" => {
                    tell(&scene, "a", &["--key", "k", "--clear"]);
                }
                "peer" => start(&scene, "s2"),
                "end" => {
                    let (_, receipt) = ext(&input(Moment::SessionEnd, scene.dir("a"), "s1", CTX));
                    assert!(receipt.is_none());
                }
                "reopen" => start(&scene, "s1"),
                "pick" => {
                    let (reply, receipt) = ext(&turn_end(&scene, "s1"));
                    assert!(text(&reply).contains("same words"), "{row}: {reply:?}");
                    issued += 1;
                    tickets.insert(issued, receipt.expect("todo needs a receipt"));
                }
                "confirm" => {
                    let confirmed = tickets.remove(&ticket).unwrap().confirm().unwrap();
                    assert_eq!(row["confirmed"], confirmed, "{row}");
                }
                "release" => drop(tickets.remove(&ticket).unwrap()),
                op => panic!("unknown inbox action {op}"),
            }
            assert_eq!(row["issued"], issued, "{row}");
            let note = held(&scene, "k");
            assert_eq!(row["waiting"], note.is_some(), "{row}: {note:?}");
            if let Some(note) = note {
                assert_eq!(note["sent"], row["sent"], "{row}: {note}");
            }
        }
        assert!(tickets.is_empty());
    }
}
