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
agent-host)
  read -r line
  case "$line" in
    *'"op":"recent"'*)
      if [ -f "$0.reply" ]; then cat "$0.reply"
      else echo '{"v":1,"recent":[{"at":5,"who":"agent","text":"在看"}]}'; fi; exit ;;
    *'"op":"models"'*) cat "$0.models"; exit ;;
    *'"op":"plan"'*) ;;
    *) exit 2 ;;
  esac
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
  printf '{"v":1,"program":"%s","args":["native","%s","%s","%s"]}\n' "$0" "$model" "$session" "$card" ;;
native)
  if [ "$2" = breaks ]; then echo 没有额度了; exit 3; fi
  if [ "$2" = refused ] || [ "$2" = inherited_forbidden ]; then
    test -n "$3" && test -f kept.txt || exit 1
    error=service_tier_not_allowed
    if [ "$2" = inherited_forbidden ]; then error=fast_request_forbidden; fi
    printf '{"protocol":1,"host":"demo","session":"%s","speed":"fast","confirmed":false,"error":"%s"}\n' "$3" "$error" | aigit card launched --json
    exit 1
  fi
  printf '{"session":"%s"}\n' "${3:-s$$}"
  echo "agent=[$AIGIT_AGENT]"
  case "$2" in
  switch)
    printf '{"protocol":1,"host":"demo","session":"s%s","confirmed":false}\n' "$$" | aigit card launched --json || exit 1
    echo saved > kept.txt; aigit card stop "$4" --blocked 等切换 ;;
  switched)
    [ "$AIGIT_CARD_ID" = "$4" ] && [ -n "$3" ] && [ -f kept.txt ] || exit 1
    printf '{"protocol":1,"host":"demo","session":"%s","model":"switched","effort":"xhigh","speed":"standard","confirmed":true}\n' "$3" | aigit card launched --json || exit 1
    aigit land -m saved; aigit card done "$4" --result 完成 ;;
  writes) echo done > made.txt; aigit land -m made; aigit card done "$4" --result 写好了 ;;
  finds) only-here && aigit card done "$4" --result 找到了 ;;
  waits) while [ ! -e "$0.go" ]; do sleep 0.05; done; aigit card done "$4" --result 等完了 ;;
  slow) : > "$0.up"; while [ ! -e "$0.go" ]; do sleep 0.05; done; aigit card done "$4" --result 做完了 ;;
  quiet) aigit card done "$4" --result 完成 ;;
  clashes)
    if [ -z "$3" ]; then
      echo mine > a.txt; aigit publish; aigit card done "$4" --result 第一轮
      (cd "$LAB_REPO" && echo theirs > a.txt && aigit land -m theirs)
    else
      aigit merge; echo both > a.txt; aigit land -m both; aigit card done "$4" --result 解好了
    fi ;;
  flaky) [ -n "$3" ] || { echo 断网了; exit 1; }; aigit card done "$4" --result 续跑完成 ;;
  mail|"") aigit card done "$4" --result 收到 ;;
  late)
    aigit card done "$4" --result 收到
    exit ;;
  leads)
    [ -n "$3" ] || aigit card new --goal 分出去的 --to demo --model waits --effort high --by "demo/s$$"
    aigit card done "$4" --result "第${3:+二}轮"
    exit ;;
  dirty_no_result) echo mine > left.txt; echo 无法再做 ;;
  stale_result)
    if [ -z "$3" ]; then echo mine > left.txt; aigit card done "$4" --result 第一轮
    else aigit land -m next; echo 第二轮未写结果; fi ;;
  edited_result)
    if [ -z "$3" ]; then
      echo mine > left.txt; aigit card done "$4" --result 旧计划的结果
      AIGIT_AGENT=codex/boss aigit card edit "$4" --goal 新目标 --json > "$0.edit"
    else aigit land -m next; echo 第二轮未写结果; fi ;;
  stubborn) echo mine > left.txt; aigit card done "$4" --result 没管落地 ;;
  interrupt)
    if [ -z "$3" ]; then
      echo "s$$" > kept.txt
      echo $$ > "$0.up"
      while [ ! -e "$0.go" ]; do sleep 1; done
      exit 1
    fi
    [ "$(cat kept.txt)" = "$3" ] || exit 1
    if kill -0 "$(cat "$0.up")" 2>/dev/null; then exit 1; fi
    aigit land -m kept && aigit card done "$4" --result 收到 ;;
  killed)
    if [ -z "$3" ]; then : > "$0.up"; while [ ! -e "$0.go" ]; do sleep 0.05; done
    else aigit card done "$4" --result 续上了; fi ;;
  runsout)
    [ -e "$0.go" ] || { echo 没有额度了; exit 1; }
    aigit card done "$4" --result 有额度了 ;;
  blocked)
    if [ -z "$3" ]; then aigit card stop "$4" --blocked 等决定
    else aigit card done "$4" --result 已解决; fi ;;
  depends)
    if [ -z "$3" ]; then aigit card edit "$4" --after "$(cat "$0.after")"
    else aigit card done "$4" --result 接着完成; fi ;;
  silent)
    if [ -z "$3" ]; then echo 缺权限，没法做
    else aigit card done "$4" --result 有权限了; fi ;;
  silent_reply)
    printf '{"v":1,"recent":[{"at":%s,"who":"agent","text":"最后一句：缺权限没法继续"}]}\n' "$(date +%s)" > "$0.reply" ;;
  same_second)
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

    fn sender(&self) {
        let exe = build_bin(Path::new(dispatch_bin()), "aigit-agent", "aigit-agent-hook");
        let hook = self.repo.link_bin(exe, "aigit-agent-hook");
        let data = json!({"session_id":"boss","hook_event_name":"SessionStart","source":"startup","cwd":self.repo.repo});
        let out = self.repo.exec(
            hook,
            &self.repo.repo,
            &["codex"],
            &[],
            Some(data.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{out:?}");
        let sessions = self.repo.aigit(&self.repo.repo, &["agent", "sessions"]);
        assert_eq!(
            sessions["sessions"][0]["session"], "codex/boss",
            "{sessions}"
        );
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
        // 假宿主可能还在分段写最后一条请求，写到换行才算这一条完成。
        let data = fs::read(format!("{}.requests", self.host.display())).unwrap_or_default();
        data.split_inclusive(|&byte| byte == b'\n')
            .filter(|line| line.ends_with(b"\n"))
            .map(|line| serde_json::from_slice::<Value>(line).unwrap()["launch"].take())
            .collect()
    }
}

include!("dispatch/launch.rs");
include!("dispatch/messages.rs");
include!("dispatch/scheduling.rs");
include!("dispatch/recovery.rs");
include!("dispatch/models.rs");
include!("dispatch/results.rs");
include!("dispatch/continuation.rs");
