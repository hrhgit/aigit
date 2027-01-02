#[test]
fn a_card_with_a_model_the_host_does_not_have_is_not_sent() {
    let lab = Lab::new("models");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let list = |complete: bool| {
        let models = json!([{"model":"writes","efforts":["high"]},{"model":"any","efforts":[]}]);
        let reply = json!({"v":1,"complete":complete,"models":models});
        fs::write(
            format!("{}.models", lab.host.display()),
            format!("{reply}\n"),
        )
        .unwrap();
    };
    let send = |to: &str, model: &str, effort: &str| {
        let base = ["new", "--goal", "x", "--to", to, "--model", model];
        lab.card(&[&base[..], &["--effort", effort]].concat()).json
    };
    list(true);
    assert_eq!(send("nobody", "writes", "high")["error"], "host");
    assert_eq!(send("demo", "typo", "high")["error"], "model");
    assert_eq!(send("demo", "writes", "silly")["error"], "effort");
    assert_eq!(lab.card(&["ls"]).json["cards"], json!([]));
    let sent = send("demo", "any", "whatever");
    assert_eq!((&sent["ok"], &sent["note"]), (&json!(true), &Value::Null));
    list(false);
    let sent = send("demo", "newer", "high");
    assert_eq!(sent["ok"], true, "{sent}");
    assert!(sent["note"].is_string(), "{sent}");
}
