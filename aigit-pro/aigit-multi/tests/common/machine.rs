//! 测试里的一台机器（隔离的 `TestRepo`，已链接 `aigit-multi`，提供同步/批量发版/查锁等共用帮手）。

use crate::common::Out;
use aigit_plugin_kit::testing::TestRepo;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 试验场里的一台机器（隔离的 `TestRepo`，已链接 `aigit-multi`，可独立运行 `aigit` / `aigit multi`）。
pub struct Machine {
    pub name: String,
    pub inner: TestRepo,
}

impl Machine {
    pub fn repo(&self) -> &Path {
        &self.inner.repo
    }

    pub fn data_dir(&self) -> PathBuf {
        self.inner.data_dir()
    }

    pub fn machine_id(&self) -> String {
        let ans = self.request(&json!({"op": "main"}));
        ans["machine"].as_str().unwrap().to_string()
    }

    pub fn main_commit(&self) -> String {
        self.inner.main_commit()
    }

    pub fn config(&self, k: &str, v: &str) {
        self.inner.config(k, v);
    }

    pub fn config_unset(&self, k: &str) {
        let _ = self
            .inner
            .git_try(&self.inner.repo, &["config", "--unset-all", k]);
    }

    pub fn set_remote_url(&self, url: &str) {
        self.inner
            .git(&self.inner.repo, &["remote", "set-url", "origin", url]);
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        self.inner.connect(name)
    }

    pub fn write(&self, dir: &Path, rel: &str, content: &str) {
        self.inner.write(dir, rel, content);
    }

    /// 读当前写入 `daemon.lock` 的常驻进程 PID（没写或非数字时返回 `None`）。
    pub fn daemon_pid(&self) -> Option<u32> {
        fs::read_to_string(self.data_dir().join("multi").join("daemon.lock"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&p| p > 0)
    }

    /// 在主检出 `main` 上做一次手工 git 提交，并经内核 `advance` 并入本机主干，返回该提交号。
    pub fn manual_commit_on_main(&self, rel: &str, content: &str, msg: &str) -> String {
        self.inner.write(&self.inner.repo, rel, content);
        self.inner.git(&self.inner.repo, &["add", rel]);
        self.inner
            .git(&self.inner.repo, &["commit", "-q", "-m", msg]);
        let sha = self.inner.git(&self.inner.repo, &["rev-parse", "HEAD"]);
        let adv = self.request(&json!({
            "op": "advance",
            "commit": sha,
        }));
        assert_eq!(adv["ok"], true, "advance manual commit: {adv}");
        sha
    }

    /// 运行一次 `aigit queue run`（不触发后台事件 runner）。
    pub fn run_queue(&self) {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let q = self
            .inner
            .aigit_raw(&self.inner.repo, &["queue", "run"], &env, None);
        assert_eq!(
            q.code, 0,
            "{} queue run failed: {} {}",
            self.name, q.out, q.err
        );
    }

    /// 运行一次 `aigit queue run` 与 `aigit sync` 让指定工作目录跟上主干。
    pub fn sync_workdir(&self, wt: &Path) {
        self.run_queue();
        let env = [("AIGIT_NO_RUNNER", "1")];
        let s = self.inner.aigit_raw(wt, &["sync"], &env, None);
        assert_eq!(s.code, 0, "{} sync failed: {} {}", self.name, s.out, s.err);
        // 只等内核队列与中心锁空闲，不等长期运行的常驻 daemon.lock。
        self.inner
            .settle_at(&self.inner.repo, &self.inner.data_dir(), &[]);
    }

    /// 跑 `aigit multi <args>`（不自动加 `--json`，不触发后台事件 runner）。
    pub fn multi(&self, args: &[&str]) -> Out {
        self.multi_env(args, &[])
    }

    pub fn multi_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Out {
        let mut full = vec!["multi"];
        full.extend_from_slice(args);
        let mut all_envs: Vec<(&str, &str)> = vec![("AIGIT_NO_RUNNER", "1")];
        all_envs.extend_from_slice(envs);
        self.inner
            .aigit_plain(&self.inner.repo, &full, &all_envs, None)
    }

    /// 跑 `aigit multi install origin --json` 并保持后台常驻运行（真实上手行为）。
    pub fn install_origin_live(&self) -> Value {
        let r = self.multi(&["install", "origin", "--json"]);
        assert_eq!(
            r.code, 0,
            "{} install failed: {} {}",
            self.name, r.out, r.err
        );
        assert_eq!(r.json["ok"], true, "{}", r.out);
        assert_eq!(r.json["running"], true, "{}", r.out);
        self.config("aigit-multi.pushInterval", "0");
        self.config("aigit-multi.pollInterval", "1");
        r.json
    }

    /// 跑 `aigit multi install origin --json` 后立即 `stop` 停掉常驻，供确定性单步测试使用。
    pub fn install_origin(&self) -> Value {
        let v = self.install_origin_live();
        self.stop_sync();
        v
    }

    pub fn stop_sync(&self) -> Value {
        let r = self.multi(&["stop", "--json"]);
        assert_eq!(r.code, 0, "{} stop failed: {} {}", self.name, r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    pub fn start_sync(&self) -> Value {
        let r = self.multi(&["start", "--json"]);
        assert_eq!(r.code, 0, "{} start failed: {} {}", self.name, r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
        r.json
    }

    pub fn run_once(&self) -> Out {
        self.multi(&["run", "--once", "--json"])
    }

    pub fn run_once_ok(&self) -> Value {
        let r = self.run_once();
        assert_eq!(
            r.code, 0,
            "{} run --once failed: {} {}",
            self.name, r.out, r.err
        );
        assert_eq!(r.json["ok"], true, "{} run --once: {}", self.name, r.out);
        r.json
    }

    pub fn status_json(&self) -> Value {
        let r = self.multi(&["status", "--json"]);
        assert_eq!(
            r.code, 0,
            "{} status failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    pub fn publish(&self, wt: &Path) -> Value {
        let r = self
            .inner
            .aigit_raw(wt, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(
            r.code, 0,
            "{} publish failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    /// 在工作目录记版本并直接返回改动号。
    pub fn publish_id(&self, wt: &Path) -> String {
        self.publish(wt)["status"]["change"]["id"]
            .as_str()
            .expect("publish change id")
            .to_string()
    }

    /// 在工作目录记版本且允许后台事件投递（用于测试 `on-event` 拉起守护进程）。
    pub fn publish_live(&self, wt: &Path) -> Value {
        let r = self.inner.aigit_raw(wt, &["publish"], &[], None);
        assert_eq!(
            r.code, 0,
            "{} publish_live failed: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    /// 连续的请求共用一个进程。流里单条请求被拒绝时进程仍会成功退出，逐条核对回复。
    pub fn request_batch(&self, requests: impl IntoIterator<Item = Value>) -> Vec<Value> {
        let mut input = Vec::new();
        let mut count = 0;
        for mut req in requests {
            if req.get("protocol").is_none() {
                req["protocol"] = json!(2);
            }
            serde_json::to_writer(&mut input, &req).unwrap();
            input.push(b'\n');
            count += 1;
        }
        let mut cmd = self.inner.command(&self.inner.aigit, self.repo());
        cmd.args(["request", "--stream"])
            .env("AIGIT_NO_RUNNER", "1");
        // 大批发布时双方都可能写满管道，写请求和读回复要同时进行。
        let out = aigit_plugin_kit::aigit::output_result(&mut cmd, Some(&input)).unwrap();
        assert_eq!(
            out.code,
            0,
            "{} request --stream: {} {}",
            self.name,
            out.text(),
            out.stderr
        );
        let mut replies = Vec::with_capacity(count);
        for line in std::str::from_utf8(&out.stdout).unwrap().lines() {
            let reply: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                reply["ok"],
                true,
                "{} request #{}: {reply}",
                self.name,
                replies.len() + 1
            );
            replies.push(reply);
        }
        assert_eq!(
            replies.len(),
            count,
            "{} request --stream: {}",
            self.name,
            out.stderr
        );
        replies
    }

    /// 同批提交都直接基于同一主干，按输入顺序一次写入 Git，避免每条启动一次 commit-tree。
    fn batch_commits(&self, prefix: &str, count: usize) -> Vec<(String, String)> {
        let base = self.main_commit();
        let tree = self
            .inner
            .git(self.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
        let author = self.inner.git(self.repo(), &["var", "GIT_AUTHOR_IDENT"]);
        let committer = self.inner.git(self.repo(), &["var", "GIT_COMMITTER_IDENT"]);
        let header =
            format!("tree {tree}\nparent {base}\nauthor {author}\ncommitter {committer}\n\n");
        let mid = self.machine_id();

        // 临时文件在本机仓库的 .git 下，不出现在工作树中，也不创建额外引用。
        let dir = ".git/test-batch-commits";
        fs::create_dir(self.repo().join(dir)).unwrap();
        let mut ids = Vec::with_capacity(count);
        let mut paths = Vec::with_capacity(count);
        for i in 0..count {
            let cid = format!("{prefix}{i:016x}");
            let cid = cid[..32.min(cid.len())].to_string();
            let msg = format!(
                "batch {prefix} {i}\n\nAigit-Change: {cid}\nAigit-Machine: {mid} {}\n",
                self.name
            );
            let path = format!("{dir}/{i}");
            fs::write(self.repo().join(&path), format!("{header}{msg}")).unwrap();
            ids.push(cid);
            paths.push(path);
        }
        let mut args = vec!["hash-object", "-w", "-t", "commit"];
        args.extend(paths.iter().map(String::as_str));
        let oids = self.inner.git(self.repo(), &args);
        assert_eq!(oids.lines().count(), count, "batch {prefix}: {oids}");
        fs::remove_dir_all(self.repo().join(dir)).unwrap();
        ids.into_iter()
            .zip(oids.lines().map(str::to_owned))
            .collect()
    }

    /// 经单次 `aigit request --stream` 批量发布 `count` 个独立改动，返回 `(change_id, commit_oid)` 列表。
    pub fn batch_publish(&self, prefix: &str, count: usize) -> Vec<(String, String)> {
        let created = self.batch_commits(prefix, count);
        self.request_batch(
            created.iter().map(
                |(cid, oid)| json!({"op": "publish", "change": cid, "commit": oid, "dir": null}),
            ),
        );
        created
    }

    /// 经单次 `aigit request --stream` 批量关闭给定改动。
    pub fn batch_close(&self, cids: &[String]) {
        self.request_batch(
            cids.iter()
                .map(|cid| json!({"op": "close", "change": cid, "reason": "closed"})),
        );
    }

    pub fn land(&self, wt: &Path) -> Value {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let r = self.inner.aigit_raw(wt, &["land", "--no-wait"], &env, None);
        assert_eq!(r.code, 0, "{} land failed: {} {}", self.name, r.out, r.err);
        self.sync_workdir(wt);
        r.json
    }

    /// 向本机中心发一条内核请求（protocol: 2 自动补全）。
    pub fn request(&self, req: &Value) -> Value {
        let mut copy = req.clone();
        if copy.get("protocol").is_none() {
            copy["protocol"] = json!(2);
        }
        let body = copy.to_string();
        let r = self.inner.aigit_plain(
            &self.inner.repo,
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(body.as_bytes()),
        );
        assert_eq!(
            r.code, 0,
            "{} request {req}: {} {}",
            self.name, r.out, r.err
        );
        r.json
    }

    pub fn open_changes_request() -> Value {
        json!({
            "op": "changes",
            "open": true,
            "with": ["dir", "conflicts"],
        })
    }

    pub fn open_changes(&self) -> Vec<Value> {
        let ans = self.request(&Self::open_changes_request());
        ans["changes"].as_array().cloned().unwrap_or_default()
    }

    pub fn events(&self, kind: &str) -> Vec<Value> {
        let ans = self.request(&json!({
            "op": "events",
            "since": 0,
            "kinds": [kind],
        }));
        ans["events"].as_array().cloned().unwrap_or_default()
    }

    pub fn local_refs(&self, prefix: &str) -> BTreeMap<String, String> {
        let out = self.inner.git_try(
            &self.inner.repo,
            &["for-each-ref", "--format=%(refname)\t%(objectname)", prefix],
        );
        assert_eq!(
            out.code, 0,
            "for-each-ref {prefix}: {} {}",
            out.out, out.err
        );
        let mut map = BTreeMap::new();
        for line in out.out.lines() {
            if let Some((r, o)) = line.split_once('\t') {
                map.insert(r.to_string(), o.to_string());
            }
        }
        map
    }
}
