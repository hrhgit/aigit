//! 只把 adapters/<id>/bundled.json 声明的宿主编进随包清单。

use serde::Deserialize;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    order: u16,
    supports_project: bool,
    generated_pattern: Option<String>,
}

fn variant(id: &str) -> String {
    assert!(
        id.starts_with(|c: char| c.is_ascii_lowercase())
            && id.len() <= 48
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "无效的随包宿主目录名 {id:?}"
    );
    let mut name = String::new();
    for word in id.split('-').filter(|s| !s.is_empty()) {
        name.push(word.as_bytes()[0].to_ascii_uppercase() as char);
        name.push_str(&word[1..]);
    }
    name
}

fn main() -> std::io::Result<()> {
    // 目录增删也要触发重建。order 决定 hosts --json 的顺序，与文件系统遍历顺序无关。
    let adapters = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../adapters");
    println!("cargo:rerun-if-changed={}", adapters.display());
    let mut hosts = BTreeMap::new();
    for entry in fs::read_dir(&adapters)? {
        let entry = entry?;
        let path = entry.path().join("bundled.json");
        if !entry.file_type()?.is_dir() || !path.try_exists()? {
            continue;
        }
        println!("cargo:rerun-if-changed={}", path.display());
        let host: Declaration = serde_json::from_slice(&fs::read(&path)?)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let id = entry.file_name().to_string_lossy().into_owned();
        if let Some(pattern) = &host.generated_pattern {
            // setup 也把该路径拼到工作目录下查找生成物。
            let rel = pattern.strip_suffix('/').unwrap_or(pattern);
            assert!(
                !rel.contains(['\\', ':', '\0', '\n', '\r'])
                    && rel.split('/').all(|part| !matches!(part, "" | "." | "..")),
                "{}: generated_pattern 必须是相对路径",
                path.display()
            );
        }
        let order = host.order;
        if let Some((other, _)) = hosts.insert(order, (id, host)) {
            panic!("{}: order {order} 与 {other} 重复", path.display());
        }
    }
    assert!(!hosts.is_empty(), "缺少 adapters/<id>/bundled.json 声明");
    let mut code = String::from("bundled_hosts! {\n");
    let mut variants = HashSet::new();
    for (id, host) in hosts.into_values() {
        let name = variant(&id);
        assert!(
            variants.insert(name.clone()),
            "重复的宿主 Rust 变体名 {name}"
        );
        let project = host.supports_project;
        let pattern = host.generated_pattern;
        writeln!(code, "    {name} => ({id:?}, {project}, {pattern:?}),").unwrap();
    }
    code.push_str("}\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("bundled.rs"), code)
}
