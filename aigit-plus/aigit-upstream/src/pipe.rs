//! 真的连接：起一个进程（本机路径的远端直接起 `aigit-upstream serve`，ssh 的远端
//! 经 `aigit-upstream.ssh` 去服务器上起），按行和它说话。git 对象用 git 自己的
//! 推送和拉取，走同一个远端。

use crate::config::{Config, Where, remote_where, sq};
use crate::link::{Link, LinkError, LinkResult};
use crate::run::Runner;
use crate::{Result, platform};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub struct PipeLink {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    next: i64,
    pushes: Vec<Value>,
    pub timeout: Duration,
    /// 可选整轮总截止时间（用于联网取消 15 秒总预算，约束串行多次 RPC）。
    pub deadline: Option<Instant>,
    local: Runner,
    remote: String,
}

/// 起服务器那一端的命令。
fn serve_command(git: &Git, config: &Config) -> Result<Command> {
    let remote = config.remote()?;
    Ok(match remote_where(git, remote)? {
        Where::Local(path) => {
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg("serve").arg(path);
            cmd
        }
        Where::Ssh { host, port, path } => {
            let remote_cmd = format!("aigit-upstream serve {}", sq(&path));
            let mut args = vec![];
            if let Some(p) = &port {
                args.extend(["-p", p.as_str()]);
            }
            args.extend([host.as_str(), remote_cmd.as_str()]);
            platform::shell_command(&config.ssh, &args)
        }
    })
}

impl PipeLink {
    pub fn connect(git: &Git, config: &Config) -> Result<Self> {
        let mut cmd = serve_command(git, config)?;
        cmd.current_dir(&git.common_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| crate::Error::new("offline", format!("起不来连服务器的程序：{e}")))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    break;
                }
            }
        });
        let mut local = Runner::new(&git.common_dir);
        if config.ssh != "ssh" {
            local
                .envs
                .push(("GIT_SSH_COMMAND".to_string(), config.ssh.clone()));
        }
        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            next: 1,
            pushes: vec![],
            timeout: Duration::from_secs(120),
            deadline: None,
            local,
            remote: config.remote()?.to_string(),
        })
    }

    /// 保留满足 `keep` 的未消费推送（同步完成后丢掉已被本次 `down::scan` 读过的旧事件提示）。
    pub fn retain_pushes(&mut self, mut keep: impl FnMut(&Value) -> bool) {
        self.pushes.retain(|p| keep(p));
    }

    /// 等服务器推下来的东西，最多等 `d`。有了是 `true`。
    pub fn wait_push(&mut self, d: Duration) -> LinkResult<bool> {
        if !self.pushes.is_empty() {
            return Ok(true);
        }
        match self.rx.recv_timeout(d) {
            Ok(v) if v.get("push").is_some() => {
                self.pushes.push(v);
                Ok(true)
            }
            Ok(_) => Ok(false), // 晚到的回答，没人等它了
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => {
                Err(LinkError::Down("服务器那一端退出了".into()))
            }
        }
    }

    fn git(&self, args: Vec<String>) -> LinkResult<()> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self
            .local
            .git(&args)
            .map_err(|e| LinkError::Down(e.message))?;
        if out.code != 0 {
            return Err(LinkError::Down(format!(
                "git {} 失败：{}",
                args[0],
                out.stderr.trim()
            )));
        }
        Ok(())
    }
}

impl Drop for PipeLink {
    fn drop(&mut self) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Link for PipeLink {
    fn call(&mut self, mut req: Value) -> LinkResult<Value> {
        let id = self.next;
        self.next += 1;
        req["call"] = json!(id);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| LinkError::Down("连接已关闭".into()))?;
        let mut buf = serde_json::to_vec(&req).map_err(|e| LinkError::Down(e.to_string()))?;
        buf.push(b'\n');
        stdin
            .write_all(&buf)
            .and_then(|_| stdin.flush())
            .map_err(|e| LinkError::Down(e.to_string()))?;
        let per_call = Instant::now() + self.timeout;
        let deadline = match self.deadline {
            Some(total) => total.min(per_call),
            None => per_call,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(v) if v.get("push").is_some() => self.pushes.push(v),
                Ok(mut v) if v["re"] == json!(id) => {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("re");
                    }
                    return Ok(v);
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Err(LinkError::Timeout),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(LinkError::Down("服务器那一端退出了".into()));
                }
            }
        }
    }

    fn pushes(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.pushes)
    }

    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        if refspecs.is_empty() {
            return Ok(());
        }
        let mut args = vec!["push".to_string(), "-q".to_string(), self.remote.clone()];
        args.extend(refspecs.iter().cloned());
        self.git(args)
    }

    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        if refspecs.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "fetch".into(),
            "-q".into(),
            "--no-tags".into(),
            self.remote.clone(),
        ];
        args.extend(refspecs.iter().cloned());
        self.git(args)
    }
}
