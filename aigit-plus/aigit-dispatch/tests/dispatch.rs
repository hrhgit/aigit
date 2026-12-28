//! 用假宿主跑真的 aigit、aigit-card、aigit-agent 和 aigit-dispatch。
#![cfg(unix)]

use aigit_plugin_kit::testing::{RunOut, TestRepo, build_bin, copy_bin, wait_for};
use serde_json::{Value, json};
use std::{fs, path::Path};

const BIN: &str = env!("CARGO_BIN_EXE_aigit-dispatch");

/// 适配器把请求记下来，让 `native` 按模型名决定怎么干活。
const HOST: &str = r#"#!/bin/sh
case "$1" in
metadata) echo '{"version":1,"id":"demo","session_launch":true,"unattended_launch":true}' ;;
launch)
  read -r line
  printf '%s\n' "$line" >> "$0.requests"
  model=$(printf '%s' "$line" | sed 's/.*"model":"\([^"]*\)".*/\1/')
  printf '{"version":1,"id":"demo","ok":true,"plan":{"program":"%s","args":["native","%s"]}}\n' "$0" "$model" ;;
native)
  echo "agent=[$AIGIT_AGENT]"
  case "$2" in
  writes) echo done > made.txt; aigit land -m made; aigit card done --result 写好了 ;;
  finds) only-here ;;
  waits) while [ ! -e "$0.go" ]; do sleep 0.05; done ;;
  breaks) echo 没有额度了; exit 3 ;;
  esac ;;
esac
"#;

struct Lab {
    repo: TestRepo,
    host: std::path::PathBuf,
}

impl Lab {
    fn new(name: &str) -> Self {
        let mut repo = TestRepo::new("dispatch", name, BIN);
        copy_bin(
            &repo.aigit,
            repo.bin_dir.join(repo.aigit.file_name().unwrap()),
        );
        for package in ["aigit-card", "aigit-agent"] {
            copy_bin(
                build_bin(Path::new(BIN), package, package),
                repo.bin_dir.join(package),
            );
        }
        copy_bin(BIN, repo.bin_dir.join("aigit-dispatch"));
        repo.set_env("AIGIT_NO_RUNNER", "0");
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
        let args = [&["card"][..], args].concat();
        let env = [("AIGIT_AGENT", "codex/boss")];
        self.repo.aigit_raw(&self.repo.repo, &args, &env, None)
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
        wait_for(&format!("{id} 变成 {state}"), || {
            let card = self.show(id);
            assert!(card["state"] != "failed" || state == "failed", "{card}");
            card["state"] == state
        });
        self.show(id)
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
    let id = lab.send("writes", &["--file", "made.txt"]);
    let card = lab.wait(&id, "done");
    assert_eq!(card["result"], "写好了");
    assert_eq!(card["by"], "codex/boss");
    assert_eq!(card["actual"], json!(["made.txt"]), "{card}");
    assert_eq!(card["landed"].as_array().unwrap().len(), 1, "{card}");
    assert_eq!(lab.repo.on_main("made.txt"), "done");
    assert_eq!(lab.show(mine.as_str().unwrap())["state"], "open");

    let request = &lab.requests()[0];
    assert_eq!(request["model"], "writes");
    assert_eq!(request["effort"], "high");
    assert_eq!(request["unattended"], true);
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains(&id) && prompt.contains("made.txt"));
    // 发卡会话的身份不能带给干活的。
    let log = fs::read_to_string(card["log"].as_str().unwrap()).unwrap();
    assert!(log.contains("agent=[]"), "{log}");
}

#[test]
fn cards_run_side_by_side_and_reuse_free_directories() {
    let lab = Lab::new("slots");
    lab.repo.aigit(&lab.repo.repo, &["dispatch", "install"]);
    let ids = [lab.send("waits", &[]), lab.send("waits", &[])];
    let dirs = ids.each_ref().map(|id| lab.wait(id, "open")["dir"].clone());
    assert_ne!(dirs[0], dirs[1]);
    let status = lab.repo.aigit(&lab.repo.repo, &["dispatch", "status"]);
    assert_eq!(status["running"].as_array().unwrap().len(), 2, "{status}");
    assert_eq!(status["interrupted"], json!([]));

    // 等两张都做完才开工。
    let after = lab.send("quiet", &["--after", &ids[0], "--after", &ids[1]]);
    assert_eq!(lab.show(&after)["state"], "queued");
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
    let id = lab.send("finds", &[]);
    assert_eq!(lab.wait(&id, "done")["state"], "done");
    let log = fs::read_to_string(lab.show(&id)["log"].as_str().unwrap()).unwrap();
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
    assert_eq!(lab.show(&waiting)["state"], "queued");
    assert_eq!(lab.requests().len(), 1);

    lab.repo.aigit(&lab.repo.repo, &["dispatch", "uninstall"]);
    assert_eq!(
        lab.card(&["edit", &waiting, "--model", "m"]).json["error"],
        "no_dispatcher"
    );
    assert_eq!(
        lab.card(&["drop", &waiting]).json["card"]["state"],
        "dropped"
    );
}
