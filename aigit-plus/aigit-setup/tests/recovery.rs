//! 集成测试：显式恢复路径（`--remove --purge` 清除不支持格式中心、`--repair` 补认领与清理失效本地 `.program`）。

use crate::common::{Env, MERGING_CLAUDE, is_ignored, manifest_path, setup_bin, step};
use std::fs;
#[cfg(unix)]
use std::io::{Seek, SeekFrom, Write};
use std::process::Command;

const PLUGIN_ONLY: &str = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";

#[test]
fn registered_agent_with_stale_directory_state_needs_explicit_repair() {
    let env = Env::new("agent-format");
    env.fake_codex();
    assert_eq!(env.setup(&["--only", "agent", "--global"]).code, 0);
    env.repo.settle();
    let dir = env
        .repo
        .git(&env.repo.repo, &["rev-parse", "--show-toplevel"]);
    let key = aigit_plugin_kit::util::fnv1a64(dir.trim().as_bytes());
    let states = env.repo.data_dir().join("agent/dirs");
    fs::create_dir_all(&states).unwrap();
    let path = states.join(format!("{key:016x}.json"));
    let bytes = serde_json::to_vec(&serde_json::json!({"format": 11, "dir": dir.trim()})).unwrap();
    fs::write(&path, &bytes).unwrap();

    for args in [
        &["--check", "--global"][..],
        &["--check", "--global", "--host", "codex"],
    ] {
        let check = env.setup(args);
        assert_eq!(check.code, 1, "{}", check.out);
        assert!(
            check.json["problems"].as_array().unwrap().iter().any(|p| {
                p.as_str().is_some_and(|text| {
                    text.contains("setup --repair") && text.contains(dir.trim())
                })
            }),
            "{}",
            check.out
        );
    }
    let ordinary = env.setup(&[]);
    assert_eq!(ordinary.code, 1, "{}", ordinary.out);
    let dry = env.setup(&["--repair", "--dry-run"]);
    assert_eq!(dry.code, 0, "{}", dry.out);
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "planned");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let fix = env.setup(&["--repair"]);
    assert_eq!(fix.code, 0, "{}", fix.out);
    assert_eq!(step(&fix.json, "plugin:agent")["status"], "done");
    assert!(!path.exists());
    assert_eq!(env.setup(&["--check"]).code, 0);
    assert_eq!(
        env.setup(&["--check", "--global", "--host", "codex"]).code,
        0
    );
    assert_eq!(
        step(&env.setup(&["--repair"]).json, "plugin:agent")["status"],
        "skip"
    );
}

#[test]
fn setup_repairs_incompatible_test_db_when_status_cannot_open_it() {
    let env = Env::new("test-format");
    assert_eq!(env.setup(&["--only", "test"]).code, 0);
    env.repo.settle();
    let dir = env.repo.data_dir().join("test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT); INSERT INTO meta VALUES('format','2');").unwrap();
    drop(db);
    let original = fs::read(&path).unwrap();
    let failed = env.setup(&["--check"]);
    assert_eq!(failed.code, 1, "{}", failed.out);
    assert_eq!(failed.json["plugins"][0]["registered"], true);
    let dry = env.setup(&["--repair", "--dry-run"]);
    assert_eq!(step(&dry.json, "plugin:test")["status"], "planned");
    assert_eq!(fs::read(&path).unwrap(), original);
    let fix = env.setup(&["--repair"]);
    assert_eq!(fix.code, 0, "{}", fix.out);
    assert_eq!(step(&fix.json, "plugin:test")["changed"], true);
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn repair_preserves_damaged_confirmed_data_and_check_points_to_a_backup() {
    let env = Env::new("damaged-native");
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    env.repo.connect("w");
    env.repo.settle();
    let db = env.repo.data_dir().join("state.db");
    let mut bytes = fs::read(&db).unwrap();
    let synced = u64::from_ne_bytes(bytes[24..32].try_into().unwrap()) as usize;
    assert!(synced > 0);
    bytes[4096 + synced - 1] ^= 1;
    fs::write(&db, &bytes).unwrap();
    let check = env.setup(&["--check"]);
    assert_eq!(check.code, 1, "{}", check.out);
    assert_eq!(check.json["center"]["error"], "db");
    assert!(
        check.json["center"]["hint"]
            .as_str()
            .unwrap()
            .contains("备份")
    );
    let fix = env.setup(&["--repair"]);
    assert_eq!(fix.code, 1, "{}", fix.out);
    assert_eq!(fix.json["error"], "db");
    assert_eq!(fs::read(&db).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn remove_purge_clears_unsupported_format_center_while_normal_commands_refuse() {
    let env = Env::new("purge-unsupported-format");
    let repo = &env.repo.repo;
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    env.repo.settle();

    // 模拟一个明确不兼容的中心格式。Native 存储的格式标识在文件头，
    // 改动临时仓库刚生成的副本，不把 Native 文件当作 SQLite 读取。
    let db = env.repo.data_dir().join("state.db");
    assert!(db.is_file());
    let original = fs::read(&db).unwrap();
    assert!(original.starts_with(b"AIGITDB2"));
    let mut unsupported = original.clone();
    unsupported[..8].copy_from_slice(b"AIGITDB1");
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&db)
        .unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&unsupported[..8]).unwrap();
    file.sync_all().unwrap();
    drop(file);
    assert_eq!(fs::read(&db).unwrap(), unsupported);

    // 1. `--check` 报告 `format` 错误并给出 `--remove --purge` 恢复提示。
    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 1, "{}", chk.out);
    assert_eq!(chk.json["center"]["error"], "format");
    assert!(
        chk.json["center"]["hint"]
            .as_str()
            .unwrap_or("")
            .contains("--remove --purge"),
        "{}",
        chk.out
    );

    // 2. 普通 `setup`、`--dry-run` 与不带 `--purge` 的 `--remove` 仍然安全拒绝、保留原数据。
    for args in [
        &["--only", "agent"][..],
        &["--only", "agent", "--dry-run"],
        &["--remove"],
    ] {
        let out = env.setup(args);
        assert_eq!(out.code, 1, "{args:?}: {}", out.out);
        assert_eq!(out.json["error"], "format", "{args:?}: {}", out.out);
        assert!(db.is_file(), "{args:?} must preserve unsupported center");
        assert_eq!(
            fs::read(&db).unwrap(),
            unsupported,
            "{args:?} rewrote the center"
        );
    }

    // 3. `--remove --purge --dry-run` 预演可清除，不动磁盘。
    let purge_dry = env.setup(&["--remove", "--purge", "--dry-run"]);
    assert_eq!(purge_dry.code, 0, "{} {}", purge_dry.out, purge_dry.err);
    assert_eq!(step(&purge_dry.json, "purge")["status"], "planned");
    assert!(db.is_file());
    assert_eq!(fs::read(&db).unwrap(), unsupported);

    // 4. `--remove --purge` 就地清干净中心、refs/aigit/*、钩子与插件登记，之后 `aigit setup` 一条命令重建。
    let purge = env.setup(&["--remove", "--purge"]);
    assert_eq!(purge.code, 0, "{} {}", purge.out, purge.err);
    assert_eq!(step(&purge.json, "purge")["status"], "done");
    assert!(!env.repo.data_dir().exists());
    assert!(!repo.join(".git/hooks/post-commit").exists());
    assert!(
        env.repo
            .git(repo, &["for-each-ref", "refs/aigit/"])
            .trim()
            .is_empty()
    );

    let rebuilt = env.setup(&["--only", "agent"]);
    assert_eq!(rebuilt.code, 0, "{} {}", rebuilt.out, rebuilt.err);
    assert_eq!(env.setup(&["--check"]).code, 0);
}

#[test]
fn repair_adopts_pure_plugin_settings_and_updates_exclude_while_preserving_user_edits() {
    let env = Env::new("repair-adopt");
    env.copy_host_package("claude");
    env.write_bin("claude", MERGING_CLAUDE);

    // 1. 先正常安装一次建立 Claude 本地市场，再模拟丢失生成物清单与 info/exclude 的现场。
    let init = env.setup(&["--only", "agent"]);
    assert_eq!(init.code, 0, "{} {}", init.out, init.err);
    fs::remove_file(manifest_path(&env, &env.repo.repo)).unwrap();
    fs::write(env.repo.repo.join(".git/info/exclude"), "").unwrap();

    // 普通重跑：不会把无清单的 `.claude/settings.json` 补认领，也不强行忽略。
    let r1 = env.setup(&["--only", "agent"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert!(!manifest_path(&env, &env.repo.repo).exists());
    assert!(!is_ignored(&env, &env.repo.repo, ".claude/settings.json"));

    // `--repair --dry-run` 只读预览将补认领纯插件文件，不写清单。
    let dry = env.setup(&["--only", "agent", "--repair", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "owned")["status"], "planned");
    let dry_note = step(&dry.json, "owned")["note"].as_str().unwrap_or("");
    assert!(dry_note.contains("将补认领"), "{dry_note}");
    assert!(!manifest_path(&env, &env.repo.repo).exists());

    // `--repair` 一条命令补认领纯插件 `.claude/settings.json` 并同步恢复 `info/exclude`。
    let rep = env.setup(&["--only", "agent", "--repair"]);
    assert_eq!(rep.code, 0, "{} {}", rep.out, rep.err);
    assert_eq!(step(&rep.json, "owned")["status"], "done");
    let m = fs::read_to_string(manifest_path(&env, &env.repo.repo)).unwrap();
    assert!(m.contains(".claude/settings.json"), "{m}");
    assert!(is_ignored(&env, &env.repo.repo, ".claude/settings.json"));

    // 2. 连一个含用户键的工作目录：即使 `--repair` 绝不误认领用户改过的配置，卸载也完整保留。
    let wt_user = env.repo.connect("wt-user");
    let user_cfg = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true},\"model\":\"mine\"}\n";
    env.repo.write(&wt_user, ".claude/settings.json", user_cfg);
    let rep2 = env.setup(&["--only", "agent", "--repair"]);
    assert_eq!(rep2.code, 0, "{} {}", rep2.out, rep2.err);
    let m_user = fs::read_to_string(manifest_path(&env, &wt_user)).unwrap_or_default();
    assert!(!m_user.contains(".claude/settings.json"), "{m_user}");
    assert_eq!(env.setup(&["--remove"]).code, 0);
    let kept = env.repo.read(&wt_user, ".claude/settings.json");
    assert!(kept.contains("\"model\":\"mine\""), "{kept}");
    assert!(!env.repo.repo.join(".claude/settings.json").exists());
    let _ = PLUGIN_ONLY;
}

#[test]
fn repair_clears_broken_local_standard_program_but_still_refuses_custom_wrapper() {
    let env = Env::new("repair-program");
    let repo = &env.repo.repo;
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);

    // 1. 失效的本地标准名 `aigit.agent.program`（如旧版移动目录留下）：
    //    普通 setup 拒绝并提示 `--repair`，加 `--repair` 一条命令恢复。
    let dead_std = env.repo.root.join("old-v0/bin/aigit-agent");
    env.repo.git(
        repo,
        &[
            "config",
            "--local",
            "aigit.agent.program",
            dead_std.to_str().unwrap(),
        ],
    );
    let blocked = env.setup(&["--only", "agent"]);
    assert_eq!(blocked.code, 1, "{}", blocked.out);
    assert!(
        blocked.json["hint"]
            .as_str()
            .unwrap_or("")
            .contains("aigit setup --repair"),
        "{}",
        blocked.out
    );

    let dry = env.setup(&["--only", "agent", "--repair", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "plugin:agent")["status"], "planned");
    assert_eq!(
        env.repo
            .git(repo, &["config", "--local", "aigit.agent.program"]),
        dead_std.to_str().unwrap()
    );

    let fixed = env.setup(&["--only", "agent", "--repair"]);
    assert_eq!(fixed.code, 0, "{} {}", fixed.out, fixed.err);
    assert_ne!(
        env.repo
            .git_try(repo, &["config", "--local", "aigit.agent.program"])
            .code,
        0
    );
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 2. 失效的本地标准名 `aigit.setup.program`：直调 `aigit-setup --repair` 同样可清并恢复。
    let dead_setup = env.repo.root.join("old-v0/bin/aigit-setup");
    env.repo.git(
        repo,
        &[
            "config",
            "--local",
            "aigit.setup.program",
            dead_setup.to_str().unwrap(),
        ],
    );
    let direct = Command::new(setup_bin())
        .current_dir(repo)
        .env("PATH", &env.path_env)
        .env("AIGIT_EXE", &env.repo.aigit)
        .args(["--only", "agent", "--repair", "--json"])
        .output()
        .expect("run aigit-setup directly");
    assert!(
        direct.status.success(),
        "{} {}",
        String::from_utf8_lossy(&direct.stdout),
        String::from_utf8_lossy(&direct.stderr)
    );
    assert_ne!(
        env.repo
            .git_try(repo, &["config", "--local", "aigit.setup.program"])
            .code,
        0
    );
    assert_eq!(env.setup(&["--check"]).code, 0);

    // 3. 自定义非标准名包装脚本即使加 `--repair` 仍拒绝覆盖。
    let custom = env.repo.root.join("my-custom-wrapper.sh");
    env.repo.git(
        repo,
        &[
            "config",
            "--local",
            "aigit.agent.program",
            custom.to_str().unwrap(),
        ],
    );
    let refused = env.setup(&["--only", "agent", "--repair"]);
    assert_eq!(refused.code, 1, "{}", refused.out);
    assert_eq!(refused.json["error"], "config");
    assert_eq!(
        env.repo
            .git(repo, &["config", "--local", "aigit.agent.program"]),
        custom.to_str().unwrap()
    );
}
