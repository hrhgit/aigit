#![cfg(unix)]
//! 独立测试插件入口。gh 和 aigit 都是本地脚本，Git 只操作临时仓库。
use aigit_test_kit::{TestRepo, cargo_bin};
use serde_json::{Value, json};
use std::fs;

const KEY: &str = "aigit-github.binding";
const CHECK: &str = "aigit-multi.check";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn repo() -> TestRepo {
    let r = TestRepo::scratch("github", "cli");
    fs::create_dir(&r.bin_dir).unwrap();
    fs::create_dir(&r.repo).unwrap();
    r.git(&r.repo, &["init", "-q", "-b", "main"]);
    r.write_exec(
        r.bin_dir.join("gh"),
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
test "$GH_PROMPT_DISABLED $1 $2 $3 $4" = '1 api --hostname github.com --method'
printf '%s %s\n' "$5" "$6" >> calls
case "$5 $6" in
  'GET user') data='{"login":"owner"}' ;;
  'GET repos/Org/Repo')
    if test -f missing; then printf 'HTTP/2 404\n\n{}'; exit 1; fi
    data='{"private":true,"permissions":{"push":true,"admin":true}}' ;;
  'POST orgs/Org/repos') cat > create
    data='{"private":true,"permissions":{"push":true,"admin":true}}' ;;
  'GET repos/Org/Repo/rulesets?includes_parents=false&per_page=100')
    test "$7 $8" = '--paginate --slurp'
    printf '[[]]'; exit ;;
  'POST repos/Org/Repo/rulesets') cat > rules; data='{"id":1}' ;;
  'GET repos/Org/Repo/commits/'*'/check-runs?per_page=100&filter=all')
    test "$7 $8" = '--paginate --slurp'
    cat runs; exit ;;
  *) exit 2 ;;
esac
test "$7" = --include
if test "$5" = POST; then test "$8 $9" = '--input -'; fi
printf 'HTTP/2 200\nContent-Type: application/json\n\n%s\n' "$data"
"#,
    );
    r.write_exec(
        r.bin_dir.join("aigit"),
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
printf '%s\n' "$*" >> multi
case "$*" in
  'init --json') echo '{"ok":true}' ;;
  'multi install upstream --json --no-drafts') echo '{"ok":true,"changed":false,"extra":42}' ;;
  'multi status --json') cat state ;;
  *) exit 1 ;;
esac
"#,
    );
    r
}

fn run(r: &TestRepo, args: &[&str], body: Option<Value>, code: i32) -> Value {
    let input = body.map(|v| v.to_string());
    let out = r.exec(
        cargo_bin!("aigit-github"),
        &r.root,
        args,
        &[
            ("AIGIT_EXE", r.bin_dir.join("aigit").to_str().unwrap()),
            ("PATH", &format!("{}:/usr/bin:/bin", r.bin_dir.display())),
        ],
        input.as_deref().map(str::as_bytes),
    );
    assert_eq!(out.code, code, "{out:?}");
    assert!(out.json.is_object(), "{out:?}");
    out.json
}

fn cli(r: &TestRepo, args: &[&str], code: i32) -> Value {
    let mut full = vec!["-C", "repo", "--json"];
    full.extend(args);
    run(r, &full, None, code)
}

#[test]
fn setup_and_uninstall_preserve_the_local_format() {
    let r = repo();
    fs::write(r.bin_dir.join("missing"), "").unwrap();
    let args = [
        "setup",
        "Org/Repo",
        "--remote",
        "upstream",
        "--create",
        "--protect",
        "--check",
        "z",
        "--check",
        "a",
        "--check",
        "z",
        "--app-id",
        "17",
    ];
    let mut dry = args.to_vec();
    dry.push("-n");
    let mut expected = json!({"ok":true,"dry_run":true,"changed":false,"login":"owner",
        "repository":"Org/Repo","create":true,"create_ruleset":true,"add_remote":true,
        "branch":"main","main_only":false,"checks":["a","z"],
        "actions":[["multi","install","upstream","--json","--no-drafts"]],"sync":null});
    assert_eq!(cli(&r, &dry, 0), expected);
    assert!(!r.bin_dir.join("multi").exists());
    assert!(!r.bin_dir.join("create").exists());
    assert_eq!(r.git_try(&r.repo, &["config", "--get", KEY]).code, 1);
    expected["dry_run"] = json!(false);
    expected["changed"] = json!(true);
    expected["sync"] = json!({"ok":true,"changed":false,"extra":42});
    assert_eq!(cli(&r, &args, 0), expected);
    assert_eq!(
        fs::read_to_string(r.bin_dir.join("multi")).unwrap(),
        "init --json\nmulti install upstream --json --no-drafts\n"
    );
    assert_eq!(
        fs::read_to_string(r.bin_dir.join("create")).unwrap(),
        r#"{"name":"Repo","private":true}"#
    );
    assert_eq!(
        r.git(&r.repo, &["config", "--local", KEY]),
        r#"{"repo":"Org/Repo","remote":"upstream","branch":"main","checks":["a","z"],"app_id":17}"#
    );
    assert_eq!(r.git(&r.repo, &["config", "--local", CHECK]), "v1:github");
    assert_eq!(
        r.git(&r.repo, &["config", "remote.upstream.url"]),
        "https://github.com/Org/Repo.git"
    );
    let rules: Value = serde_json::from_slice(&fs::read(r.bin_dir.join("rules")).unwrap()).unwrap();
    assert_eq!(
        rules,
        json!({"name":"aigit main","target":"branch","enforcement":"active","bypass_actors":[],
        "conditions":{"ref_name":{"include":["refs/heads/main"],"exclude":[]}},
        "rules":[{"type":"deletion"},{"type":"non_fast_forward"},{"type":"required_status_checks","parameters":{
            "strict_required_status_checks_policy":true,"do_not_enforce_on_create":false,
            "required_status_checks":[{"context":"a","integration_id":17},{"context":"z","integration_id":17}]}}]})
    );
    assert_eq!(
        cli(&r, &["uninstall", "--dry-run"], 0),
        json!({"ok":true,"changed":false,"dry_run":true})
    );
    assert_eq!(r.git(&r.repo, &["config", CHECK]), "v1:github");
    assert_eq!(
        cli(&r, &["uninstall"], 0),
        json!({"ok":true,"changed":true,"dry_run":false})
    );
    assert_eq!(r.git_try(&r.repo, &["config", "--get", KEY]).code, 1);
    assert_eq!(r.git_try(&r.repo, &["config", "--get", CHECK]).code, 1);
    assert_eq!(cli(&r, &["uninstall"], 0)["changed"], false);
}

fn bind(r: &TestRepo) {
    r.git(&r.repo,&["config",KEY,r#"{"repo":"Org/Repo","remote":"origin","branch":"main","checks":["ci","lint"],"app_id":17}"#]);
    r.git(
        &r.repo,
        &["config", "remote.origin.url", "git@github.com:org/repo.git"],
    );
    r.git(
        &r.repo,
        &[
            "config",
            "remote.origin.pushurl",
            "ssh://git@github.com/Org/Repo/",
        ],
    );
}

#[test]
fn status_and_hidden_protocol_use_the_same_latest_checks() {
    let r = repo();
    bind(&r);
    let mut request = json!({"protocol":1,"op":"check","commit":SHA,"remote":"origin","branch":"main","published":false});
    let facts = |body: Value, code| {
        run(
            &r,
            &["multi-facts", "-C", "repo", "--json"],
            Some(body),
            code,
        )
    };
    assert_eq!(
        run(&r, &["multi-facts", "-C", "repo"], Some(request.clone()), 0),
        facts(request.clone(), 0)
    );
    assert_eq!(
        facts(request.clone(), 0),
        json!({"ok":true,"protocol":1,"op":"check","result":{"commit":SHA,"decision":"publish","detail":"等待 GitHub 创建检查"}})
    );
    assert!(!r.bin_dir.join("calls").exists());
    request["published"] = json!(true);
    let check = |id: u64, app, conclusion| json!({"id":id,"app":{"id":app},"name":"ci","head_sha":SHA,"status":"completed","conclusion":conclusion,"html_url":"url"});
    let pages = json!([{"check_runs":[check(1,17,"success"),check(99,1,"success")]},{"check_runs":[check(9007199254740993,17,"failure"),check(3,17,"success")]}]);
    fs::write(r.bin_dir.join("runs"), pages.to_string()).unwrap();
    fs::write(r.bin_dir.join("state"),json!({"ok":true,"check":{"provider":"github","remote":"origin","decision":"pending","commit":SHA}}).to_string()).unwrap();
    let result = json!({"commit":SHA,"decision":"failed","detail":"未通过 ci","checks":[
        {"id":9007199254740993u64,"name":"ci","app_id":17,"status":"completed","conclusion":"failure","url":"url"},
        {"id":null,"name":"lint","app_id":null,"status":null,"conclusion":null,"url":null}]});
    assert_eq!(
        facts(request.clone(), 0),
        json!({"ok":true,"protocol":1,"op":"check","result":result})
    );
    let status =
        json!({"ok":true,"repository":"Org/Repo","branch":"main","commit":SHA,"result":result});
    assert_eq!(cli(&r, &["status"], 0), status);
    assert_eq!(cli(&r, &["status", SHA], 0), status);
    request["protocol"] = json!(2);
    assert_eq!(facts(request.clone(), 1)["error"], "protocol");
    request.as_object_mut().unwrap().remove("published");
    assert_eq!(facts(request, 1)["error"], "json");
    r.git(
        &r.repo,
        &[
            "config",
            "--add",
            "remote.origin.pushurl",
            "https://github.com/wrong/repo",
        ],
    );
    assert_eq!(cli(&r, &["status", SHA], 1)["error"], "remote");
}

#[test]
fn arguments_and_missing_settings() {
    let r = repo();
    assert_eq!(
        cli(&r, &["status"], 1),
        json!({"ok":false,"error":"config","message":"请先运行 aigit github setup","data":null})
    );
    for args in [
        &["setup"][..],
        &["setup", "Org/Repo", "--app-id", "1"],
        &["status", "--create"],
        &["uninstall", "extra"],
        &["setup", "Org/Repo", "--check", "ci", "--app-id", "-1"],
    ] {
        assert_eq!(cli(&r, args, 2)["error"], "usage");
    }
    for name in ["no-slash", "../bad", "a/b/c", "a/中文"] {
        assert_eq!(cli(&r, &["setup", name], 1)["error"], "usage");
    }
    assert_eq!(
        cli(&r, &["setup", "Org/Repo", "--remote", "bad name"], 1)["error"],
        "remote"
    );
    assert_eq!(
        cli(&r, &["setup", "Org/Repo", "--check", " "], 1)["error"],
        "usage"
    );
    let preview = cli(&r, &["setup", "Org/Repo", "--drafts", "-n"], 0);
    assert_eq!(
        preview["actions"],
        json!([["multi", "install", "origin", "--json", "--drafts"]])
    );
    assert_eq!(preview["checks"], json!([]));
    bind(&r);
    assert_eq!(cli(&r, &["status", "abc"], 1)["error"], "usage");
    r.git(
        &r.repo,
        &[
            "config",
            KEY,
            r#"{"repo":"Org/Repo","remote":"origin","branch":"main","checks":[]}"#,
        ],
    );
    assert_eq!(cli(&r, &["status"], 1)["error"], "no_main");
    assert_eq!(cli(&r, &["status", "abc"], 0)["result"], Value::Null);
}
