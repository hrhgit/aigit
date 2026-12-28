use aigit_max_kit::{AgentCapabilities, MessageState};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn state(extras: Value) -> MessageState {
    let mut value = json!({"format":1,"clock":1,"messages":{
        "a:1":{"id":"a:1","clock":1,"from_machine":"a","to_machine":"b","body":"hi"}
    }});
    value
        .as_object_mut()
        .unwrap()
        .extend(extras.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

#[test]
fn extension_merge_preserves_each_machine_and_converges_in_any_order() {
    let mut a = state(json!({"future":{"a":{"seen_at":9,"old":true}},"flag":"x"}));
    let mut b = state(json!({"future":{"a":{"seen_at":10,"new":true},"b":17},"flag":["y"]}));
    let c = state(json!({"future":{"a":{"seen_at":10,"other":true},"c":18},"flag":{"c":1}}));
    a.messages
        .get_mut("a:1")
        .unwrap()
        .extensions
        .insert("x".into(), json!(1));
    b.messages
        .get_mut("a:1")
        .unwrap()
        .extensions
        .insert("x".into(), json!(2));
    let inputs = [a, b, c];
    let mut expected = None;
    for order in [
        [0, 1, 2],
        [1, 0, 2],
        [1, 2, 0],
        [2, 1, 0],
        [2, 0, 1],
        [0, 2, 1],
    ] {
        let mut merged = MessageState::default();
        for i in order {
            merged.merge(inputs[i].clone()).unwrap();
        }
        let before = merged.clone();
        merged.merge(before.clone()).unwrap();
        assert_eq!(merged, before);
        assert_eq!(merged.extensions["future"]["b"], 17);
        assert_eq!(merged.extensions["future"]["c"], 18);
        let winner = &merged.extensions["future"]["a"];
        assert!(
            winner == &inputs[1].extensions["future"]["a"]
                || winner == &inputs[2].extensions["future"]["a"]
        );
        assert_eq!(merged.messages["a:1"].extensions["x"], 2);
        assert!(!merged.extensions.contains_key("sessions"));
        assert_eq!(&merged, expected.get_or_insert(merged.clone()));
    }
}

#[test]
fn unknown_or_incomplete_directory_data_is_reported_without_blocking_mail() {
    let mut incoming = state(json!({
        "sessions":{"a":{"seen_at":4,"sessions":[{"agent":"codex","session":"s","dir":"/repo","future":1}]},
            "b":{"seen_at":2,"sessions":[{"agent":"","session":"s","dir":"x"}]},
            "c":{"seen_at":3,"sessions":"new shape"}},
        "capabilities":{"a":{"seen_at":4,"agents":{"codex":{"models":[""]}}},"b":{"seen_at":7,"agents":{}}}
    }));
    incoming.messages.get_mut("a:1").unwrap().to_session = Some("s".into());
    let mut received = MessageState::default();
    received.merge(incoming.clone()).unwrap();
    assert_eq!(received, incoming);
    assert!(received.inbox("b", Some("codex/other")).is_empty());
    assert_eq!(received.inbox("b", Some("codex/s")).len(), 1);
    let view = received.directory();
    assert_eq!(view.sessions.keys().collect::<Vec<_>>(), ["a"]);
    assert_eq!(view.capabilities.keys().collect::<Vec<_>>(), ["b"]);
    assert_eq!(view.errors.len(), 3);
}

#[test]
fn refresh_updates_only_the_changed_local_snapshot_and_empty_reports_clear_old_entries() {
    let old = state(
        json!({"sessions":{"a":{"seen_at":17,"sessions":[{"agent":"codex","session":"s","dir":"/work"}],"extra":42}},
        "capabilities":{"a":{"seen_at":25,"agents":{}},"b":{"unknown":true}}}),
    );
    let mut updated = old.clone();
    updated.update_sessions("a", 10, |_| vec![]);
    updated.update_capabilities("a", 30, |_| BTreeMap::new());
    assert_eq!(
        updated.extensions["capabilities"],
        old.extensions["capabilities"]
    );
    assert_eq!(
        updated.extensions["sessions"]["a"],
        json!({"seen_at":18,"sessions":[],"extra":42})
    );
    updated.update_capabilities("a", 19, |_| {
        BTreeMap::from([(
            "codex".into(),
            AgentCapabilities {
                models: vec!["m".into()],
                reasoning_efforts: vec![],
            },
        )])
    });
    updated.merge(old).unwrap();
    assert_eq!(updated.directory().capabilities["a"].seen_at, 26);
    assert_eq!(
        updated.extensions["capabilities"]["b"],
        json!({"unknown":true})
    );
    assert_eq!(updated.directory().sessions["a"].seen_at, 18);
    assert!(updated.directory().sessions["a"].sessions.is_empty());
}

#[test]
fn clearing_the_receivers_default_agent_survives_a_late_copy() {
    let mut mail = state(json!({}));
    mail.update_default_agent("a", 20, Some("codex".into()));
    mail.update_default_agent("b", 20, Some("claude".into()));
    let previous = mail.clone();
    mail.update_default_agent("b", 20, None);
    mail.merge(previous).unwrap();
    let directory = mail.directory();
    assert_eq!(
        directory.default_agents["a"].agent.as_deref(),
        Some("codex")
    );
    assert!(directory.default_agents["b"].agent.is_none());
    assert_eq!(directory.default_agents["b"].seen_at, 21);
}

#[test]
fn base_or_destination_conflicts_are_still_errors() {
    let original = state(json!({}));
    for key in [
        "body",
        "from_machine",
        "from_agent",
        "to_machine",
        "to_agent",
        "to_session",
    ] {
        let mut changed = serde_json::to_value(&original).unwrap();
        changed["messages"]["a:1"][key] = json!("different");
        let incoming: MessageState = serde_json::from_value(changed).unwrap();
        assert!(!original.messages["a:1"].same_message(&incoming.messages["a:1"]));
        assert!(original.clone().merge(incoming).is_err());
    }
    for extra in [json!({"format":99}), json!({"clock":0})] {
        assert!(original.clone().merge(state(extra)).is_err());
    }
}

#[test]
fn refresh_keeps_unrecognized_extensions_and_unchanged_nested_fields() {
    let mut local = state(json!({
        "sessions":{"a":{"seen_at":3,"sessions":[{"agent":"codex","session":"s","dir":"/work","extra":42}]}},
        "capabilities":["new layout"]
    }));
    let before = local.clone();
    local.update_sessions("a", 4, |previous| previous.to_vec());
    local.update_capabilities("a", 5, |_| BTreeMap::new());
    assert_eq!(local, before);
    let view = local.directory();
    assert_eq!(view.sessions["a"].sessions[0].session, "s");
    assert_eq!(view.errors.len(), 1);
    assert_eq!(view.errors[0].extension, "capabilities");
    assert_eq!(view.errors[0].machine, None);
}
