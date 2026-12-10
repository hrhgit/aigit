//! 模拟的场地：服务器那一端和几台机器的本机这一边都在这个进程里（中心是真的
//! 临时仓库），之间是 `net.rs` 的假网络。

use crate::common::{Mach, World, aigit_bin};
use crate::invariants;
use crate::net::{FakeLink, Faults, Net};
use aigit_upstream::machine::{Machine, Report};
use aigit_upstream::run::Runner;
use aigit_upstream::server::Server;
use std::cell::RefCell;

pub struct Sim {
    pub seed: u64,
    pub w: World,
    pub server: Server,
    pub ms: Vec<Mach>,
    pub net: RefCell<Net>,
    pub down: Vec<bool>,
    /// 每台机器上次看到的本机主干（查“只快进”）。
    pub mains: Vec<String>,
    /// 放进信箱的信，各自的 `(信件号, 记号)`。
    pub mail: Vec<(i64, String)>,
    /// 做过的每一步，出错时打印。
    pub trace: Vec<String>,
}

impl Sim {
    pub fn new(name: &str, machines: usize, seed: u64) -> Self {
        let w = World::new(name);
        let server = Server::open_with(&w.server, runner(&w, &w.server)).unwrap();
        let names = ["alpha", "beta", "gamma", "delta"];
        let ms: Vec<Mach> = (0..machines).map(|i| w.machine(names[i])).collect();
        let mains = ms.iter().map(|m| w.main_of(&m.repo)).collect();
        Self {
            seed,
            server,
            down: vec![false; machines],
            mains,
            ms,
            net: RefCell::new(Net::new(seed)),
            mail: vec![],
            trace: vec![],
            w,
        }
    }

    /// 这台机器的本机这一边：每次新开，像本机服务被杀了又起来（记的事都在库里）。
    pub fn machine(&self, i: usize) -> Machine {
        let mut m = Machine::open(&self.ms[i].repo).unwrap();
        m.run = runner(&self.w, &m.git.common_dir);
        m
    }

    /// 在指定服务器仓库运行 `aigit upstream at <change> --json -- <args...>`（走真实 CLI 入口与隔离环境）。
    pub fn at_on(
        &self,
        server_path: &std::path::Path,
        change: &str,
        args: &[&str],
    ) -> Result<serde_json::Value, String> {
        let mut full = vec!["upstream", "at", change, "--json", "--"];
        full.extend_from_slice(args);
        let r = self.w.aigit(server_path, &full);
        if r.code == 0 && r.json["ok"] == true {
            Ok(r.json)
        } else {
            Err(r.json["error"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("exit {}: {} {}", r.code, r.out, r.err)))
        }
    }

    /// 在主服务器仓库运行 `aigit upstream at <change> --json -- <args...>`。
    pub fn at(&self, change: &str, args: &[&str]) -> Result<serde_json::Value, String> {
        self.at_on(&self.w.server, change, args)
    }

    /// 同步一次。`budget`：做到第几步时本机服务被杀。
    pub fn pass(
        &mut self,
        i: usize,
        faults: Faults,
        budget: Option<usize>,
    ) -> Result<Report, String> {
        self.net.borrow_mut().faults = faults;
        let mut m = self.machine(i);
        let mut link = FakeLink::new(&self.net, &self.server, m.run.clone());
        link.down = self.down[i];
        link.budget = budget;
        let r = m
            .pass(&mut link)
            .map_err(|e| format!("{}: {}", e.code, e.message));
        self.trace.push(format!(
            "pass {} budget={budget:?} -> {}",
            self.ms[i].name,
            short(&r)
        ));
        r
    }

    /// 每一步之后查。
    pub fn check(&mut self) {
        let mains: Vec<String> = self.ms.iter().map(|m| self.w.main_of(&m.repo)).collect();
        for (i, now) in mains.iter().enumerate() {
            let ok = invariants::only_forward(&self.server.run, &self.mains[i], now);
            self.assert(
                ok,
                &format!(
                    "{} 的本机主干往回走了：{} -> {now}",
                    self.ms[i].name, self.mains[i]
                ),
            );
        }
        self.mains = mains;
        let r = invariants::landed_only_on_server(self);
        self.assert_ok(r);
        let r = invariants::mail_at_most_once(self);
        self.assert_ok(r);
        let r = invariants::no_double_landing(self);
        self.assert_ok(r);
    }

    /// 网好了、不再出毛病，大家多同步几轮，直到没事可做。
    pub fn stabilize(&mut self) {
        self.down.iter_mut().for_each(|d| *d = false);
        self.w.deny(false);
        for _ in 0..4 {
            for i in 0..self.ms.len() {
                let r = self.pass(i, Faults::none(), None);
                self.assert(r.is_ok(), &format!("网好了以后同步失败：{r:?}"));
                self.w.local_queue_run(&self.ms[i]);
            }
            self.w.server_queue_run();
            self.check();
        }
        for i in 0..self.ms.len() {
            let _ = self.pass(i, Faults::none(), None);
            self.w.local_queue_run(&self.ms[i]);
        }
        self.check();
        let r = invariants::settled(self);
        self.assert_ok(r);
    }

    pub fn assert_ok(&self, r: Result<(), String>) {
        if let Err(why) = r {
            self.assert(false, &why);
        }
    }

    pub fn assert(&self, ok: bool, why: &str) {
        if !ok {
            let tail: Vec<&String> = self.trace.iter().rev().take(40).collect();
            let net = self.net.borrow();
            let log: Vec<&String> = net.log.iter().rev().take(20).collect();
            panic!(
                "种子 {} 出错：{why}\n重放：UPSTREAM_SIM_SEED={} cargo test -p aigit-upstream --test sim\n最后几步（新的在前）：{tail:#?}\n网络（新的在前）：{log:#?}",
                self.seed, self.seed
            );
        }
    }
}

fn short<T: std::fmt::Debug>(r: &Result<T, String>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => e.chars().take(80).collect(),
    }
}

/// 带着场地环境变量、用刚编出来的 aigit 的 `Runner`。
pub fn runner(w: &World, cwd: &std::path::Path) -> Runner {
    let mut r = Runner::new(cwd);
    r.envs = w.env.clone();
    r.exe = Some(aigit_bin().into());
    r
}
