//! 用真的 `aigit` 和 `aigit-web` 在临时仓库里跑场景，用一个小的 SSE 客户端看推送。
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const WEB: &str = env!("CARGO_BIN_EXE_aigit-web");
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// 和 `aigit-web` 在同一个目录里的 `aigit`；单独跑这个包的测试时现编一个。
pub fn aigit_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = Path::new(WEB).parent().expect("bin dir");
        let exe = dir.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let ok = Command::new(cargo)
                .args(["build", "-p", "aigit", "--bin", "aigit"])
                .status()
                .expect("cargo build -p aigit --bin aigit");
            assert!(ok.success(), "cargo build --bin aigit failed");
        }
        exe
    })
}

pub struct Lab {
    pub root: PathBuf,
}

impl Lab {
    /// 新仓库，`f.txt`、`g.txt` 各一行；服务听随便一个空着的端口，每秒重看一次。
    pub fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-web-it-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(
            root.join("gitconfig"),
            "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        let dst = root
            .join("bin")
            .join(format!("aigit-web{}", std::env::consts::EXE_SUFFIX));
        if fs::hard_link(WEB, &dst).is_err() {
            fs::copy(WEB, &dst).unwrap();
        }
        let lab = Self { root };
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(&repo, "f.txt", "one\n");
        lab.write(&repo, "g.txt", "one\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.aigit(&repo, &["init"]);
        lab.git(&repo, &["config", "aigit-web.listen", "127.0.0.1:0"]);
        lab.git(&repo, &["config", "aigit-web.refresh", "1"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn cmd(&self, program: &Path, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null());
        // PATH 上别处装着的 aigit 和插件一概不要：这里只有 lab 的 bin。
        let foreign = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("aigit"))
        };
        let mut path = vec![self.root.join("bin")];
        let old = std::env::var_os("PATH").unwrap_or_default();
        path.extend(std::env::split_paths(&old).filter(|d| !foreign(d)));
        c.env("PATH", std::env::join_paths(path).unwrap());
        for k in [
            "AIGIT_DIR",
            "AIGIT_EXE",
            "AIGIT_HOOK",
            "AIGIT_NESTED",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            c.env_remove(k);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.cmd(Path::new("git"), dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// `aigit --json <args>`：退出码是不是 0，和读成的 JSON。
    pub fn try_aigit(&self, dir: &Path, args: &[&str], input: Option<&str>) -> (bool, Value) {
        let mut cmd = self.cmd(aigit_bin(), dir);
        cmd.arg("--json")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let v = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        (out.status.success(), v)
    }

    /// `aigit --json <args>`，要求成功。
    pub fn aigit(&self, dir: &Path, args: &[&str]) -> Value {
        let (ok, v) = self.try_aigit(dir, args, None);
        assert!(ok, "aigit {args:?}: {v}");
        v
    }

    /// `aigit web <args>`。
    pub fn web(&self, args: &[&str]) -> Value {
        let mut full = vec!["web"];
        full.extend_from_slice(args);
        self.aigit(&self.repo(), &full)
    }

    /// 起服务，给出它听的地址。
    pub fn start(&self) -> SocketAddr {
        let r = self.web(&["start"]);
        assert_eq!(r["ok"], true, "{r}");
        let url = r["url"].as_str().unwrap();
        url.trim_start_matches("http://")
            .trim_end_matches('/')
            .parse()
            .unwrap()
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.aigit(&self.repo(), &["connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// 记下目录现在的版本，给出改动号。
    pub fn publish(&self, dir: &Path) -> String {
        let v = self.aigit(dir, &["publish"]);
        v["status"]["change"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// 装一个假插件 `aigit-<name>`：`status` 输出 `status.json` 文件里的内容，别的什么也不做。
    /// 改那个文件就是改它的状态。
    pub fn fake_plugin(&self, name: &str, status: &str) -> PathBuf {
        let file = self.root.join(format!("{name}-status.json"));
        fs::write(&file, status).unwrap();
        let path = self.root.join("bin").join(format!("aigit-{name}"));
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\nstatus) cat '{}' ;;\n--json) cat '{}' ;;\n*) cat > /dev/null ;;\nesac\n",
            file.display(),
            file.display()
        );
        fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        file
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = self.try_aigit(&self.repo(), &["web", "stop"], None);
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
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
