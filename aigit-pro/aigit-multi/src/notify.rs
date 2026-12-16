//! 一条通知连接只提供唤醒信号。读端与主同步循环分开，连接结束即回到原轮询间隔。
//! 协议只传 v1 ready / changed，提交号仍由同一轮 git ls-remote 核对。
use crate::{Repo, Result, config::Config, err};
pub use aigit_multi_kit::notify::serve;
use aigit_multi_kit::notify::{Event, RefWatch, Signal};
use aigit_plugin_kit::platform::{self, ProcessGroupChild};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Poll,
    Connecting,
    Listening,
    Unavailable,
}

pub(crate) struct Notifications {
    streams: Vec<Stream>,
    publishing: Option<RefWatch>,
}

impl Notifications {
    pub fn open(repo: &Repo, cfg: &Config) -> Self {
        let mut streams = Vec::new();
        if cfg.notify || cfg.wait_command.is_some() {
            let sources = cfg.also.iter().filter(|_| cfg.versions);
            for name in cfg.remote.iter().chain(sources) {
                streams.push(Stream::open(repo, cfg, name));
            }
        }
        let publishing = (cfg.versions
            && cfg
                .facts
                .values()
                .any(|c| *c != crate::facts::Capability::Receive))
        .then(|| RefWatch::new(&repo.common_dir, &["refs/aigit/facts"]));
        Self {
            streams,
            publishing,
        }
    }

    pub fn mode(&self) -> Mode {
        if self.streams.is_empty() {
            return Mode::Poll;
        }
        if self.streams.iter().any(|s| s.mode == Mode::Unavailable) {
            return Mode::Unavailable;
        }
        if self.streams.iter().any(|s| s.mode == Mode::Connecting) {
            return Mode::Connecting;
        }
        Mode::Listening
    }

    pub fn changed(&mut self) -> bool {
        let mut changed = self.publishing.as_mut().is_some_and(RefWatch::changed);
        for stream in &mut self.streams {
            changed |= stream.changed();
        }
        changed
    }

    /// 断开后由正常轮询顺带重连，失败只影响这条连接。
    pub fn on_poll(&mut self, repo: &Repo, cfg: &Config) {
        for stream in &mut self.streams {
            if stream.child.is_none() {
                let mut opened = Stream::open(repo, cfg, &stream.name);
                opened.mode = Mode::Unavailable;
                *stream = opened;
            }
        }
    }

    pub fn interval(&self, cfg: &Config, poll_only: bool, deferred: bool) -> Duration {
        let poll = Duration::from_secs(cfg.poll_interval);
        if poll_only {
            return poll;
        }
        if deferred {
            return poll.min(Duration::from_secs(cfg.push_interval.max(1)));
        }
        if self.mode() == Mode::Listening {
            Duration::from_secs(60)
        } else {
            poll
        }
    }
}

struct Stream {
    name: String,
    child: Option<ProcessGroupChild>,
    events: Receiver<Event>,
    mode: Mode,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.take_stdin());
            let _ = child.kill_tree();
        }
    }
}

impl Stream {
    fn open(repo: &Repo, cfg: &Config, name: &str) -> Self {
        let (sender, events) = mpsc::sync_channel(1);
        let mut stream = Self {
            name: name.to_string(),
            child: None,
            events,
            mode: Mode::Connecting,
        };
        let result = command(repo, cfg, name).and_then(|mut cmd| {
            cmd.current_dir(&repo.common_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            Ok(ProcessGroupChild::spawn(&mut cmd)?)
        });
        let Ok(mut child) = result else {
            stream.mode = Mode::Unavailable;
            return stream;
        };
        let stdout = child.take_stdout().expect("notification pipe");
        std::thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::io::Result::ok)
            {
                let Ok(Signal { protocol: 1, event }) = serde_json::from_str(&line) else {
                    break;
                };
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
        stream.child = Some(child);
        stream
    }

    pub fn changed(&mut self) -> bool {
        if self.child.is_none() {
            return false;
        }
        let mut wake = false;
        loop {
            match self.events.try_recv() {
                Ok(Event::Ready) => {
                    self.mode = Mode::Listening;
                    // 连接建立与上一轮之间也可能有一次推送。
                    wake = true;
                }
                Ok(Event::Changed) if self.mode == Mode::Listening => wake = true,
                Ok(Event::Changed) | Err(TryRecvError::Disconnected) => {
                    let was_up = self.mode != Mode::Unavailable;
                    self.mode = Mode::Unavailable;
                    if let Some(mut child) = self.child.take() {
                        let _ = child.kill_tree();
                    }
                    return was_up;
                }
                Err(TryRecvError::Empty) => return wake,
            }
        }
    }
}

fn command(repo: &Repo, cfg: &Config, remote: &str) -> Result<Command> {
    if let Some(script) = &cfg.wait_command {
        let mut cmd = platform::shell_command(script, &[]);
        cmd.env("AIGIT_MULTI_REMOTE", remote);
        return Ok(cmd);
    }
    let url = repo.ok(&["remote", "get-url", remote])?;
    if let Some((host, path, port)) = ssh_target(&url) {
        let mut cmd = Command::new("ssh");
        cmd.args(["-T", "-o", "BatchMode=yes"]);
        if let Some(port) = port {
            cmd.arg("-p").arg(port.to_string());
        }
        let path = path.replace('\'', "'\\''");
        cmd.arg("--")
            .arg(host)
            .arg(format!("aigit-multi wait --connected -- '{path}'"));
        return Ok(cmd);
    }
    let path = url.strip_prefix("file://").unwrap_or(&url);
    if path.contains("://") {
        return err("notify", "这个远端需要配置 aigit-multi.waitCommand");
    }
    let mut cmd = Command::new(platform::invoked_exe()?);
    cmd.args(["wait", "--connected", "--", path]);
    Ok(cmd)
}

fn ssh_target(url: &str) -> Option<(&str, &str, Option<u16>)> {
    if let Some(address) = url.strip_prefix("ssh://") {
        let split = address.find('/')?;
        let (authority, path) = address.split_at(split);
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => (name, Some(port.parse().ok()?)),
            _ => (authority, None),
        };
        return Some((name, path, port));
    }
    let (name, path) = url.split_once(':')?;
    (name.len() > 1 && !name.contains(['/', '\\']) && !path.starts_with("//"))
        .then_some((name, path, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_urls_keep_original_path_and_user() {
        assert_eq!(
            ssh_target("u@work:src/my project.git"),
            Some(("u@work", "src/my project.git", None))
        );
        assert_eq!(
            ssh_target("ssh://u@work:2201/src/my.git"),
            Some(("u@work", "/src/my.git", Some(2201)))
        );
        assert_eq!(ssh_target("https://host/a"), None);
        assert_eq!(ssh_target("D:/temp/test.git"), None);
    }
}
