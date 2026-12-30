//! 打包和安装时把提交号前 8 位与脏状态写进程序，由 `AIGIT_BUILD_COMMIT`、`AIGIT_BUILD_DIRTY` 传入。
//! 平时编译没传，写 `unknown`。这里不去问 Git：盯着 HEAD 和暂存区的话，提交、落地或
//! 一次 `git status` 都会让依赖它的包全部重编。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AIGIT_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=AIGIT_BUILD_DIRTY");
    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=AIGIT_BUILD_TARGET={target}");
    }

    let read = |name| {
        let value: String = std::env::var(name).unwrap_or_default();
        value.trim().to_string()
    };
    let commit = match read("AIGIT_BUILD_COMMIT") {
        s if s.is_empty() => "unknown".to_string(),
        s => s.chars().take(8).collect(),
    };
    let dirty = matches!(
        read("AIGIT_BUILD_DIRTY").to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    );
    println!("cargo:rustc-env=AIGIT_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=AIGIT_BUILD_DIRTY={}", u8::from(dirty));
}
