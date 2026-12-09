//! 无影子状态同步回归测试（F-09 与 F-01 新增场景）：
//! - 服务器从备份恢复、版本序号变小后，新版本按提交号比对照样导入；
//! - 同步使用单次 `latest(open=true)` 不走两步 `changes(all=false)`+`latest`，跨两次 `latest` 之间新开的改动不漏。

mod common;

use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::machine::Machine;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use common::{Mach, World, aigit_bin};
use serde_json::Value;

struct SpyServerLink {
    server: Server,
    conn: ConnSession,
    ops: Vec<String>,
    on_latest: Option<Box<dyn FnMut()>>,
}

impl SpyServerLink {
    fn new(w: &World) -> Self {
        let mut run = Runner::new(&w.server);
        run.envs = w.env.clone();
        run.exe = Some(aigit_bin().into());
        Self {
            server: Server::open_with(&w.server, run).unwrap(),
            conn: ConnSession::default(),
            ops: vec![],
            on_latest: None,
        }
    }
}

impl Link for SpyServerLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        let op = req["op"].as_str().unwrap_or("").to_string();
        self.ops.push(op.clone());
        let ans = self.server.handle_in_session(&mut self.conn, &req);
        if op == "latest"
            && let Some(cb) = self.on_latest.as_mut()
        {
            cb();
        }
        Ok(ans)
    }

    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }

    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let _ = refspecs;
        Ok(())
    }

    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let _ = refspecs;
        Ok(())
    }
}

/// F-09：服务器从备份恢复、版本序号变小后，客户端按提交号比对，新版本照样导入。
#[test]
fn server_backup_restore_smaller_seq_still_imports_new_version() {
    let w = World::new("f09-backup-seq");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    // beta 发 v1 并同步，保存此刻服务器 state.db 备份（此时 cb 仅有 seq=1）。
    w.edit(&b, "f0.txt", 1, "v1");
    let cb = w.change(&b);
    w.sync(&b);
    let srv_db = w.server.join("aigit/state.db");
    let backup = w.root.join("server-state-backup.db");
    // 先把 WAL 合并进主库再复制，确保备份完整。
    {
        let conn = rusqlite::Connection::open(&srv_db).unwrap();
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }
    std::fs::copy(&srv_db, &backup).unwrap();

    // beta 发 v2、v3（服务器上 seq=2、3），alpha 同步拿到 v3（seq=3）。
    w.edit(&b, "f0.txt", 2, "v2");
    w.sync(&b);
    let v3 = w.edit(&b, "f0.txt", 3, "v3")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&b);
    w.sync(&a);
    assert_eq!(w.ok(&a.repo, &["show", &cb])["version"]["commit"], v3);

    // 模拟服务器从备份恢复到只有 v1（seq=1）的库，再由 beta 发新版本 v4（服务器上拿到 seq=2 < 3！）。
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(w.server.join(format!("aigit/state.db{suffix}")));
    }
    std::fs::copy(&backup, &srv_db).unwrap();
    let v4 = w.edit(&b, "f0.txt", 4, "v4-after-restore")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&b);
    let srv_shown = w.ok(&w.server, &["show", &cb]);
    assert_eq!(srv_shown["version"]["commit"], v4, "{srv_shown}");
    assert_eq!(
        srv_shown["version"]["seq"], 2,
        "恢复备份后服务器序号应小于 alpha 之前见过的 3：{srv_shown}"
    );

    // alpha 同步：按版本号比而不是按 seq > had_seq 比，必须导入 v4！
    w.sync(&a);
    let a_shown = w.ok(&a.repo, &["show", &cb]);
    assert_eq!(
        a_shown["version"]["commit"], v4,
        "服务器备份恢复导致 seq 变小后，alpha 仍必须导入新版本 v4：{a_shown}"
    );
}

/// F-09：改用单次 `latest(open=true)`（不走两步 `changes(all=false)`+`latest`），
/// 且在两次 `latest` 之间新开的改动不会漏掉。
#[test]
fn new_open_change_between_two_latest_is_not_missed() {
    let w = World::new("f09-between-latest");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    // beta 开第一个改动 c1 并送到服务器。
    w.edit(&b, "f0.txt", 1, "c1");
    let c1 = w.change(&b);
    w.sync(&b);

    // 准备 beta 第二个工作目录，在 alpha 第一次 `latest(open=true)` 刚返回之后立刻开 c2 并推上服务器。
    let b2_wt = w.root.join("beta-w2");
    w.ok(&b.repo, &["connect", b2_wt.to_str().unwrap()]);
    let b2 = Mach {
        wt: b2_wt,
        ..b.clone()
    };

    let mut link = SpyServerLink::new(&w);
    let mut created_c2 = false;
    let c2_slot = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let c2_write = c2_slot.clone();
    // 真实 git fetch/push 走本地仓库路径：直接调 `aigit upstream` 同步两次，第一次在 latest 钩子里发 c2。
    let mut m_a = Machine::open(&a.repo).unwrap();
    m_a.run.envs = w.env.clone();
    m_a.run.exe = Some(aigit_bin().into());
    // 只测试 RPC 行为，用真实 git fetch（借 World.git 指向 server）。
    struct RealFetchSpy {
        inner: SpyServerLink,
        repo: std::path::PathBuf,
        server_url: String,
        env: Vec<(String, String)>,
    }
    impl Link for RealFetchSpy {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            self.inner.call(req)
        }
        fn pushes(&mut self) -> Vec<Value> {
            vec![]
        }
        fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
            let mut c = std::process::Command::new(aigit_plugin_kit::platform::git_program());
            c.current_dir(&self.repo)
                .args(["push", "-q", &self.server_url])
                .args(refspecs);
            for (k, v) in &self.env {
                c.env(k, v);
            }
            let out = c.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        }
        fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
            let mut c = std::process::Command::new(aigit_plugin_kit::platform::git_program());
            c.current_dir(&self.repo)
                .args(["fetch", "-q", &self.server_url])
                .args(refspecs);
            for (k, v) in &self.env {
                c.env(k, v);
            }
            let out = c.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        }
    }

    // 用闭包在第一次 latest 返回后立刻开 c2 并同步 beta。
    let w_ptr: *const World = &w;
    let b2_clone = b2.clone();
    link.on_latest = Some(Box::new(move || {
        if !created_c2 {
            created_c2 = true;
            // SAFETY: w outlives link and this callback runs synchronously on the same thread.
            let w_ref = unsafe { &*w_ptr };
            w_ref.edit(&b2_clone, "f1.txt", 1, "c2-between");
            let cid = w_ref.change(&b2_clone);
            w_ref.sync(&b2_clone);
            *c2_write.borrow_mut() = cid;
        }
    }));
    let mut spy = RealFetchSpy {
        inner: link,
        repo: a.repo.clone(),
        server_url: w.server.to_string_lossy().into_owned(),
        env: w.env.clone(),
    };

    m_a.pass(&mut spy).unwrap();
    assert!(
        !spy.inner.ops.iter().any(|op| op == "changes"),
        "同步不得再发两步 op:changes(all=false)：{:?}",
        spy.inner.ops
    );
    assert_eq!(w.aigit(&a.repo, &["show", &c1, "--json"]).code, 0);

    // 第二轮同步必须拿到第一次 latest 之后新开的 c2！
    let c2 = c2_slot.borrow().clone();
    assert!(!c2.is_empty(), "回调应已创建 c2");
    m_a.pass(&mut spy).unwrap();
    let got_c2 = w.aigit(&a.repo, &["show", &c2, "--json"]);
    assert_eq!(
        got_c2.code, 0,
        "跨两次 latest 之间新开的 c2 不能漏：{}",
        got_c2.out
    );
    assert_eq!(got_c2.json["change"]["state"], "open");
}
