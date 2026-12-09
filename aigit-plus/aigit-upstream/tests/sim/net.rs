//! 假网络：服务器那一端在同一个进程里（`Server::handle`），按种子丢、延迟、
//! 重复、打乱请求和回答，断线，杀掉本机服务（同步做到第几步时连接死掉）。
//! git 对象照样用 git 推拉，断线和被杀时一起不通。

use aigit_upstream::link::{Link, LinkError, LinkResult};
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use serde_json::Value;
use std::cell::RefCell;

/// 种子决定一切的随机数（splitmix64）。
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// 千分之 `p` 的机会。
    pub fn chance(&mut self, p: u64) -> bool {
        self.below(1000) < p
    }
}

/// 各种毛病的机会（千分之几）。
#[derive(Clone, Copy, Default, Debug)]
pub struct Faults {
    pub drop_req: u64,
    pub drop_resp: u64,
    pub dup: u64,
    pub delay: u64,
    pub git_fail: u64,
}

impl Faults {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn some() -> Self {
        Self {
            drop_req: 50,
            drop_resp: 50,
            dup: 80,
            delay: 80,
            git_fail: 30,
        }
    }
}

/// 一整张网：随机数、还没送到的请求、量到的数。几台机器共用。
pub struct Net {
    pub rng: Rng,
    pub faults: Faults,
    /// 延迟了的请求（连同发出时所属连接的服务器会话）：以后某个时候才到服务器，那时没人等它的回答。
    pub late: Vec<(ConnSession, Value)>,
    pub calls: usize,
    pub bytes_up: usize,
    pub bytes_down: usize,
    pub log: Vec<String>,
    /// 每个送到服务器的请求是哪种操作，按先后。
    pub ops: Vec<String>,
}

impl Net {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng(seed),
            faults: Faults::none(),
            late: vec![],
            calls: 0,
            bytes_up: 0,
            bytes_down: 0,
            log: vec![],
            ops: vec![],
        }
    }
}

/// 一台机器到服务器的一条连接。
pub struct FakeLink<'a> {
    pub net: &'a RefCell<Net>,
    pub server: &'a Server,
    /// 本条连接在服务器侧的会话状态（与 `serve` 走同一个 `handle_in_session` 入口）。
    pub session: ConnSession,
    pub local: Runner,
    pub server_url: String,
    /// 还能做几步（请求和 git 都算）；到 0 就当本机服务被杀了。
    pub budget: Option<usize>,
    /// 断网。
    pub down: bool,
    /// 这种请求的第一个回答丢掉（送上去之后、拿到回答之前断了）。
    pub lose_answer_of: Option<String>,
    /// 这种请求的第一次发送在到达服务器前丢掉。
    pub drop_req_of: Option<String>,
    /// 命中该测试故障点名称时立刻模拟崩溃（如 `"mail_before_exec"` / `"mail_after_exec"`）。
    pub crash_at: Option<String>,
    pub steps: usize,
}

impl<'a> FakeLink<'a> {
    pub fn new(net: &'a RefCell<Net>, server: &'a Server, local: Runner) -> Self {
        let server_url = server.git.common_dir.to_string_lossy().into_owned();
        Self {
            net,
            server,
            session: ConnSession::default(),
            local,
            server_url,
            budget: None,
            down: false,
            lose_answer_of: None,
            drop_req_of: None,
            crash_at: None,
            steps: 0,
        }
    }

    fn step(&mut self) -> LinkResult<()> {
        self.steps += 1;
        if let Some(b) = self.budget.as_mut() {
            if *b == 0 {
                self.session.disconnect();
                return Err(LinkError::Down("本机服务被杀了".into()));
            }
            *b -= 1;
        }
        if self.down {
            self.session.disconnect();
            return Err(LinkError::Down("断网".into()));
        }
        Ok(())
    }

    fn git(&mut self, verb: &str, refspecs: &[String]) -> LinkResult<()> {
        self.step()?;
        if refspecs.is_empty() {
            return Ok(());
        }
        let mut net = self.net.borrow_mut();
        let fail = net.faults.git_fail;
        if net.rng.chance(fail) {
            return Err(LinkError::Down(format!("git {verb} 半路断了")));
        }
        drop(net);
        let mut args = vec![verb, "-q", self.server_url.as_str()];
        args.extend(refspecs.iter().map(String::as_str));
        let out = self
            .local
            .git(&args)
            .map_err(|e| LinkError::Down(e.message))?;
        if out.code != 0 {
            return Err(LinkError::Down(format!(
                "git {verb}：{}",
                out.stderr.trim()
            )));
        }
        Ok(())
    }
}

impl Link for FakeLink<'_> {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        self.step()?;
        let op = req["op"].as_str().unwrap_or("").to_string();
        if self.drop_req_of.as_deref() == Some(op.as_str()) {
            self.drop_req_of = None;
            self.session.disconnect();
            return Err(LinkError::Down(format!("{op} 到达服务器前断了")));
        }
        let mut net = self.net.borrow_mut();
        net.calls += 1;
        net.bytes_up += req.to_string().len() + 1;
        net.ops.push(req["op"].as_str().unwrap_or("").to_string());
        let f = net.faults;
        // 早先延迟了的请求，这时候到了（打乱了次序），沿用它所属的旧连接会话核对。
        if !net.late.is_empty() && net.rng.chance(300) {
            let n = net.late.len() as u64;
            let i = net.rng.below(n) as usize;
            let (mut old_sess, old) = net.late.remove(i);
            net.log.push(format!("late {}", old["op"]));
            self.server.handle_in_session(&mut old_sess, &old);
        }
        if net.rng.chance(f.drop_req) {
            net.log.push(format!("drop-req {}", req["op"]));
            return Err(LinkError::Timeout);
        }
        if net.rng.chance(f.delay) {
            net.log.push(format!("delay {}", req["op"]));
            net.late.push((self.session.clone(), req));
            return Err(LinkError::Timeout);
        }
        let dup = net.rng.chance(f.dup);
        let lose = net.rng.chance(f.drop_resp);
        drop(net);
        let answer = self.server.handle_in_session(&mut self.session, &req);
        if dup {
            self.net.borrow_mut().log.push(format!("dup {}", req["op"]));
            self.server.handle_in_session(&mut self.session, &req);
        }
        let op = req["op"].as_str().unwrap_or("").to_string();
        if self.lose_answer_of.as_deref() == Some(op.as_str()) {
            self.lose_answer_of = None;
            self.session.disconnect();
            return Err(LinkError::Down(format!("{op} 送上去之后断了")));
        }
        let op = req["op"].as_str().unwrap_or("").to_string();
        if self.drop_req_of.as_deref() == Some(op.as_str()) {
            self.drop_req_of = None;
            self.session.disconnect();
            return Err(LinkError::Down(format!("{op} 到达服务器前断了")));
        }
        let mut net = self.net.borrow_mut();
        if lose {
            net.log.push(format!("drop-resp {op}"));
            return Err(LinkError::Timeout);
        }
        net.bytes_down += answer.to_string().len() + 1;
        Ok(answer)
    }

    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }

    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        self.git("push", refspecs)
    }

    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        self.git("fetch", refspecs)
    }

    fn fault(&mut self, at: &str) -> LinkResult<()> {
        if self.crash_at.as_deref() == Some(at) {
            self.crash_at = None;
            self.session.disconnect();
            return Err(LinkError::Down(format!("本机服务在 {at} 被杀了")));
        }
        self.step()
    }
}
