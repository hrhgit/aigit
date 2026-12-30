//! 用真的 `aigit` 和 `aigit-web` 在临时仓库里跑场景，用一个小的 SSE 客户端看推送。
#![allow(dead_code, unused_imports)]

pub use aigit_test_kit::{TestRepo, wait_center_idle};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub fn web_bin() -> &'static str {
    static BIN: OnceLock<String> = OnceLock::new();
    BIN.get_or_init(|| {
        let marker = aigit_test_kit::target_bin_dir().join("aigit-web");
        aigit_test_kit::build_bin(&marker, "aigit-web", "aigit-web")
            .to_string_lossy()
            .into_owned()
    })
}

/// 和 `aigit-web` 在同一个目录里的 `aigit`；每进程首次用到时按源码变化重编一次。
pub fn aigit_bin() -> &'static Path {
    aigit_test_kit::aigit_bin(web_bin())
}

pub struct Lab {
    inner: TestRepo,
}

impl Deref for Lab {
    type Target = TestRepo;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Lab {
    /// 新仓库，`f.txt`、`g.txt` 各一行；服务听随便一个空着的端口，每秒重看一次。
    pub fn new(name: &str) -> Self {
        let inner = TestRepo::new("aigit-web-it", name, web_bin());
        inner.link_bin(web_bin(), "aigit-web");
        let lab = Self { inner };
        let repo = lab.repo();
        lab.write(&repo, "f.txt", "one\n");
        lab.write(&repo, "g.txt", "one\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab.config("aigit-web.listen", "127.0.0.1:0");
        lab.config("aigit-web.refresh", "1");
        lab.stub_card();
        lab
    }

    /// 装一个最小桩 `aigit-card`（满足 `aigit-web` 的必需插件依赖）。
    pub fn stub_card(&self) {
        let path = self.bin_dir.join("aigit-card");
        self.write_exec(
            &path,
            "#!/bin/sh\ncase \"$1\" in\nstatus) echo '{\"ok\":true,\"installed\":true,\"sent\":[],\"alarms\":[],\"held\":[]}' ;;\n*) echo '{\"ok\":true,\"cards\":[]}' ;;\nesac\n",
        );
        self.config("aigit.card.program", path.to_str().unwrap());
    }

    /// 移除测试 bin 里的指定插件（用于测缺依赖行为）。
    pub fn remove_plugin(&self, name: &str) {
        let _ = fs::remove_file(
            self.bin_dir
                .join(format!("aigit-{name}{}", std::env::consts::EXE_SUFFIX)),
        );
        let _ = self.inner.git(
            &self.repo(),
            &["config", "--unset-all", &format!("aigit.{name}.program")],
        );
    }

    pub fn repo(&self) -> PathBuf {
        self.inner.repo.clone()
    }

    /// `aigit --json <args>`：退出码是不是 0，和读成的 JSON。
    pub fn try_aigit(&self, dir: &Path, args: &[&str], input: Option<&str>) -> (bool, Value) {
        let r = self
            .inner
            .aigit_raw(dir, args, &[], input.map(str::as_bytes));
        (r.code == 0, r.json)
    }

    /// `aigit web <args>`。
    pub fn web(&self, args: &[&str]) -> Value {
        let mut full = vec!["web"];
        full.extend_from_slice(args);
        self.aigit(&self.repo(), &full)
    }

    /// 起服务并等初始数据，供检查具体内容的用例使用。
    pub fn start(&self) -> SocketAddr {
        let addr = self.start_http();
        aigit_test_kit::wait_for("初始网页数据", || {
            get_json(addr, "/api/work")["loading"] != true
        });
        addr
    }

    /// 起 HTTP 服务，无需等待采集。
    pub fn start_http(&self) -> SocketAddr {
        let r = self.web(&["start"]);
        assert_eq!(r["ok"], true, "{r}");
        let url = r["url"].as_str().unwrap();
        url.trim_start_matches("http://")
            .trim_end_matches('/')
            .parse()
            .unwrap()
    }

    /// 记下目录现在的版本，给出改动号。
    pub fn publish(&self, dir: &Path) -> String {
        let v = self.aigit(dir, &["publish"]);
        v["status"]["change"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// 装一个真的工作区插件（按源码变化编译一次后放进本测试的 bin）。
    pub fn real_plugin(&self, package: &str, bin: &str) {
        let built = aigit_test_kit::build_bin(Path::new(web_bin()), package, bin);
        self.link_bin(&built, bin);
    }

    /// 装一个假插件 `aigit-<name>`：`status` 输出 `status.json` 文件里的内容，别的什么也不做。
    /// 改那个文件就是改它的状态。
    pub fn fake_plugin(&self, name: &str, status: &str) -> PathBuf {
        let file = self.root.join(format!("{name}-status.json"));
        fs::write(&file, status).unwrap();
        let path = self.bin_dir.join(format!("aigit-{name}"));
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\nstatus) cat '{}' ;;\n--json) cat '{}' ;;\n*) cat > /dev/null ;;\nesac\n",
            file.display(),
            file.display()
        );
        self.write_exec(&path, &script);
        file
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        // 先停掉常驻服务，再由内部 `TestRepo::drop` 等中心锁释放并删除临时目录。
        let _ = self.try_aigit(&self.repo(), &["web", "stop"], None);
    }
}

/// GET 一个地址，给出状态码和正文。
pub fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    aigit_web::http::call(addr, "GET", path, &[], Duration::from_secs(10)).unwrap()
}

pub fn get_json(addr: SocketAddr, path: &str) -> Value {
    let (code, body) = get(addr, path);
    assert_eq!(code, 200, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

/// 一条推送：种类、`id`、读成 JSON 的 `data`。
#[derive(Debug, Clone)]
pub struct Push {
    pub event: String,
    pub id: Option<i64>,
    pub data: Value,
}

/// 一个 SSE 连接，像浏览器的 `EventSource` 那样读。
pub struct Sse {
    reader: BufReader<TcpStream>,
}

impl Sse {
    /// 连上 `/api/stream`；`since` 是浏览器重连时带的最后一个序号。
    pub fn open(addr: SocketAddr, since: Option<i64>) -> Self {
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut head =
            "GET /api/stream HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n"
                .to_string();
        if let Some(s) = since {
            head.push_str(&format!("Last-Event-ID: {s}\r\n"));
        }
        head.push_str("\r\n");
        (&stream).write_all(head.as_bytes()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        // 跳过回答头。
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => panic!("连接断了"),
                Ok(_) if line == "\r\n" => break,
                Ok(_) => {}
                Err(_) if Instant::now() < deadline => continue,
                Err(e) => panic!("{e}"),
            }
        }
        Self { reader }
    }

    /// 下一条推送，最多等 `within`。
    pub fn next(&mut self, within: Duration) -> Option<Push> {
        let deadline = Instant::now() + within;
        let (mut event, mut id, mut data) = (String::from("message"), None, String::new());
        let mut line = String::new();
        loop {
            if Instant::now() > deadline {
                return None;
            }
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) if !line.ends_with('\n') => continue, // 读到一半超时了，接着读
                Ok(_) => {}
                Err(_) => continue,
            }
            let text = line.trim_end_matches(['\r', '\n']).to_string();
            line.clear();
            if text.is_empty() {
                if data.is_empty() {
                    continue; // `retry:` 或注释之后的空行
                }
                let data = serde_json::from_str(&data).unwrap_or(Value::String(data));
                return Some(Push { event, id, data });
            }
            if let Some(v) = text.strip_prefix("event: ") {
                event = v.to_string();
            } else if let Some(v) = text.strip_prefix("id: ") {
                id = v.parse().ok();
            } else if let Some(v) = text.strip_prefix("data: ") {
                data.push_str(v);
            }
        }
    }

    /// 一直读，直到有一条合 `want`，最多等 `within`。读过的都给出来。
    pub fn until(
        &mut self,
        within: Duration,
        want: impl Fn(&Push) -> bool,
    ) -> (Vec<Push>, Option<Push>) {
        let deadline = Instant::now() + within;
        let mut seen = vec![];
        while Instant::now() < deadline {
            if let Some(p) = self.next(deadline - Instant::now()) {
                if want(&p) {
                    return (seen, Some(p));
                }
                seen.push(p);
            }
        }
        (seen, None)
    }
}
