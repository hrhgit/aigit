use super::refs::parse_layer_from_follow_cmd;
use super::*;
use crate::config::parse_worktree_config_text;

#[test]
fn parses_durations_and_never_and_rejects_bad_ones() {
    assert_eq!(parse_duration("now").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
    assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
    assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
    assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
    assert_eq!(
        parse_duration("2w").unwrap(),
        Duration::from_secs(14 * 86_400)
    );
    assert_eq!(parse_expire("never").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_expire("NEVER").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_duration("abc").unwrap_err().code, "usage");
    assert_eq!(parse_duration("-1h").unwrap_err().code, "usage");
    assert_eq!(parse_expire("abc").unwrap_err().code, "usage");
}

#[test]
fn extracts_layer_from_legacy_follow_command() {
    let cmd = "'/usr/bin/aigit-readfs' cow follow --layer '/srv/my layer/w1' --store '/srv/s'";
    assert_eq!(
        parse_layer_from_follow_cmd(cmd).as_deref(),
        Some("/srv/my layer/w1")
    );
    let quoted = r"'/bin/r' cow follow --layer '/srv/a'\''b/w2' --store '/srv/s'";
    assert_eq!(
        parse_layer_from_follow_cmd(quoted).as_deref(),
        Some("/srv/a'b/w2")
    );
    let eq_double = r#"aigit-readfs cow follow --layer="/srv/my layer/w3" --store /srv/s"#;
    assert_eq!(
        parse_layer_from_follow_cmd(eq_double).as_deref(),
        Some("/srv/my layer/w3")
    );
    let eq_plain = "aigit-readfs cow follow --layer=/srv/w4 --store /srv/s";
    assert_eq!(
        parse_layer_from_follow_cmd(eq_plain).as_deref(),
        Some("/srv/w4")
    );
}

#[test]
fn parses_worktree_config_without_git_and_falls_back_on_include() {
    let plain = "\
[core]
\tbare = false
[aigit]
\tfollowCommand = '/bin/r' cow follow --layer '/srv/old' --store '/srv/s'
\tcowLayer = \"/srv/with space/layer\"
\tcowStore = /srv/s # trailing comment
";
    let cfg = parse_worktree_config_text(plain).unwrap();
    assert_eq!(cfg.layer.as_deref(), Some("/srv/with space/layer"));
    assert!(
        cfg.follow_cmd
            .as_deref()
            .unwrap()
            .contains("--layer '/srv/old'")
    );

    let with_include = "[include]\n\tpath = extra.cfg\n[aigit]\n\tcowLayer = /x\n";
    assert!(parse_worktree_config_text(with_include).is_none());

    let with_cont = "[aigit]\n\tcowLayer = /a \\\n/b\n";
    assert!(parse_worktree_config_text(with_cont).is_none());
}
