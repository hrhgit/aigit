//! 用假宿主跑真的 aigit、aigit-card、aigit-agent 和 aigit-dispatch。
#![cfg(unix)]

#[path = "dispatch/append.rs"]
mod append;
#[path = "dispatch/batch.rs"]
mod batch;
#[path = "dispatch/peer.rs"]
mod peer;
#[path = "dispatch/quota.rs"]
mod quota;
#[path = "dispatch/steer.rs"]
mod steer;
#[path = "dispatch/switch.rs"]
mod switch;
#[path = "dispatch/trigger.rs"]
mod trigger;

use aigit_test_kit::{RunOut, TestRepo, build_bin, wait_for, wait_for_ok};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn dispatch_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-dispatch")
}

/// 适配器把请求记下来，让 `native` 按模型名决定怎么干活。`$3` 是续开的会话，新开时是空的，
/// `$4` 是提示里写的卡号。它不答 `current-session`，和只接了基本接口的外部宿主一样。
/// `begin` 照真宿主的样子报告请求开头，会话号就从那里来。
const HOST: &str = r#"#!/bin/sh
case "$1" in
metadata)
  [ -e "$0.models" ] && list=true || list=false
  printf '{"version":1,"id":"demo","session_launch":true,"unattended_launch":true,"session_recent":true,"model_list":%s}\n' $list ;;
recent) cat >/dev/null; echo '{"version":1,"id":"demo","ok":true,"said":[{"at":5,"who":"agent","text":"在看"}]}' ;;
models) cat "$0.models" ;;
launch)
  read -r line
  printf '%s\n' "$line" >> "$0.requests"
  # 请求是单行紧凑 JSON，测试模型和会话号都不含引号。缺字段或 null 时传空串。
  model= session=
  case "$line" in
    *'"model":"'*)
      model=${line##*'"model":"'}
      model=${model%%'"'*} ;;
  esac
  case "$line" in
    *'"session":"'*)
      session=${line##*'"session":"'}
      session=${session%%'"'*} ;;
  esac
  card=$(printf '%s' "$line" | sed -n 's/.*aigit card done \([0-9a-f]\{8\}\) .*/\1/p')
  printf '{"version":1,"id":"demo","ok":true,"plan":{"program":"%s","args":["native","%s","%s","%s"]}}\n' "$0" "$model" "$session" "$card" ;;
native)
  begin() {
    printf '{"version":1,"event":{"host":"demo","moment":"turn_start","session":"%s"},"replies":{"context":true}}\n' "${1:-s$$}" |
      aigit-agent host hook demo "$0"
  }
  echo "agent=[$AIGIT_AGENT]"
  case "$2" in
  switch) begin "$3"
    printf '{"protocol":1,"host":"demo","session":"s%s","confirmed":false}\n' "$$" | aigit card launched --json || exit 1
    echo saved > kept.txt; aigit card stop "$4" --blocked 等切换 ;;
  switched|refused|inherited_forbidden)
    [ "$AIGIT_CARD_ID" = "$4" ] && [ -n "$3" ] && [ -f kept.txt ] || exit 1
    error=
    case "$2" in
      refused) error=service_tier_not_allowed ;;
      inherited_forbidden) error=fast_request_forbidden ;;
    esac
    if [ -n "$error" ]; then
      printf '{"protocol":1,"host":"demo","session":"%s","speed":"fast","confirmed":false,"error":"%s"}\n' "$3" "$error" | aigit card launched --json
      exit 1
    fi
    printf '{"protocol":1,"host":"demo","session":"%s","model":"switched","effort":"xhigh","speed":"standard","confirmed":true}\n' "$3" | aigit card launched --json || exit 1
    aigit land -m saved; aigit card done "$4" --result 完成 ;;
  writes) echo done > made.txt; aigit land -m made; aigit card done "$4" --result 写好了 ;;
  finds) only-here && aigit card done "$4" --result 找到了 ;;
  waits) while [ ! -e "$0.go" ]; do sleep 0.05; done; aigit card done "$4" --result 等完了 ;;
  slow) begin "$3"; : > "$0.up"; while [ ! -e "$0.go" ]; do sleep 0.05; done; aigit card done "$4" --result 做完了 ;;
  quiet) aigit card done "$4" --result 完成 ;;
  clashes) begin "$3"
    if [ -z "$3" ]; then
      echo mine > a.txt; aigit publish; aigit card done "$4" --result 第一轮
      (cd "$LAB_REPO" && echo theirs > a.txt && aigit land -m theirs)
    else
      aigit merge; echo both > a.txt; aigit land -m both; aigit card done "$4" --result 解好了
    fi ;;
  flaky) begin "$3"; [ -n "$3" ] || { echo 断网了; exit 1; }; aigit card done "$4" --result 续跑完成 ;;
  mail|"") begin "$3"; aigit card done "$4" --result 收到 ;;
  late) begin "$3"
    aigit card done "$4" --result 收到
    printf '{"version":1,"event":{"host":"demo","moment":"session_end","session":"%s"},"replies":{}}\n' "${3:-s$$}" |
      aigit-agent host hook demo "$0" ;;
  leads) begin "$3"
    [ -n "$3" ] || aigit card new --goal 分出去的 --to demo --model waits --effort high --by "demo/s$$"
    aigit card done "$4" --result "第${3:+二}轮"
    printf '{"version":1,"event":{"host":"demo","moment":"session_end","session":"%s"},"replies":{}}\n' "${3:-s$$}" |
      aigit-agent host hook demo "$0" ;;
  dirty_no_result) begin "$3"; echo mine > left.txt; echo 无法再做 ;;
  stale_result) begin "$3"
    if [ -z "$3" ]; then echo mine > left.txt; aigit card done "$4" --result 第一轮
    else aigit land -m next; echo 第二轮未写结果; fi ;;
  edited_result) begin "$3"
    if [ -z "$3" ]; then
      echo mine > left.txt; aigit card done "$4" --result 旧计划的结果
      AIGIT_AGENT=codex/boss aigit card edit "$4" --goal 新目标 --json > "$0.edit"
    else aigit land -m next; echo 第二轮未写结果; fi ;;
  stubborn) begin "$3"; echo mine > left.txt; aigit card done "$4" --result 没管落地 ;;
  interrupt) begin "$3"
    if [ -z "$3" ]; then
      echo "s$$" > kept.txt
      echo $$ > "$0.up"
      while [ ! -e "$0.go" ]; do sleep 1; done
      exit 1
    fi
    [ "$(cat kept.txt)" = "$3" ] || exit 1
    if kill -0 "$(cat "$0.up")" 2>/dev/null; then exit 1; fi
    aigit land -m kept && aigit card done "$4" --result 收到 ;;
  killed) begin "$3"
    if [ -z "$3" ]; then : > "$0.up"; while [ ! -e "$0.go" ]; do sleep 0.05; done
    else aigit card done "$4" --result 续上了; fi ;;
  runsout) begin "$3"
    [ -e "$0.go" ] || { echo 没有额度了; exit 1; }
    aigit card done "$4" --result 有额度了 ;;
  blocked) begin "$3"
    if [ -z "$3" ]; then aigit card stop "$4" --blocked 等决定
    else aigit card done "$4" --result 已解决; fi ;;
  depends) begin "$3"
    if [ -z "$3" ]; then aigit card edit "$4" --after "$(cat "$0.after")"
    else aigit card done "$4" --result 接着完成; fi ;;
  silent) begin "$3"
    if [ -z "$3" ]; then echo 缺权限，没法做
    else aigit card done "$4" --result 有权限了; fi ;;
  silent_reply)
    printf '{"version":1,"event":{"host":"demo","moment":"session_start","session":"%s"},"replies":{}}\n' "${3:-s$$}" |
      aigit-agent host hook demo "$0"
    begin "$3"
    printf '{"version":1,"event":{"host":"demo","moment":"turn_end","session":"%s","turn_end":{"reply":"最后一句：缺权限没法继续"}},"replies":{}}\n' "${3:-s$$}" |
      aigit-agent host hook demo "$0" ;;
  breaks) echo 没有额度了; exit 3 ;;
  same_second) begin "$3"
    # 把请求记录的时间钉住，前后两轮的记录逐字相同，等同于落在同一秒。
    # `turns --since` 按文件修改时间跳过旧文件，修改时间也要钉到同样靠后。
    for f in "$LAB_REPO"/.git/aigit/agent/turns/*; do
      sed 's/"at":[0-9]*/"at":4000000000/g' "$f" > "$0.turns" && cat "$0.turns" > "$f" &&
        touch -t 209610020000 "$f"
    done
    echo 没有额度了; exit 1 ;;
  esac ;;
esac
"#;

struct Lab {
    repo: TestRepo,
    host: std::path::PathBuf,
}

impl Lab {
    fn new(name: &str) -> Self {
        let mut repo = TestRepo::new("dispatch", name, dispatch_bin());
        // 只读程序共用，替身脚本先移走本仓库的链接再写，不能原地改程序。
        repo.link_bin(&repo.aigit, "aigit");
        for package in ["aigit-card", "aigit-agent"] {
            repo.link_bin(
                build_bin(Path::new(dispatch_bin()), package, package),
                package,
            );
        }
        repo.link_bin(dispatch_bin(), "aigit-dispatch");
        repo.set_env("AIGIT_NO_RUNNER", "0");
        let main = repo.repo.to_string_lossy().into_owned();
        repo.set_env("LAB_REPO", &main);
        repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
        repo.init_aigit();
        let host = repo.bin_dir.join("aigit-agent-demo");
        repo.write_exec(&host, HOST);
        repo.config("aigit-agent.host.demo.path", host.to_str().unwrap());
        let root = repo.root.join("cards");
        repo.config("aigit-dispatch.root", root.to_str().unwrap());
        Self { repo, host }
    }

    fn card(&self, args: &[&str]) -> RunOut {
        self.card_at(&self.repo.repo, args)
    }

    fn card_at(&self, cwd: &Path, args: &[&str]) -> RunOut {
        let args = [&["card"][..], args].concat();
        let env = [("AIGIT_AGENT", "codex/boss")];
        self.repo.aigit_raw(cwd, &args, &env, None)
    }

    fn send(&self, model: &str, more: &[&str]) -> String {
        let base = ["new", "--goal", model, "--to", "demo", "--model", model];
        let out = self.card(&[&base[..], &["--effort", "high"], more].concat());
        assert_eq!(out.code, 0, "{out:?}");
        out.json["card"]["id"].as_str().unwrap().into()
    }

    fn show(&self, id: &str) -> Value {
        self.card(&["show", id]).json["card"].clone()
    }

    fn wait(&self, id: &str, state: &str) -> Value {
        self.wait_matching(id, state, |_| true)
    }

    // 收场时可能先写完成状态，再从请求记录补上会话号。
    fn done_with_agent(&self, id: &str) -> Value {
        self.wait_matching(id, "done", |card| card["agent"].is_string())
    }

    fn wait_matching(&self, id: &str, state: &str, ready: impl Fn(&Value) -> bool) -> Value {
        wait_for_ok(&format!("{id} 变成 {state}"), || {
            let card = self.show(id);
            assert!(card["reason"] != "failed" || state == "failed", "{card}");
            let reached = match state {
                "done" => card["state"] == "closed" && card["reason"] == "done",
                "failed" | "blocked" => card["state"] == "paused" && card["reason"] == state,
                _ => card["state"] == state,
            };
            if reached && ready(&card) {
                Ok(card)
            } else {
                Err(card)
            }
        })
    }

    fn requests(&self) -> Vec<Value> {
        fs::read_to_string(format!("{}.requests", self.host.display()))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn a_published_card_starts_the_named_agent_and_ends_with_its_result() {
    let lab = Lab::new("run");
    let refused = lab.card(&[
        "new", "--goal", "x", "--to", "demo", "--model", "m", "--effort", "high",
    ]);
    assert_eq!(refused.json["error"], "no_dispatcher", "{refused:?}");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let partial = lab.card(&["new", "--goal", "x", "--to", "demo", "--effort", "high"]);
    assert_eq!(partial.json["error"], "usage", "{partial:?}");

    let mine = lab.card(&["new", "--goal", "我自己的"]).json["card"]["id"].clone();
    let id = lab.send(
        "writes",
        &[
            "--file",
            "made.txt",
            "--bound",
            "不推送",
            "--bound",
            "不改内核",
        ],
    );
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "写好了");
    assert_eq!(card["by"], "codex/boss");
    assert_eq!(card["actual"], json!(["made.txt"]), "{card}");
    assert_eq!(card["landed"].as_array().unwrap().len(), 1, "{card}");
    assert_eq!(card["live_landings"], card["landed"]);
    assert_eq!(lab.repo.on_main("made.txt"), "done");
    assert_eq!(lab.show(mine.as_str().unwrap())["state"], "active");

    let request = &lab.requests()[0];
    assert_eq!(request["model"], "writes");
    assert_eq!(request["effort"], "high");
    assert_eq!(request["unattended"], true);
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains(&id) && prompt.contains("made.txt"));
    assert!(prompt.contains("--blocked"), "{prompt}");
    assert!(prompt.contains("- 不推送\n- 不改内核"), "{prompt}");
    assert_eq!(card["bounds"], json!(["不推送", "不改内核"]));
    // 发卡会话的身份不能带给干活的。
    let log = fs::read_to_string(card["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("agent=[]"), "{log}");
}

#[test]
fn a_machine_message_starts_one_fresh_session_per_key_in_a_free_directory() {
    let lab = Lab::new("new-message");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let previous = lab.send("mail", &[]);
    lab.wait(&previous, "done");
    for key in ["machine:1", "machine:2"] {
        let args = [
            "follow-up",
            "--agent",
            "demo",
            "--key",
            key,
            "--text",
            "检查新消息",
        ];
        let sent = lab.card(&args);
        let id = sent.json["card"]
            .as_str()
            .unwrap_or_else(|| panic!("{sent:?}"));
        assert_eq!(lab.card(&args).json["card"], id);
        let card = lab.wait(id, "done");
        assert_eq!(card["message"], key);
        assert!(!card["dir"].as_str().unwrap().is_empty());
        assert_eq!(lab.card(&args).json["card"], id);
    }
    let requests = lab.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    for request in &requests[1..] {
        assert!(request["session"].is_null(), "{request}");
        assert!(request["model"].is_null());
        assert!(request["effort"].is_null());
        assert!(request["prompt"].as_str().unwrap().contains("检查新消息"));
    }
}

#[test]
fn a_late_message_resumes_only_the_dispatched_session_once() {
    let lab = Lab::new("mail");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("mail", &[]);
    let card = lab.done_with_agent(&first);
    let agent = card["agent"].as_str().unwrap_or_else(|| panic!("{card}"));
    let held =
        aigit_plugin_kit::fsutil::lock_exclusive(&lab.repo.data_dir().join("dispatch/slot-1.lock"))
            .unwrap();
    let args = [
        "follow-up",
        "--agent",
        agent,
        "--key",
        "mail:1",
        "--text",
        "接着检查",
    ];
    let next = lab.card(&args);
    assert_eq!(next.code, 0, "{next:?}");
    let id = next.json["card"].as_str().unwrap();
    let log = lab.repo.data_dir().join(format!("dispatch/{id}.log"));
    wait_for("第一次派工已返回", || {
        log.with_extension("lock").exists()
            && !aigit_plugin_kit::fsutil::probe_lock_busy(&log.with_extension("lock")).unwrap()
    });
    assert_eq!(lab.show(id)["state"], "waiting");
    drop(held);
    lab.card(&["_tick"]);
    assert_eq!(lab.wait(id, "done")["dir"], card["dir"]);
    assert_eq!(lab.card(&args).json["card"], id);
    let none = lab.card(&[
        "follow-up",
        "--agent",
        "codex/boss",
        "--key",
        "mail:2",
        "--text",
        "hello",
    ]);
    assert!(none.json["card"].is_null(), "{none:?}");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[1]["session"], agent.split_once('/').unwrap().1);
    assert!(requests[1]["prompt"].as_str().unwrap().contains("接着检查"));
}

#[test]
fn a_todo_after_session_end_reaches_the_original_dispatched_agent() {
    let lab = Lab::new("late-tell");
    lab.repo.aigit(&lab.repo.repo, &["card", "install"]);
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("late", &[]);
    let card = lab.done_with_agent(&first);
    let dir = Path::new(card["dir"].as_str().unwrap());
    let session = card["agent"].as_str().unwrap().split_once('/').unwrap().1;
    let args = [
        "agent",
        "tell",
        "--to",
        session,
        "--key",
        "late",
        "--todo",
        "--text",
        "再查一遍",
    ];
    let told = lab.repo.aigit(dir, &args);
    assert_eq!(told["ok"], true, "{told}");
    wait_for("续开原会话", || lab.requests().len() == 2);
    let requests = lab.requests();
    assert_eq!(requests[1]["session"], session);
    assert!(requests[1]["prompt"].as_str().unwrap().contains("再查一遍"));
    lab.card(&["_tick"]);
    assert_eq!(lab.requests().len(), 2);
}

#[test]
fn cards_run_side_by_side_and_reuse_free_directories() {
    let lab = Lab::new("slots");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let ids = [lab.send("waits", &[]), lab.send("waits", &[])];
    let dirs = ids
        .each_ref()
        .map(|id| lab.wait(id, "active")["dir"].clone());
    assert_ne!(dirs[0], dirs[1]);
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["running"].as_array().unwrap().len(), 2, "{status}");
    assert_eq!(status["interrupted"], json!([]));

    // 等两张都做完才开工。
    let after = lab.send("quiet", &["--after", &ids[0], "--after", &ids[1]]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    for id in &ids {
        lab.wait(id, "done");
    }
    let third = lab.wait(&after, "done");
    assert!(dirs.contains(&third["dir"]), "{third}");
    assert_eq!(lab.requests().len(), 3);
}

#[test]
fn a_service_without_the_user_path_still_finds_the_agent() {
    let lab = Lab::new("path");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let tools = lab.repo.root.join("tools");
    fs::create_dir(&tools).unwrap();
    lab.repo
        .write_exec(tools.join("only-here"), "#!/bin/sh\necho 找到了\n");
    let path = format!("{}:/usr/bin:/bin", tools.display());
    lab.repo.config("aigit-dispatch.path", &path);
    // A service can repeat the installation without the user's tool directory.
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("finds", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["state"], "closed");
    let log = fs::read_to_string(card["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("找到了"), "{log}");
}

#[test]
fn a_broken_run_is_reported_and_holds_back_what_waits_for_it() {
    let lab = Lab::new("fail");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("breaks", &[]);
    let waiting = lab.send("quiet", &["--after", &id]);
    let card = lab.wait(&id, "failed");
    let result = card["result"].as_str().unwrap();
    assert!(
        result.contains("没有额度了") && result.contains(".log"),
        "{card}"
    );
    assert_eq!(lab.show(&waiting)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    lab.repo.aigit(&lab.repo.repo, &["dispatch", "uninstall"]);
    assert_eq!(
        lab.card(&["edit", &waiting, "--model", "m"]).json["error"],
        "no_dispatcher"
    );
    assert_eq!(
        lab.card(&["drop", &waiting]).json["card"]["reason"],
        "dropped"
    );
}

/// agent 已经退出，改动却和主干撞上了：给原来的会话发后续消息，落了地才算做完。
#[test]
fn a_conflict_after_the_agent_left_goes_back_to_the_same_session() {
    let lab = Lab::new("clash");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("clashes", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "解好了", "{card}");
    assert_eq!(lab.repo.on_main("a.txt"), "both");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[0]["session"].is_null() && requests[1]["session"].is_string());
    let prompt = requests[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("a.txt") && prompt.contains(&id), "{prompt}");
}

#[test]
fn a_crashed_agent_is_retried_and_unlanded_work_is_never_called_done() {
    let lab = Lab::new("retry");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    lab.repo.config("aigit-dispatch.retry", "0,0");
    let id = lab.send("flaky", &[]);
    lab.wait(&id, "done");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1]["prompt"].as_str().unwrap().contains("断网了"));

    let id = lab.send("stubborn", &[]);
    let card = lab.wait(&id, "failed");
    let result = card["result"].as_str().unwrap();
    assert!(
        result.starts_with("没管落地") && result.contains("没有落到主干"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 5);
    // 留着没落地改动的目录不给别的卡用。
    let next = lab.send("quiet", &[]);
    assert_ne!(lab.wait(&next, "done")["dir"], card["dir"]);
}

#[test]
fn git_dir_dispatch_status_answers() {
    let lab = Lab::new("git-status");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let git = lab.repo.repo.join(".git");
    let status = lab.repo.aigit(&git, &["dispatch", "status", "--json"]);
    assert_eq!(status["ok"], true);
    assert_eq!(status["installed"], true);
}

#[test]
fn git_dir_drop_still_notifies_the_sender_with_an_inherited_agent() {
    let lab = Lab::new("git-drop");
    let repo = &lab.repo.repo;
    lab.repo.aigit(repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    let id = lab.send("mail", &["--after", first.as_str().unwrap()]);
    let out = lab.card_at(&repo.join(".git"), &["drop", &id]);
    assert_eq!(out.code, 0, "{out:?}");
    let status = lab.repo.aigit(repo, &["agent", "status"]);
    assert_eq!(status["held"][0]["key"], format!("card-{id}"));
    assert_eq!(lab.show(first.as_str().unwrap())["state"], "active");
}

#[test]
fn git_dir_tick_starts_a_queued_card() {
    let lab = Lab::new("git-queued");
    let repo = &lab.repo.repo;
    lab.repo.aigit(repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    let id = lab.send("mail", &["--after", first.as_str().unwrap()]);
    // 错过前置任务完成时的通知，只靠后台定时核对开工。
    lab.repo.aigit(repo, &["dispatch", "uninstall"]);
    let done = lab.card(&["done", "--result", "完成"]);
    assert_eq!(done.code, 0, "{done:?}");
    lab.repo.aigit(repo, &["dispatch", "install"]);
    assert_eq!(lab.show(&id)["state"], "waiting");
    assert!(lab.requests().is_empty());

    lab.repo.aigit(&repo.join(".git"), &["card", "_tick"]);
    assert_eq!(lab.wait(&id, "done")["result"], "收到");
    assert_eq!(lab.requests().len(), 1);
}

#[test]
fn an_interrupted_card_is_picked_up_again() {
    let lab = Lab::new("killed");
    check_interrupted_card(&lab, &lab.repo.repo);
}

#[test]
fn git_dir_tick_resumes_an_interrupted_card() {
    let lab = Lab::new("git-killed");
    check_interrupted_card(&lab, &lab.repo.repo.join(".git"));
}

/// 派工进程没了：agent 还在就等它，它也退出了才续上原来的会话。
fn check_interrupted_card(lab: &Lab, cwd: &Path) {
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("killed", &[]);
    let mark = |name: &str| format!("{}.{name}", lab.host.display());
    wait_for("agent 开工", || Path::new(&mark("up")).exists());
    let pattern = format!("aigit-dispatch run {id}");
    let killed = std::process::Command::new("pkill")
        .args(["-9", "-f", &pattern])
        .status()
        .unwrap();
    assert!(killed.success());
    // 没有新卡也没有新请求，定时核对就能接手。
    let poke = || {
        let out = lab.card_at(cwd, &["_tick"]);
        assert_eq!(out.code, 0, "{out:?}");
    };
    poke();
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["running"].as_array().unwrap().len(), 1, "{status}");
    assert_eq!(lab.requests().len(), 1);

    fs::write(mark("go"), "").unwrap();
    wait_for("续上", || {
        poke();
        lab.requests().len() == 2
    });
    let card = lab.wait(&id, "done");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1]["session"].is_string(), "{requests:?}");
    assert!(requests[1]["prompt"].as_str().unwrap().contains("断了"));
    assert!(card["dir"].as_str().unwrap().ends_with("/1"), "{card}");
}

#[test]
fn a_card_with_a_model_the_host_does_not_have_is_not_sent() {
    let lab = Lab::new("models");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let list = |complete: bool| {
        let models = json!([{"model":"writes","efforts":["high"]},{"model":"any","efforts":[]}]);
        let reply = json!({"version":1,"id":"demo","ok":true,
            "list":{"complete":complete,"models":models}});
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

/// 发卡的会话不用守着：能随时看做到哪了，有结果时会被告诉。人发的卡不告诉谁。
#[test]
fn a_failed_result_notification_is_retried_after_the_card_is_closed() {
    let lab = Lab::new("result-retry");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let agent = lab.repo.bin_dir.join("aigit-agent");
    let real = lab.repo.bin_dir.join("real-agent");
    fs::rename(&agent, &real).unwrap();
    lab.repo.write_exec(
        &agent,
        r#"#!/bin/sh
if test "$1" = tell; then
    touch "$0.failed"
    exit 1
fi
exec "$(dirname "$0")/real-agent" "$@"
"#,
    );
    let id = lab.send("breaks", &[]);
    lab.wait(&id, "failed");
    wait_for("首次投递失败", || {
        agent.with_extension("failed").is_file()
    });
    fs::rename(real, agent).unwrap();
    lab.card(&["_tick"]);
    lab.card(&["_tick"]);
    let status = lab
        .repo
        .aigit(&lab.repo.repo, &["agent", "status", "--json"]);
    let notes = status["held"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "{status}");
    assert_eq!(notes[0]["key"], format!("card-{id}"));
}

#[test]
fn the_sender_can_look_in_and_is_told_the_result() {
    let lab = Lab::new("callback");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let told = || {
        let status = lab
            .repo
            .aigit(&lab.repo.repo, &["agent", "status", "--json"]);
        let main = lab.repo.repo.to_str().unwrap();
        let dirs = status["dirs"].as_array().unwrap().clone();
        let held = dirs.into_iter().find(|d| d["dir"] == main);
        held.map_or(vec![], |d| d["held"].as_array().unwrap().clone())
    };
    let id = lab.send("breaks", &["--by", "web"]);
    lab.wait(&id, "failed");
    let id = lab.send("breaks", &[]);
    lab.wait(&id, "failed");
    let watched = lab.send("slow", &[]);
    wait_for("agent 在干活", || {
        Path::new(&format!("{}.up", lab.host.display())).exists()
    });
    let shown = lab.card(&["show", &watched, "--recent", "3"]);
    assert_eq!(shown.json["card"]["recent"][0]["text"], "在看", "{shown:?}");
    wait_for("前一张的结果送到，没做完的不说", || {
        told().len() == 1
    });
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    lab.wait(&watched, "done");
    let mut notes = vec![];
    wait_for("两张卡的结果都送到", || {
        notes = told();
        notes.len() >= 2
    });
    assert_eq!(notes.len(), 2, "{notes:?}");
    let note = notes
        .iter()
        .find(|n| n["key"] == format!("card-{id}"))
        .unwrap();
    assert_eq!(
        (&note["to"]["ids"], &note["todo"]),
        (&json!(["boss"]), &json!(true))
    );
    assert!(
        note["text"].as_str().unwrap().contains("没有额度了"),
        "{note}"
    );

    // 主动取走已经做完的那张，另一张的暂停提醒仍要送。
    let read = lab.card(&["show", &watched, "--ack"]);
    assert_eq!(read.json["card"]["result"], "做完了", "{read:?}");
    assert_eq!(read.json["acknowledged"], true, "{read:?}");
    let remaining = told();
    assert_eq!(remaining.len(), 1, "{remaining:?}");
    assert_eq!(remaining[0]["key"], format!("card-{id}"));
}

/// 派出去的 agent 自己又发了卡就退出。那张卡有结果时，它的会话接着做，不用谁守着。
#[test]
fn a_dispatched_sender_is_brought_back_when_its_own_card_ends() {
    let lab = Lab::new("leads");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.send("leads", &[]);
    let agent = lab.done_with_agent(&first)["agent"].clone();
    let cards = || {
        lab.card(&["ls", "--all"]).json["cards"]
            .as_array()
            .unwrap()
            .clone()
    };
    let child = cards()
        .into_iter()
        .find(|c| c["goal"] == "分出去的")
        .unwrap();
    let child = child["id"].as_str().unwrap().to_owned();
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    lab.wait(&child, "done");
    let again = || {
        let of = |c: &Value| c["agent"] == agent && c["id"] != first.as_str();
        cards().into_iter().filter(of).collect::<Vec<_>>()
    };
    wait_for("发卡的会话接着做完", || {
        again()
            .first()
            .is_some_and(|c| c["state"] == "closed" && c["reason"] == "done")
    });
    for _ in 0..3 {
        let resumed = lab.card(&["_tick"]);
        assert_eq!(resumed.code, 0, "{resumed:?}");
        lab.repo.aigit(&lab.repo.repo, &["agent", "_tick"]);
        let recent = lab.card(&["show", &first, "--recent", "3"]);
        assert_eq!(
            recent.json["card"]["recent"][0]["text"], "在看",
            "{recent:?}"
        );
    }
    assert_eq!(cards().len(), 3, "{:?}", cards());
    assert_eq!(lab.requests().len(), 3, "{:?}", lab.requests());
    let again = again();
    assert_eq!(again.len(), 1, "{again:?}");
    let shown = lab.show(again[0]["id"].as_str().unwrap());
    assert_eq!(shown["result"], "第二轮", "{shown}");
    assert!(shown["goal"].as_str().unwrap().contains(&child), "{shown}");
}

/// 叫停的当场停下、不会被自动续上，叫继续时回到原来的会话，并听到补充的话。
#[test]
fn a_stopped_card_stays_stopped_until_it_is_continued() {
    let lab = Lab::new("stop");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let up = format!("{}.up", lab.host.display());
    let working = || {
        let found = std::process::Command::new("pgrep")
            .args(["-f", &format!("{} native", lab.host.display())])
            .output()
            .unwrap();
        !found.stdout.is_empty()
    };
    let id = lab.send("killed", &[]);
    wait_for("agent 开工", || Path::new(&up).exists());
    assert!(working());
    let after = lab.send("writes", &["--after", &id]);
    let early = lab.card(&["continue", &id]);
    assert_eq!(early.json["error"], "not_stopped", "{early:?}");
    let out = lab.card(&["stop", &id]);
    assert_eq!((out.code, &out.json["note"]), (0, &Value::Null), "{out:?}");
    assert!(!working());
    lab.card(&["_tick"]);
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["stopped"][0]["id"], *id, "{status}");
    assert_eq!(status["interrupted"], json!([]), "{status}");
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    let edited = lab.card(&[
        "edit",
        &id,
        "--goal",
        "更新后的目标",
        "--done-when",
        "检查新的要求",
    ]);
    assert_eq!(edited.code, 0, "{edited:?}");
    let out = lab.card(&["continue", &id, "--say", "换个做法"]);
    assert_eq!(out.code, 0, "{out:?}");
    lab.wait(&id, "done");
    lab.wait(&after, "done");
    let again = &lab.requests()[1];
    assert!(again["session"].is_string(), "{again}");
    let prompt = again["prompt"].as_str().unwrap();
    for text in ["换个做法", "更新后的目标", "检查新的要求"] {
        assert!(prompt.contains(text), "{prompt}");
    }

    // 派工的进程先没了也停得下，放弃的一起停。
    fs::remove_file(&up).unwrap();
    let id = lab.send("killed", &[]);
    wait_for("第二个开工", || Path::new(&up).exists());
    let pattern = format!("aigit-dispatch run {id}");
    std::process::Command::new("pkill")
        .args(["-9", "-f", &pattern])
        .status()
        .unwrap();
    assert!(working());
    let out = lab.card(&["drop", &id]);
    assert_eq!((out.code, &out.json["note"]), (0, &Value::Null), "{out:?}");
    assert!(!working());
}

/// 没做成的也能继续，比如额度回来了。
#[test]
fn a_failed_card_can_be_continued() {
    let lab = Lab::new("again");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("runsout", &[]);
    lab.wait(&id, "failed");
    fs::write(format!("{}.go", lab.host.display()), "").unwrap();
    let out = lab.card(&["continue", &id]);
    assert_eq!(out.code, 0, "{out:?}");
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "有额度了");
    let requests = lab.requests();
    assert!(requests.last().unwrap()["session"].is_string());
    let closed = lab.card(&["continue", &id]);
    assert_eq!(closed.json["error"], "closed", "{closed:?}");
}

#[test]
fn blocked_exit_never_releases_the_next_card_until_resumed_and_done() {
    let lab = Lab::new("blocked");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("blocked", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let paused = lab.wait(&id, "blocked");
    assert_eq!(paused["result"], "等决定");
    lab.card(&["_tick"]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);
    let resumed = lab.card(&["continue", &id]);
    assert_eq!(resumed.json["card"]["state"], "waiting");
    let done = lab.wait(&id, "done");
    assert_eq!(done["dir"], paused["dir"]);
    assert_eq!(done["result"], "已解决");
    lab.wait(&after, "done");
    assert!(lab.requests()[1]["session"].is_string());
}

#[test]
fn waiting_mid_task_keeps_the_original_session_and_directory() {
    let lab = Lab::new("depends");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let first = lab.card(&["new", "--goal", "前置任务"]).json["card"]["id"].clone();
    fs::write(lab.host.with_extension("after"), first.as_str().unwrap()).unwrap();
    let id = lab.send("depends", &[]);
    let waiting = wait_for_ok("开工后等待", || {
        let card = lab.show(&id);
        if card["waiting_for"] == json!([first]) {
            Ok(card)
        } else {
            Err(card)
        }
    });
    assert_eq!(waiting["state"], "waiting");
    lab.card(&["done", "--result", "完成"]);
    let done = lab.wait(&id, "done");
    assert_eq!(done["dir"], waiting["dir"]);
    assert_eq!(done["result"], "接着完成");
    assert!(lab.requests()[1]["session"].is_string());
}

#[test]
fn exit_without_result_blocks_card_with_last_message_and_holds_dependents() {
    let lab = Lab::new("no-result");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("silent", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let paused = lab.wait(&id, "blocked");
    assert!(
        paused["result"]
            .as_str()
            .is_some_and(|r| r.contains("缺权限，没法做")),
        "{paused}"
    );
    lab.card(&["_tick"]);
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(lab.requests().len(), 1);

    // 继续并写结果后才放行后续卡。
    let resumed = lab.card(&["continue", &id]);
    assert_eq!(resumed.code, 0, "{resumed:?}");
    let done = lab.wait(&id, "done");
    assert_eq!(done["result"], "有权限了");
    lab.wait(&after, "done");

    // 宿主记录了 turn reply 时优先把最后一句话写进阻塞原因。
    let id2 = lab.send("silent_reply", &[]);
    let after2 = lab.send("mail", &["--after", &id2]);
    let paused2 = lab.wait(&id2, "blocked");
    assert!(
        paused2["result"]
            .as_str()
            .is_some_and(|r| r.contains("最后一句：缺权限没法继续")),
        "{paused2}"
    );
    assert_eq!(lab.show(&after2)["state"], "waiting");
}

#[test]
fn normal_exit_without_result_blocks_even_with_unlanded_files() {
    let lab = Lab::new("dirty-no-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("dirty_no_result", &[]);
    let card = lab.wait(&id, "blocked");
    assert!(
        card["result"].as_str().unwrap().contains("无法再做"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 1);
    assert!(
        Path::new(card["dir"].as_str().unwrap())
            .join("left.txt")
            .exists()
    );
}

#[test]
fn a_written_result_is_not_asked_for_again_when_only_landing_is_left() {
    let lab = Lab::new("kept-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("stale_result", &[]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "第一轮", "{card}");
    let requests = lab.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let prompt = requests[1]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("只差收尾") && !prompt.contains("还没完"),
        "{prompt}"
    );
    assert_eq!(
        lab.repo
            .git(&lab.repo.repo, &["show", "refs/aigit/main:left.txt"]),
        "mine"
    );
}

#[test]
fn a_result_for_an_older_plan_is_not_accepted() {
    let lab = Lab::new("stale-result");
    lab.repo.config("aigit-dispatch.retry", "0");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let id = lab.send("edited_result", &[]);
    let after = lab.send("mail", &["--after", &id]);
    let card = lab.wait(&id, "blocked");
    assert!(
        card["result"].as_str().unwrap().contains("第二轮未写结果"),
        "{card}"
    );
    assert_eq!(lab.requests().len(), 2);
    assert_eq!(card["execution_results"][0]["result"], "旧计划的结果");
    assert_eq!(lab.show(&after)["state"], "waiting");
    assert_eq!(
        lab.repo
            .git(&lab.repo.repo, &["show", "refs/aigit/main:left.txt"]),
        "mine"
    );
}
