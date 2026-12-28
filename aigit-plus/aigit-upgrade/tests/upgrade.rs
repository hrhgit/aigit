//! 整条升级流程：假的发行包、假的发布网址和源码仓库，真的安装脚本。
#![cfg(target_os = "linux")]
use aigit_plugin_kit::testing::{TestRepo, copy_bin};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const BIN: &str = env!("CARGO_BIN_EXE_aigit-upgrade");

/// 打一个假包。`aigit-daemon` 只在 `current` 还指着最初那版时答旧的启动时刻。
const PACKAGE: &str = r#"#!/bin/bash
set -eu
version=$1 commit=$2 out=$3
name=aigit-$version-$(uname -m)-unknown-linux-gnu
mkdir -p "$out/stage/$name/bin" "$out/stage/$name/skills"
cd "$out/stage/$name"
cp "$INSTALL_SH" install.sh
cp "$UPGRADE" bin/aigit-upgrade
printf '#!/bin/sh\necho '"'"'{"ok":true,"commit":"%s"}'"'"'\n' "$commit" > bin/aigit
cat > bin/aigit-daemon <<'SH'
#!/bin/sh
test -e "$HOME/daemon-off" && { echo '{"ok":true,"running":false,"started":null}'; exit; }
started=9999999999
test "$(readlink "$HOME/.local/aigit/current")" = "$(cat "$HOME/daemon-version")" && started=1
echo "{\"ok\":true,\"running\":true,\"started\":$started}"
SH
chmod +x bin/*
echo "aigit $version" > RELEASE.txt
cd "$out"
tar -C stage -czf "$name.tar.gz" "$name"
rm -r stage
sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
"#;

struct Lab {
    repo: TestRepo,
    home: PathBuf,
}

impl Lab {
    /// 已经装好 `version` 的一个用户。
    fn new(name: &str, version: &str, commit: &str) -> Self {
        let mut repo = TestRepo::scratch("upgrade", name);
        let home = repo.root.clone();
        fs::create_dir_all(&repo.bin_dir).unwrap();
        repo.append_gitconfig("[user]\n\tname = t\n\temail = t@example.invalid\n");
        repo.write_exec(home.join("package"), PACKAGE);
        let install = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../release/install.sh");
        copy_bin(BIN, home.join("aigit-upgrade"));
        repo.set_env("INSTALL_SH", install.to_str().unwrap());
        repo.set_env("UPGRADE", home.join("aigit-upgrade").to_str().unwrap());
        repo.set_env("XDG_CACHE_HOME", home.join("cache").to_str().unwrap());
        let lab = Self { repo, home };
        lab.package(version, commit, "first");
        let archive = lab.archive("first", version);
        let args = ["--no-modify-path", "--from", archive.to_str().unwrap()];
        let out = lab.repo.exec(
            "sh",
            &lab.home,
            &[&[install.to_str().unwrap()], &args[..]].concat(),
            &[],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
        fs::write(lab.home.join("daemon-version"), version).unwrap();
        lab
    }

    fn package(&self, version: &str, commit: &str, out: &str) {
        let out = self.home.join(out);
        let args = [version, commit, out.to_str().unwrap()];
        let ran = self
            .repo
            .exec(self.home.join("package"), &self.home, &args, &[], None);
        assert_eq!(ran.code, 0, "{ran:?}");
    }

    fn archive(&self, dir: &str, version: &str) -> PathBuf {
        let arch = std::env::consts::ARCH;
        let name = format!("aigit-{version}-{arch}-unknown-linux-gnu.tar.gz");
        self.home.join(dir).join(name)
    }

    fn current(&self) -> String {
        let link = fs::read_link(self.home.join(".local/aigit/current")).unwrap();
        link.to_string_lossy().into_owned()
    }

    /// 和平常一样，运行 `current` 里装着的那个程序。
    fn upgrade(&self, dir: &Path, args: &[&str]) -> (i32, Value) {
        let program = self.home.join(".local/aigit/current/bin/aigit-upgrade");
        let args = [args, &["--json"]].concat();
        let out = self.repo.exec(program, dir, &args, &[], None);
        let answer = serde_json::from_str(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {} {}", out.stdout, out.stderr));
        (out.code, answer)
    }

    fn upgraded(&self, dir: &Path, args: &[&str]) -> Value {
        let (code, answer) = self.upgrade(dir, args);
        assert_eq!(code, 0, "{answer}");
        answer
    }
}

/// 照 GitHub 的样子：`/latest` 跳转到标签页，`/download/v<版本>/` 下是文件。
fn publish(files: PathBuf, latest: Arc<Mutex<&'static str>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let base = url.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let path = request.split(' ').nth(1).unwrap();
            let (head, body) = if path == "/latest" {
                let to = format!("{base}/tag/v{}", latest.lock().unwrap());
                (format!("302 Found\r\nLocation: {to}"), vec![])
            } else {
                let file = path.rsplit('/').next().unwrap();
                match fs::read(files.join(file)) {
                    Ok(body) => ("200 OK".into(), body),
                    Err(_) => ("404 Not Found".into(), vec![]),
                }
            };
            let len = body.len();
            write!(
                stream,
                "HTTP/1.1 {head}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let _ = stream.write_all(&body);
        }
    });
    url
}

#[test]
fn stable_check_upgrade_and_rollback() {
    let lab = Lab::new("stable", "0.1.0", "11111111");
    let latest = Arc::new(Mutex::new("0.2.0"));
    let url = publish(lab.home.join("web"), latest.clone());
    lab.repo
        .append_gitconfig(&format!("[aigit-upgrade]\n\turl = {url}/\n"));
    lab.package("0.2.0", "22222222", "web");
    let home = lab.home.as_path();

    let answer = lab.upgraded(home, &["--check"]);
    assert_eq!(answer["newer"], true, "{answer}");
    assert_eq!(answer["available"]["version"], "0.2.0");
    assert_eq!(lab.current(), "0.1.0");

    let answer = lab.upgraded(home, &[]);
    assert_eq!(lab.current(), "0.2.0");
    assert_eq!(
        answer,
        json!({
            "ok": true, "changed": true,
            "from": {"version":"0.1.0","commit":"11111111"},
            "to": {"version":"0.2.0","commit":"22222222"},
            "daemon": {"switched":true},
        })
    );
    let answer = lab.upgraded(home, &[]);
    assert_eq!(answer["changed"], false, "{answer}");

    // 底座没在跑就不等它。
    fs::write(home.join("daemon-off"), "").unwrap();
    let answer = lab.upgraded(home, &["--rollback"]);
    assert_eq!(answer["daemon"], Value::Null, "{answer}");
    assert_eq!(lab.current(), "0.1.0");

    // 发布的比装着的旧，不降级；下载不到时原来的还在。
    *latest.lock().unwrap() = "0.0.9";
    assert_eq!(lab.upgraded(home, &[])["changed"], false);
    *latest.lock().unwrap() = "0.3.0";
    let (code, answer) = lab.upgrade(home, &[]);
    assert_eq!((code, &answer["error"]), (1, &json!("run")), "{answer}");
    assert_eq!(lab.current(), "0.1.0");
}

#[test]
fn trunk_is_built_from_a_clean_clone() {
    let lab = Lab::new("trunk", "0.1.0", "11111111");
    fs::write(lab.home.join("daemon-off"), "").unwrap();
    let src = lab.repo.repo.clone();
    fs::create_dir_all(src.join("release")).unwrap();
    let git = |args: &[&str]| lab.repo.git(&src, args);
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&["update-ref", "refs/aigit/main", "HEAD"]);
    let (code, answer) = lab.upgrade(&src, &["--main"]);
    assert_eq!((code, &answer["error"]), (1, &json!("not_source")));

    // 源码仓库自己的打包脚本，版本号取自提交里的文件。
    fs::write(
        src.join("release/package.sh"),
        r#"test "$1 $2" = "--dev --out" || exit 1
"$HOME/package" "$(cat version)" "$(git rev-parse HEAD | cut -c1-8)" "$3""#,
    )
    .unwrap();
    let land = |version: &str| {
        fs::write(src.join("version"), version).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", version]);
        git(&["update-ref", "refs/aigit/main", "HEAD"]);
        git(&["rev-parse", "HEAD"])[..8].to_owned()
    };
    let one = land("0.1.1-dev.1");
    fs::write(src.join("version"), "没提交的改动").unwrap();
    let answer = lab.upgraded(&src, &["--main", "--check"]);
    assert_eq!(answer["available"]["commit"], json!(one), "{answer}");
    let answer = lab.upgraded(&src, &["--main"]);
    assert_eq!(answer["to"]["commit"], json!(one), "{answer}");
    assert_eq!(lab.current(), "0.1.1-dev.1");
    assert_eq!(lab.upgraded(&src, &["--main"])["changed"], false);

    // 再落地一次，沿用原来的克隆。
    let two = land("0.1.1-dev.2");
    let answer = lab.upgraded(&src, &["--main", "--keep", "1"]);
    assert_eq!(answer["to"]["commit"], json!(two), "{answer}");
    assert!(!lab.home.join(".local/aigit/0.1.0").exists());
}
