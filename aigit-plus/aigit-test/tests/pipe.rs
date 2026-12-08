//! 标准输出接到已关掉的管道时安静退出（退出码 141，不 panic）。

mod common;

use common::Lab;
use std::process::{Command, Stdio};

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let lab = Lab::new("closed-pipe");
    for args in [&["status"][..], &["status", "--json"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = Command::new(common::AIGIT_TEST)
            .current_dir(lab.repo())
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("PATH", common::test_path([lab.root.join("bin")]))
            .args(args)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }
}
