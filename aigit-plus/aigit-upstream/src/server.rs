//! 服务器那一端做的事：一行请求进来，给一行回答。
//!
//! 服务器上是一个普通的 aigit 中心。`aigit request` 的请求原样转给它；另外
//! 有几个这里自己的操作：`hello`（连上）、`main_in`（并进本机 `main` 分支上的
//! 提交）、`mail` 和 `mail_done`（信箱）。不起任何常驻的东西，`serve` 跟着
//! 连接活着。

use crate::mail::MailBox;
use crate::run::Runner;
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::path::Path;

/// 原样转给中心的请求。只读的和本机要用到的写操作（含带 `who` 的撤回/退回主干）。
pub const FORWARDED: [&str; 13] = [
    "publish", "close", "enqueue", "revert", "cancel", "entry", "show", "latest", "events", "main",
    "queue", "changes", "status",
];

pub struct Server {
    pub run: Runner,
    pub git: Git,
}

fn fail(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": code, "message": message.into(), "data": null})
}

impl Server {
    /// 服务器上的仓库 `path`（可以是裸仓库）。通过中心 `{"op":"main"}` 核对是否已初始化，
    /// 不探测内核私有文件名。
    pub fn open(path: &Path) -> Result<Self> {
        let git = Git::discover(path, false)?;
        let run = Runner::new(&git.common_dir);
        Self::open_with_git(path, git, run)
    }

    /// 同 `open`，用指定的 `Runner` 调 aigit（测试用来指向刚编出来的 `aigit`）。
    pub fn open_with(path: &Path, run: Runner) -> Result<Self> {
        let git = Git::discover(path, false)?;
        Self::open_with_git(path, git, run)
    }

    fn open_with_git(path: &Path, git: Git, run: Runner) -> Result<Self> {
        let said = run.request(&json!({"op": "main"}));
        if said["ok"] != true {
            if said["error"] == "not_initialized" {
                return crate::err(
                    "not_a_center",
                    format!(
                        "{} 还不是 aigit 中心，先在那里运行 aigit init",
                        path.display()
                    ),
                );
            }
            crate::machine::checked(said)?;
        }
        Ok(Self { run, git })
    }

    pub fn mailbox(&self) -> Result<MailBox> {
        MailBox::open(&self.git.data_dir)
    }

    /// 处理一个请求。出了错也给一个回答（`ok` 是 `false`），不断开连接。
    pub fn handle(&self, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        let answer = match op {
            "hello" => self.hello(),
            "main_in" => match req["commit"].as_str() {
                Some(c) => self.main_in(c, req["machine"].as_str().unwrap_or("")),
                None => Ok(fail("usage", "main_in 要写 commit")),
            },
            "mail" => self.mail(req["machine"].as_str().unwrap_or("")),
            "mail_done" => self.mail_done(req),
            op if FORWARDED.contains(&op) => {
                let mut req = req.clone();
                if let Some(o) = req.as_object_mut() {
                    o.remove("call");
                }
                Ok(self.run.request(&req))
            }
            _ => Ok(fail("usage", format!("服务器不认识的请求：{op}"))),
        };
        answer.unwrap_or_else(|e| e.to_json())
    }

    fn main_commit(&self) -> Result<String> {
        match self.run.rev(MAIN_REF)? {
            Some(m) => Ok(m),
            None => crate::err("no_main", "服务器上还没有主干"),
        }
    }

    fn hello(&self) -> Result<Value> {
        // 先让中心对齐一次（主干和 main 分支），回答的才是现在的主干和合并规则指纹。
        let info = self.run.request(&json!({"op": "main"}));
        let main = match info["main"].as_str() {
            Some(m) => m.to_string(),
            None => self.main_commit()?,
        };
        let merge_rules = info["merge_rules"].clone();
        // 服务器现在最后一个事件的序号：本机读到的位置比它还大，就是服务器的事件
        // 从头来过了（重建、从备份恢复），本机从头读。
        let last = self.run.aigit(&["plugin", "ls", "--json"])["last_event"].clone();
        Ok(json!({
            "ok": true,
            "protocol": PROTOCOL,
            "main": main,
            "last_event": last,
            "merge_rules": merge_rules,
        }))
    }

    /// 本机 `main` 分支上用 git 做的提交（已经推到服务器上）：并进主干。
    /// 主干包含它时什么也不做；主干在它的第一父提交线上就直接前进；不然做一个合并
    /// 提交，第一个父提交是主干，这样第一父提交线上的落地记录不变。冲突时不动。
    pub fn main_in(&self, commit: &str, machine: &str) -> Result<Value> {
        let Some(commit) = self.run.rev(commit)? else {
            return Ok(fail("not_found", format!("服务器上找不到提交 {commit}")));
        };
        for _ in 0..5 {
            let main = self.main_commit()?;
            if self.run.is_ancestor(&commit, &main)? {
                return Ok(json!({"ok": true, "main": main, "merged": false}));
            }
            let marked = crate::mainline::landing_lines(&self.run, &main, &commit)?;
            if !marked.is_empty() {
                let short: Vec<&str> = marked
                    .iter()
                    .map(|c| aigit_plugin_kit::short_id(c))
                    .collect();
                let text = format!(
                    "本机 main 分支上的提交 {} 带着落地的说明行（Aigit-Change、Aigit-Version 等），落地只能经服务器的队列，不收。\
                     本机中心自己落了地时先 aigit upstream install，再把本机 main 退到服务器的主干、重新请求落地；\
                     手写的说明行改掉提交说明再提交",
                    short.join("、")
                );
                let mut v = fail("landing_outside", text);
                v["data"] = json!({"commits": marked, "main": main});
                return Ok(v);
            }
            let new = if self.run.is_first_parent_ancestor(&main, &commit)? {
                commit.clone()
            } else {
                match self.merge_commit(&main, &commit, machine)? {
                    Ok(m) => m,
                    Err(paths) => {
                        let text = "本机 main 分支上的提交和服务器的主干冲突，在检出 main 的目录里 git merge 服务器的主干、解决后提交";
                        let mut v = fail("conflict", text);
                        v["data"] = json!({"paths": paths, "main": main});
                        return Ok(v);
                    }
                }
            };
            let out = self.run.git(&["update-ref", MAIN_REF, &new, &main])?;
            if out.code == 0 {
                // 中心认下新主干，main 分支跟上。
                let said = self.run.request(&json!({"op": "main"}));
                let main = said["main"].as_str().unwrap_or(&new).to_string();
                return Ok(json!({"ok": true, "main": main, "merged": true}));
            }
        }
        Ok(fail("busy", "主干一直在动，下次再并"))
    }

    /// 合并 `main` 和 `other` 的提交；冲突时给出冲突的文件。
    fn merge_commit(
        &self,
        main: &str,
        other: &str,
        machine: &str,
    ) -> Result<std::result::Result<String, Vec<String>>> {
        let out = self
            .run
            .git(&["merge-tree", "--write-tree", "--name-only", main, other])?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = text.lines();
        let tree = lines.next().unwrap_or("").to_string();
        match out.code {
            0 => {}
            1 => {
                let paths = lines.take_while(|l| !l.is_empty()).map(String::from);
                return Ok(Err(paths.collect()));
            }
            _ => return crate::err("git", format!("git merge-tree 失败：{}", out.stderr.trim())),
        }
        let who = self
            .run
            .git_ok(&["log", "-1", "--format=%an%x00%ae", other])?;
        let (name, email) = who.split_once('\0').unwrap_or(("aigit-upstream", ""));
        let message = format!("aigit-upstream: 并入机器 {machine} 的 main 分支上的提交");
        let mut run = self.run.clone();
        for (k, v) in [
            ("GIT_AUTHOR_NAME", name),
            ("GIT_AUTHOR_EMAIL", email),
            ("GIT_COMMITTER_NAME", name),
            ("GIT_COMMITTER_EMAIL", email),
        ] {
            run.envs.push((k.to_string(), v.to_string()));
        }
        let args = [
            "commit-tree",
            &tree,
            "-p",
            main,
            "-p",
            other,
            "-m",
            &message,
        ];
        Ok(Ok(run.git_ok(&args)?))
    }

    /// 给 `machine` 的、还没回报的信。
    fn mail(&self, machine: &str) -> Result<Value> {
        let list = self.mailbox()?.pending(machine)?;
        let list: Vec<Value> = list.iter().map(|m| m.to_json()).collect();
        Ok(json!({"ok": true, "mail": list}))
    }

    fn mail_done(&self, req: &Value) -> Result<Value> {
        let Some(id) = req["mail"].as_i64() else {
            return Ok(fail("usage", "mail_done 要写 mail"));
        };
        let state = req["state"].as_str().unwrap_or("done");
        let result = req["result"].as_str().unwrap_or("");
        let changed = self.mailbox()?.done(id, state, result)?;
        Ok(json!({"ok": true, "changed": changed}))
    }

    /// 序号 `since` 之后的事件，最多 1000 个。
    pub fn events(&self, since: i64) -> Value {
        self.run
            .request(&json!({"op": "events", "since": since, "limit": 1000}))
    }
}
