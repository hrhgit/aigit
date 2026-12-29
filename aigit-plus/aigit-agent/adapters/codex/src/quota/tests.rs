use super::*;
use QuotaState::{Available, Exhausted, Unknown};
use serde_json::json;

#[test]
fn launch_route_follows_selected_provider_and_gateway() {
    let mut config = DocumentMut::new();
    assert!(matches!(route(&config, None, None), Some(Route::Direct)));
    let socket = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = socket.local_addr().unwrap().to_string();
    let base = format!("http://{addr}/v1");
    assert!(matches!(
        route(&config, Some(&base), Some(&addr)),
        Some(Route::Magpie { .. })
    ));
    config["profile"] = toml_edit::value("work");
    config["profiles"]["work"]["model_provider"] = toml_edit::value("selected");
    config["model_providers"]["selected"]["base_url"] = toml_edit::value(base);
    assert!(matches!(
        route(&config, None, Some(&addr)),
        Some(Route::Magpie { .. })
    ));
    assert!(route(&config, None, None).is_none());
}

#[test]
fn direct_reads_the_model_bucket_and_waits_for_both_windows() {
    let mut reply = json!({"rateLimitsByLimitId":{
        "codex":{"primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":600}},
        "special":{"primary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":900},"secondary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":500}}
    }});
    let quota = direct::snapshot(&reply, Some("special"), 100);
    assert_eq!(quota.state, Exhausted);
    assert_eq!(quota.reset_at, Some(900));
    assert_eq!(quota.windows[0].duration_secs, 604800);
    let standard = direct::snapshot(&reply, None, 100);
    assert_eq!(standard.state, Available);
    assert_eq!(standard.windows[0].remaining_percent, Some(88.0));
    reply["rateLimitsByLimitId"]["special"]["credits"] =
        json!({"hasCredits":true,"unlimited":false});
    assert_eq!(
        direct::snapshot(&reply, Some("special"), 100).state,
        Available
    );
    reply["rateLimitsByLimitId"]["special"]["primary"]["usedPercent"] = Value::Null;
    assert_eq!(
        direct::snapshot(&reply, Some("special"), 100).state,
        Unknown
    );
    assert_eq!(direct::snapshot(&json!({}), None, 100).state, Unknown);
}

fn subscription_row(n: u8, remaining: u8, reset: u64) -> Value {
    json!({"provider":"codex","kind":"subscription","pin":format!("codex/{n}"),
        "readAt":"1970-01-01T08:01:00+08:00","windows":[
            {"name":"5 hours","remaining":remaining,"resetsAt":reset},
            {"name":"7 days","used":40,"resetsAt":1200}]})
}

fn evaluate(model: &str, group: Value, rows: &[Value]) -> Quota {
    let providers = json!({"providers":[{"id":"codex","accountModels":{"3":["other"]}},{"id":"relay"}],"groups":[group]});
    let logins: Vec<_> = (1..=4)
        .map(|n| json!({"agent":"codex","id":n.to_string(),"user":n.to_string(),"on":n!=4}))
        .collect();
    let scope = routes::Scope {
        catalog: &["auto/m.1", "codex/m.1", "relay/m.1", "relay/other"],
        providers: &providers,
        settings: &Value::Null,
        logins: Some(&logins),
        pin: None,
    };
    magpie::evaluate(&scope, model, rows, 100)
}

#[test]
fn subscription_keeps_original_time_and_distinct_percentages() {
    let rows = [subscription_row(1, 0, 300), subscription_row(2, 25, 500)];
    let q = evaluate("codex/m.1", Value::Null, &rows);
    assert_eq!(q.state, Available);
    assert!(q.complete);
    assert_eq!(q.read_at, 60);
    assert_eq!(q.reset_at, None);
    assert_eq!(
        q.windows
            .iter()
            .map(|w| w.remaining_percent.unwrap())
            .collect::<Vec<_>>(),
        [0., 60., 25., 60.]
    );
}

#[test]
fn balance_is_not_a_model_window() {
    let rows = [json!({"provider":"relay","kind":"balance","balance":"1","readAt":75})];
    let q = evaluate("relay/m.1", Value::Null, &rows);
    assert_eq!(q.state, Unknown);
    assert_eq!(q.read_at, 75);
    assert_eq!(q.reason, "balance_only");
    assert!(!q.complete && q.windows.is_empty());
}

#[test]
fn automatic_group_excludes_off_and_ineligible_members_then_takes_first_recovery() {
    let group = json!({"id":"auto-m-1","members":["codex/m.1","relay/m.1"],"off":["relay/m.1"]});
    let mut rows = [
        subscription_row(1, 0, 300),
        subscription_row(2, 0, 500),
        subscription_row(3, 50, 600),
        subscription_row(4, 70, 600),
    ];
    rows[0]["windows"][1]["used"] = json!(100);
    let q = evaluate("auto/m.1", group.clone(), &rows);
    assert_eq!(q.state, Exhausted);
    assert_eq!(q.reset_at, Some(500));
    assert!(q.complete);
    assert_eq!(
        evaluate("auto/m.1", group.clone(), &rows[..1]).state,
        Unknown
    );
    rows[1]["windows"][0]["remaining"] = json!(18);
    assert_eq!(evaluate("auto/m.1", group, &rows).state, Available);
}

#[test]
fn partial_group_can_confirm_available_but_never_exhaustion() {
    let mut rows = [subscription_row(1, 0, 300), subscription_row(2, 0, 500)];
    let q = evaluate("auto/m.1", Value::Null, &rows);
    assert_eq!(q.state, Unknown);
    assert!(!q.complete);
    rows[0]["windows"][0]["remaining"] = json!(2);
    let q = evaluate("auto/m.1", Value::Null, &rows);
    assert_eq!(q.state, Available);
    assert!(!q.complete);
    let pinned = json!({"id":"auto-m-1","members":["codex/m.1#2"]});
    assert_eq!(evaluate("auto/m.1", pinned, &rows).state, Exhausted);
}

#[test]
fn missing_or_expired_measurements_cannot_confirm_exhaustion() {
    let group = json!({"id":"auto-m-1","members":["codex/m.1"],"accounts":["codex/1"]});
    let check = |row| evaluate("auto/m.1", group.clone(), &[row]).state;
    let mut row = subscription_row(1, 0, 90);
    assert_eq!(check(row.clone()), Unknown);
    row["windows"][0]["resetsAt"] = json!(300);
    row["windows"][0]["credits"] = json!(true);
    assert_eq!(check(row.clone()), Available);
    for key in ["readAt", "pin", "windows"] {
        let mut incomplete = row.clone();
        incomplete[key] = Value::Null;
        assert_eq!(check(incomplete), Unknown);
    }
    row["windows"][0]["remaining"] = Value::Null;
    assert_eq!(check(row), Unknown);
}
