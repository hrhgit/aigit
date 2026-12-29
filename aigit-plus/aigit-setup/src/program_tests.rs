use super::*;
use crate::program_ops::prepend_path_dir;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn resolve_with(
    git: Option<&Git>,
    name: &str,
    own_dir: Option<&Path>,
    exe: Option<&Path>,
) -> Result<ProgramResolution> {
    resolve_with_root(git, name, own_dir, exe, None)
}

struct TmpDir(PathBuf);

impl TmpDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aigit-setup-program-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_exec(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    aigit_plugin_kit::platform::set_executable(path).unwrap();
}

fn bin_file(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{}", std::env::consts::EXE_SUFFIX))
}

fn init_git(root: &Path) -> Git {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let out = Command::new("git")
        .current_dir(&repo)
        .args(["init", "-q", "-b", "main"])
        .output()
        .expect("git init");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Git::discover(&repo, false).unwrap()
}

#[test]
fn standard_filename_and_prepend_path_behave_consistently() {
    assert!(is_standard_filename(
        Path::new("/opt/v1/bin/aigit-agent"),
        "aigit-agent"
    ));
    assert!(!is_standard_filename(
        Path::new("/opt/v1/bin/my-agent-wrapper"),
        "aigit-agent"
    ));
    assert!(!is_standard_filename(
        Path::new("/opt/v1/bin/aigit-agent.sh"),
        "aigit-agent"
    ));

    let cur = std::env::join_paths([Path::new("/a"), Path::new("/b")]).unwrap();
    let joined = prepend_path_dir(Path::new("/b"), Some(&cur)).unwrap();
    let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
    assert_eq!(parts, vec![PathBuf::from("/b"), PathBuf::from("/a")]);
}

#[test]
fn classifies_stale_managed_missing_and_aligned() {
    let tmp = TmpDir::new("classify-stale");
    let git = init_git(&tmp.0);

    let v1 = tmp.0.join("v1/bin");
    let v2 = tmp.0.join("v2/bin");
    for d in [&v1, &v2] {
        make_exec(&bin_file(d, "aigit"), "#!/bin/sh\nexit 0\n");
        make_exec(&bin_file(d, "aigit-setup"), "#!/bin/sh\nexit 0\n");
        make_exec(&bin_file(d, "aigit-agent"), "#!/bin/sh\nexit 0\n");
    }
    let v1_agent = bin_file(&v1, "aigit-agent");
    let v1_setup = bin_file(&v1, "aigit-setup");
    let v2_agent = bin_file(&v2, "aigit-agent");
    let v2_setup = bin_file(&v2, "aigit-setup");

    // 1. 前一次安装自动登记两个程序。
    git.set_local_config("aigit.agent.registered", v1_agent.to_str().unwrap())
        .unwrap();
    git.set_local_config("aigit.setup.registered", v1_setup.to_str().unwrap())
        .unwrap();
    let r_agent = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(r_agent.state, ProgramState::StaleManaged { .. }));
    assert!(r_agent.needs_refresh());
    let r_setup = resolve_with(Some(&git), "setup", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(r_setup.state, ProgramState::StaleManaged { .. }));

    // 2. 删除旧版 aigit 与 aigit-setup，只剩 v1/bin/aigit-agent：
    //    setup -> StaleMissing，agent 仍为 StaleManaged。
    fs::remove_file(bin_file(&v1, "aigit")).unwrap();
    fs::remove_file(&v1_setup).unwrap();
    let r_setup_gone = resolve_with(Some(&git), "setup", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(
        r_setup_gone.state,
        ProgramState::StaleMissing { .. }
    ));
    assert!(r_setup_gone.effective.is_none());
    let r_agent_shared = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(
        r_agent_shared.state,
        ProgramState::StaleManaged { .. }
    ));

    // 3. 切回 v2 后完全对齐 -> Aligned。
    git.set_local_config("aigit.agent.registered", v2_agent.to_str().unwrap())
        .unwrap();
    let r_ok = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert_eq!(r_ok.state, ProgramState::Aligned);
    assert!(!r_ok.needs_refresh());
}

#[test]
fn classifies_custom_overrides_broken_custom_and_plugin_path() {
    let tmp = TmpDir::new("classify-custom");
    let git = init_git(&tmp.0);

    let v2 = tmp.0.join("v2/bin");
    make_exec(&bin_file(&v2, "aigit"), "#!/bin/sh\nexit 0\n");
    make_exec(&bin_file(&v2, "aigit-setup"), "#!/bin/sh\nexit 0\n");
    make_exec(&bin_file(&v2, "aigit-agent"), "#!/bin/sh\nexit 0\n");
    let v2_setup = bin_file(&v2, "aigit-setup");
    git.set_local_config("aigit.setup.program", v2_setup.to_str().unwrap())
        .unwrap();

    // 1. 非标准文件名自定义包装 -> Pinned（不迁移）；删掉后 -> BrokenCustom。
    let wrapper = tmp.0.join("v2/bin/my-agent-wrapper");
    make_exec(&wrapper, "#!/bin/sh\nexit 0\n");
    git.set_local_config("aigit.agent.program", wrapper.to_str().unwrap())
        .unwrap();
    let r_wrap = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(r_wrap.state, ProgramState::Pinned));
    assert!(!r_wrap.needs_refresh());

    fs::remove_file(&wrapper).unwrap();
    let r_broken = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(
        r_broken.state,
        ProgramState::BrokenCustom { is_local: true, .. }
    ));
    assert!(r_broken.is_blocked_custom());
    assert!(!r_broken.can_run());

    // 2. 独立目录同名覆盖（无 aigit、无 hosts、不与 setup 同目录）-> Pinned。
    let standalone = bin_file(&tmp.0.join("standalone"), "aigit-agent");
    make_exec(&standalone, "#!/bin/sh\nexit 0\n");
    git.set_local_config("aigit.agent.program", standalone.to_str().unwrap())
        .unwrap();
    let r_stand = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(r_stand.state, ProgramState::Pinned));

    // 3. 声明了第三方 name 的同名程序（即使同目录有 aigit）-> Pinned。
    let third_dir = tmp.0.join("third/bin");
    make_exec(&bin_file(&third_dir, "aigit"), "#!/bin/sh\nexit 0\n");
    let third_agent = bin_file(&third_dir, "aigit-agent");
    make_exec(
        &third_agent,
        "#!/bin/sh\nif [ \"${1:-}\" = \"--version\" ]; then printf '{\"name\":\"third-agent\",\"version\":\"1.0.0\"}\\n'; fi\n",
    );
    git.set_local_config("aigit.agent.program", third_agent.to_str().unwrap())
        .unwrap();
    let r_third = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert!(matches!(r_third.state, ProgramState::Pinned));

    // 4. 显式 aigit.pluginPath 优先于本安装目录 -> Aligned。
    let pp = tmp.0.join("plugin-path");
    let pp_agent = bin_file(&pp, "aigit-agent");
    make_exec(&pp_agent, "#!/bin/sh\nexit 0\n");
    git.checked(&[
        "config",
        "--local",
        "--add",
        "aigit.pluginPath",
        pp.to_str().unwrap(),
    ])
    .unwrap();
    git.checked(&["config", "--unset", "aigit.agent.program"])
        .unwrap();
    let r_pp = resolve_with(Some(&git), "agent", Some(&v2), Some(&v2_setup)).unwrap();
    assert_eq!(r_pp.state, ProgramState::Aligned);
    assert_eq!(r_pp.selected().unwrap(), pp_agent);
}
