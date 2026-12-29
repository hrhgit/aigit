use super::initialized;
use crate::common;
use aigit_plugin_kit::testing::TestRepo;
use serde_json::{Value, json};
use std::fs;

const SESSION: &str = "019f05d4-7bd4-7612-8e27-487bd87f0e41";
const MOCK: &str = r#"#!/usr/bin/env python3
import sys, json, os
assert sys.argv[1:] == ["app-server"]
def recv(method):
    frame = json.loads(sys.stdin.readline())
    assert frame['method'] == method, frame
    return frame['params']
def send(**value):
    print(json.dumps(value), flush=True)
def notify(method, **params):
    send(method=method, params=params)
recv('initialize')
send(id=1, result={})
recv('initialized')
method = os.environ['METHOD']
thread = recv(method)
if method == 'thread/resume':
    assert thread['threadId'] == os.environ['SESSION']
assert thread['cwd'] == os.getcwd()
assert thread['approvalPolicy'] == 'never'
assert thread['sandbox'] == 'danger-full-access'
assert thread['model'] == 'codex/gpt-6.2-sol'
assert thread['config']['model_reasoning_effort'] == 'xhigh'
assert os.getenv('AIGIT_AGENT') is None
tier = os.getenv('TIER')
assert ('serviceTier' in thread) == (tier is not None)
if tier is not None:
    assert thread['serviceTier'] == ('fast' if tier == 'fast' else None)
session = os.environ['SESSION']
send(id=2, result=dict(thread={'id':session}, model=thread['model'], reasoningEffort='xhigh',
                        serviceTier={'fast':'priority','standard':'default'}.get(tier, os.getenv('INHERITED_TIER')),
                        approvalPolicy='never',
                        sandbox={'type':'dangerFullAccess'}))
turn = recv('turn/start')
assert turn['threadId'] == session
assert turn['input'] == [{'type':'text','text':'--literal "message"'}]
assert turn['model'] == thread['model'] and turn['effort'] == 'xhigh'
assert ('serviceTier' in turn) == (tier is not None)
assert turn.get('serviceTier') == thread.get('serviceTier')
if os.getenv('AIGIT_CARD_ID'):
    assert json.loads(open('notifications').readline())['confirmed'] is False
send(id=3, result=dict(turn={'id':'new-turn','status':'inProgress'}))
notify('item/completed', threadId=session, turnId='old-turn', item={'type':'agentMessage','text':'old'})
notify('item/completed', threadId=session, turnId='new-turn', item={'type':'userMessage'})
if os.getenv('EXECUTED'):
    notify('item/completed', threadId=session, turnId='new-turn', item={'type':'agentMessage','text':'progress'})
if os.getenv('FAILURE'):
    error={'codexErrorInfo':os.environ['FAILURE'],'message':'irrelevant'}
    if os.environ['FAILURE'] == '403':
        error['codexErrorInfo'] = {'httpConnectionFailed':{'httpStatusCode':403}}
    notify('error', threadId=session, turnId='new-turn', error=error, willRetry=False)
    import time
    time.sleep(0.05)
    open('finished','w').close()
    notify('turn/completed', threadId=session, turn={'id':'new-turn','status':'failed','error':error})
else:
    if os.getenv('WAIT'):
        open('started','w').write(str(os.getpid()))
        sys.stdin.read()
        sys.exit(0)
    if not os.getenv('EMPTY'):
        notify('item/completed', threadId=session, turnId='new-turn', item={'type':'agentMessage','text':'actual reply'})
    notify('turn/completed', threadId=session, turn={'id':'new-turn','status':'completed'})
"#;

fn setup() -> TestRepo {
    let mut repo = initialized();
    let adapter = repo.link_bin(common::codex_bin(), "aigit-agent-codex");
    crate::host_extensions::register(&repo, "codex", &adapter);
    repo.write_exec(repo.bin_dir.join("codex"), MOCK);
    repo.write_exec(
        repo.bin_dir.join("aigit-card"),
        r#"#!/bin/sh
set -eu
test "$1 $2" = 'launched --json'
test "$AIGIT_CARD_ID $AIGIT_CARD_EXECUTION" = 'card-id attempt-id'
cat >> notifications
printf '{"ok":true}
'
"#,
    );
    repo.set_env("SESSION", SESSION);
    repo.set_env("AIGIT_AGENT", "codex/outer");
    repo
}

fn run(repo: &TestRepo, resume: bool, speed: Option<&str>) -> aigit_plugin_kit::testing::RunOut {
    let mut args = vec![
        "agent",
        "start",
        "codex",
        "--unattended",
        "--model",
        "codex/gpt-6.2-sol",
        "--effort",
        "xhigh",
        "--prompt",
        r#"--literal "message""#,
    ];
    if resume {
        args.extend(["--resume", SESSION]);
    }
    if let Some(speed) = speed {
        args.extend(["--speed", speed]);
    }
    let method = if resume {
        "thread/resume"
    } else {
        "thread/start"
    };
    let mut envs = vec![
        ("METHOD", method),
        ("AIGIT_CARD_ID", "card-id"),
        ("AIGIT_CARD_EXECUTION", "attempt-id"),
    ];
    if let Some(speed) = speed {
        envs.push(("TIER", speed));
    }
    repo.aigit_plain(&repo.repo, &args, &envs, None)
}

fn notifications(repo: &TestRepo) -> Vec<Value> {
    fs::read_to_string(repo.repo.join("notifications"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn new_and_resume_report_the_native_session_before_confirming_the_turn() {
    for (resume, speed) in [
        (false, Some("fast")),
        (true, Some("standard")),
        (true, None),
    ] {
        let repo = setup();
        let out = run(&repo, resume, speed);
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.out.trim(), "actual reply");
        let reports = notifications(&repo);
        assert_eq!(reports.len(), 2, "{reports:?}");
        assert_eq!(reports[0]["session"], SESSION);
        assert_eq!(reports[0]["confirmed"], false);
        assert_eq!(
            reports[1],
            json!({"protocol":1,"host":"codex","session":SESSION,
            "model":"codex/gpt-6.2-sol","speed":speed.unwrap_or("standard"),"effort":"xhigh","confirmed":true})
        );
    }
}

#[test]
fn fast_denial_reports_a_code_without_confirming_the_turn() {
    let mut repo = setup();
    repo.set_env("FAILURE", "service_tier_not_allowed");
    let out = run(&repo, true, Some("fast"));
    assert_ne!(out.code, 0, "{out:?}");
    assert!(repo.repo.join("finished").exists());
    let reports = notifications(&repo);
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert_eq!(reports[1]["confirmed"], false);
    assert_eq!(reports[1]["error"], "service_tier_not_allowed");
}

#[test]
fn a_forbidden_fast_request_is_reported_only_before_execution() {
    for (speed, inherited, error) in [
        (Some("fast"), None, Some("fast_request_forbidden")),
        (None, Some("priority"), Some("fast_request_forbidden")),
        (Some("standard"), None, None),
    ] {
        let mut repo = setup();
        repo.set_env("FAILURE", "403");
        if let Some(tier) = inherited {
            repo.set_env("INHERITED_TIER", tier);
        }
        let out = run(&repo, true, speed);
        assert_ne!(out.code, 0, "{out:?}");
        let reports = notifications(&repo);
        assert!(reports.iter().all(|r| r["confirmed"] == false));
        if let Some(error) = error {
            assert_eq!(reports.last().unwrap()["error"], error);
        } else {
            assert_eq!(reports.len(), 1);
        }
    }
}

#[test]
fn a_later_forbidden_response_does_not_replace_confirmed_launch_facts() {
    let mut repo = setup();
    repo.set_env("FAILURE", "403");
    repo.set_env("EXECUTED", "1");
    let out = run(&repo, true, Some("fast"));
    assert_ne!(out.code, 0, "{out:?}");
    let reports = notifications(&repo);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[1]["confirmed"], true);
    assert!(reports[1]["error"].is_null());
}

#[test]
fn completing_an_empty_turn_does_not_confirm_execution() {
    let mut repo = setup();
    repo.set_env("EMPTY", "1");
    let out = run(&repo, false, Some("standard"));
    assert_eq!(out.code, 0, "{out:?}");
    let reports = notifications(&repo);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0]["confirmed"], false);
}

#[test]
fn standalone_launch_works_without_the_card_plugin() {
    let repo = setup();
    fs::remove_file(repo.bin_dir.join("aigit-card")).unwrap();
    let out = repo.aigit_plain(
        &repo.repo,
        &[
            "agent",
            "start",
            "codex",
            "--unattended",
            "--model",
            "codex/gpt-6.2-sol",
            "--effort",
            "xhigh",
            "--speed",
            "standard",
            "--prompt",
            r#"--literal "message""#,
        ],
        &[("METHOD", "thread/start"), ("TIER", "standard")],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.out.trim(), "actual reply");
    assert!(!repo.repo.join("notifications").exists());
}

#[test]
fn stop_terminates_the_app_server_with_the_dispatch_group() {
    use aigit_plugin_kit::platform::{ProcessGroupChild, is_process_alive};
    use std::time::{Duration, Instant};

    let repo = setup();
    let mut cmd = repo.command(&repo.aigit, &repo.repo);
    cmd.args([
        "agent",
        "start",
        "codex",
        "--unattended",
        "--model",
        "codex/gpt-6.2-sol",
        "--effort",
        "xhigh",
        "--speed",
        "standard",
        "--prompt",
        r#"--literal "message""#,
    ])
    .env("METHOD", "thread/start")
    .env("TIER", "standard")
    .env("WAIT", "1");
    let mut child = ProcessGroupChild::spawn(&mut cmd).unwrap();
    let marker = repo.repo.join("started");
    let until = Instant::now() + Duration::from_secs(15);
    while !marker.exists() && child.try_wait().unwrap().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    child.finish(Duration::from_secs(1)).unwrap();
    let pid = fs::read_to_string(marker).unwrap().parse().unwrap();
    assert!(!is_process_alive(pid), "app-server remained alive");
}
