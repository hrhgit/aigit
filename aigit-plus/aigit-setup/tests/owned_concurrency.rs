//! 跨进程并发写 `aigit-generated.json` 集成测试（`aigit-setup` 与 `aigit-agent-claude`）：
//! 同一 `owner = "setup"` 下，多个进程并发执行 `owned::baseline`、`Baseline::record`、
//! `owned::refresh` 以及真实 `aigit setup` 与 `aigit setup --host claude` 安装同一工作目录时，
//! 不得丢失任一宿主的归属条目，也不得破坏其他生成者（`other`）的条目。

#[cfg(unix)]
use crate::common::{Env, manifest_path};
use aigit_plugin_kit::owned as kit_owned;
use aigit_plugin_kit::testing::wait_for_ok;
use aigit_setup::owned as setup_owned;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MODE_ENV: &str = "AIGIT_SETUP_OWNED_CONC_MODE";
const WT_ENV: &str = "AIGIT_SETUP_OWNED_CONC_WT";
const COORD_ENV: &str = "AIGIT_SETUP_OWNED_CONC_COORD";
const CLAUDE_CFG_ENV: &str = "CLAUDE_CONFIG_DIR";

const CLAUDE_REL: &str = ".claude/settings.json";
const CLAUDE_BODY: &str = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";
const AGY_ROOT: &str = ".agents/plugins/aigit-agent/";
const AGY_HOOKS_REL: &str = ".agents/plugins/aigit-agent/hooks.json";
const AGY_PLUGIN_REL: &str = ".agents/plugins/aigit-agent/plugin.json";
const AGY_STALE_REL: &str = ".agents/plugins/aigit-agent/stale.json";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-setup-owned-conc-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_file(path: &Path, label: &str) {
    wait_for_ok(label, || {
        if path.exists() {
            Ok(())
        } else {
            Err(format!("waiting for {}", path.display()))
        }
    });
}

fn write_file(wt: &Path, rel: &str, body: &str) {
    let abs = wt.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(abs, body).unwrap();
}

fn run_owned_child(mode: &str, wt: &Path, coord: &Path) {
    fs::write(coord.join(format!("ready.{mode}")), b"1").unwrap();
    wait_file(&coord.join("go"), "setup owned go barrier");
    match mode {
        "agy" => {
            for round in 0..4 {
                let targets = vec![
                    AGY_HOOKS_REL.to_string(),
                    AGY_PLUGIN_REL.to_string(),
                    AGY_STALE_REL.to_string(),
                ];
                let base = setup_owned::baseline(wt, &targets).unwrap();
                let hooks_body = format!("{{\"hooks\":{round}}}\n");
                let plugin_body = format!("{{\"name\":\"aigit-agent\",\"round\":{round}}}\n");
                write_file(wt, AGY_HOOKS_REL, &hooks_body);
                write_file(wt, AGY_PLUGIN_REL, &plugin_body);
                base.record(AGY_ROOT, |rel, bytes| {
                    (rel == AGY_HOOKS_REL && bytes == hooks_body.as_bytes())
                        || (rel == AGY_PLUGIN_REL && bytes == plugin_body.as_bytes())
                })
                .unwrap();
            }
        }
        "claude" => {
            for _ in 0..4 {
                setup_owned::refresh(wt).unwrap();
                let base = setup_owned::baseline(wt, &[CLAUDE_REL.to_string()]).unwrap();
                write_file(wt, CLAUDE_REL, CLAUDE_BODY);
                base.record(CLAUDE_REL, |_, bytes| bytes == CLAUDE_BODY.as_bytes())
                    .unwrap();
            }
        }
        "refresh" => {
            for _ in 0..12 {
                setup_owned::refresh(wt).unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        other => panic!("unexpected mode: {other}"),
    }
}

fn spawn_self(test_name: &str, mode: &str, wt: &Path, coord: &Path, claude_cfg: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args([test_name, "--exact", "--nocapture"])
        .env(MODE_ENV, mode)
        .env(WT_ENV, wt)
        .env(COORD_ENV, coord)
        .env(CLAUDE_CFG_ENV, claude_cfg)
        .spawn()
        .unwrap()
}

fn assert_child_ok(child: Child) {
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "child failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cross_process_setup_owned_baseline_record_and_refresh_do_not_drop_claims() {
    if let Ok(mode) = std::env::var(MODE_ENV) {
        let wt = PathBuf::from(std::env::var(WT_ENV).unwrap());
        let coord = PathBuf::from(std::env::var(COORD_ENV).unwrap());
        run_owned_child(&mode, &wt, &coord);
        return;
    }

    let tmp = TempDir::new("same-owner");
    let wt = tmp.0.join("wt");
    let coord = tmp.0.join("coord");
    let claude_cfg = tmp.0.join("claude-cfg");
    fs::create_dir_all(wt.join(".git")).unwrap();
    fs::write(wt.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(&coord).unwrap();
    fs::create_dir_all(&claude_cfg).unwrap();

    // Pre-seed: an unrelated owner entry and a stale setup entry (edited on disk).
    write_file(&wt, AGY_STALE_REL, "{\"edited\":true}\n");
    kit_owned::save(
        &wt,
        "other",
        vec![kit_owned::OwnedFile {
            path: "gen/other.txt".into(),
            kind: "file".into(),
            digest: kit_owned::bytes_digest(b"other"),
            root: "gen/".into(),
            owner: "other".into(),
        }],
    )
    .unwrap();
    kit_owned::save(
        &wt,
        setup_owned::OWNER,
        vec![kit_owned::OwnedFile {
            path: AGY_STALE_REL.into(),
            kind: "file".into(),
            digest: kit_owned::bytes_digest(b"original-before-edit"),
            root: AGY_ROOT.into(),
            owner: setup_owned::OWNER.into(),
        }],
    )
    .unwrap();

    let test_name = "owned_concurrency::cross_process_setup_owned_baseline_record_and_refresh_do_not_drop_claims";
    let modes = ["agy", "claude", "refresh"];
    let children: Vec<Child> = modes
        .iter()
        .map(|m| spawn_self(test_name, m, &wt, &coord, &claude_cfg))
        .collect();
    for m in &modes {
        wait_file(&coord.join(format!("ready.{m}")), "setup child ready");
    }
    fs::write(coord.join("go"), b"1").unwrap();
    for child in children {
        assert_child_ok(child);
    }

    let manifest = kit_owned::load_bound(&wt).expect("bound manifest must exist");
    assert_eq!(
        manifest.get("gen/other.txt").map(|f| f.owner.as_str()),
        Some("other"),
        "{:?}",
        manifest.files
    );
    assert!(
        manifest.get(AGY_STALE_REL).is_none(),
        "stale entry must be invalidated: {:?}",
        manifest.files
    );
    for rel in [CLAUDE_REL, AGY_HOOKS_REL, AGY_PLUGIN_REL] {
        let rec = manifest
            .get(rel)
            .unwrap_or_else(|| panic!("missing {rel} in {:?}", manifest.files));
        assert_eq!(rec.owner, setup_owned::OWNER);
        assert_eq!(manifest.prove(&wt, rel), kit_owned::Proof::Owned);
    }
}

#[cfg(unix)]
#[test]
fn cross_process_setup_and_claude_adapter_preserve_both_hosts_in_manifest() {
    let env = Env::new("owned-conc-e2e");
    env.repo.init_aigit();
    env.copy_host_package("agy");
    env.copy_host_package("claude");
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");

    let w1 = env.repo.root.join("w1");
    let coord = env.repo.root.join("coord");
    fs::create_dir_all(&coord).unwrap();
    let claude_entered = coord.join("claude-entered");
    let claude_release = coord.join("claude-release");
    let w1_canon = fs::canonicalize(&env.repo.root)
        .unwrap_or_else(|_| env.repo.root.clone())
        .join("w1");
    let claude_script = format!(
        r#"#!/bin/sh
set -eu
f=".claude/settings.json"
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "list" ]; then
  if [ -f "$f" ] && grep -q '"aigit-agent@aigit":true' "$f"; then
    printf '[{{"id":"aigit-agent@aigit","scope":"project","enabled":true,"projectPath":"%s"}}]\n' "$PWD"
  else
    printf '[]\n'
  fi
  exit 0
fi
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "install" ]; then
  if [ "$(pwd -P)" = "{w1_target}" ] && [ ! -f "{entered}" ]; then
    printf '1' > "{entered}"
    while [ ! -f "{release}" ]; do
      sleep 0.01
    done
  fi
  mkdir -p ".claude"
  printf '{{"enabledPlugins":{{"aigit-agent@aigit":true}}}}\n' > "$f"
  printf '{{"outcome":"ok"}}\n'
  exit 0
fi
if [ "${{1:-}}" = "plugin" ] && [ "${{2:-}}" = "uninstall" ]; then
  if [ -f "$f" ]; then
    printf '{{"enabledPlugins":{{}}}}\n' > "$f"
  fi
  printf '{{"outcome":"ok"}}\n'
  exit 0
fi
exit 1
"#,
        w1_target = w1_canon.display(),
        entered = claude_entered.display(),
        release = claude_release.display(),
    );
    env.write_bin("claude", &claude_script);

    // Initialize center, plugins, info/exclude, and main repo first so the concurrent
    // race on w1 isolates aigit-generated.json writes without unrelated setup races.
    let init = env.setup(&["--only", "agent"]);
    assert_eq!(init.code, 0, "{} {}", init.out, init.err);

    // Temporarily disable setup's on-event hook while connecting w1 so hooks aren't
    // pre-installed before the explicit concurrent race below.
    let rm_hook = env.repo.aigit_raw(
        &env.repo.repo,
        &["plugin", "remove", "setup", "--on-event"],
        &[],
        None,
    );
    assert_eq!(rm_hook.code, 0, "{} {}", rm_hook.out, rm_hook.err);
    let conn = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", w1.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(conn.code, 0, "{} {}", conn.out, conn.err);
    // Keep another owner's record in w1's manifest across concurrent setup runs.
    kit_owned::save(
        &w1,
        "other",
        vec![kit_owned::OwnedFile {
            path: "gen/other.txt".into(),
            kind: "file".into(),
            digest: kit_owned::bytes_digest(b"keep"),
            root: "gen/".into(),
            owner: "other".into(),
        }],
    )
    .unwrap();

    // Launch `aigit setup --host claude` (invoking `aigit-agent-claude`) and wait until it
    // is paused inside `claude plugin install` on w1 (after `owned::baseline`). Then launch
    // `aigit setup --only agent` and wait until `agy` writes its files in w1 before releasing
    // Claude so both binaries deterministically overlap on w1's `aigit-generated.json`.
    let claude_done = AtomicBool::new(false);
    let setup_done = AtomicBool::new(false);
    let (out_claude, out_setup) = std::thread::scope(|s| {
        let t_claude = s.spawn(|| {
            let out = env.setup(&["--host", "claude"]);
            claude_done.store(true, Ordering::Release);
            out
        });
        wait_for_ok("claude adapter installing in w1", || {
            if claude_entered.exists() || claude_done.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("waiting for claude adapter to enter w1")
            }
        });
        assert!(
            claude_entered.exists(),
            "claude adapter exited before reaching w1 barrier"
        );
        let t_setup = s.spawn(|| {
            let out = env.setup(&["--only", "agent"]);
            setup_done.store(true, Ordering::Release);
            out
        });
        let agy_hooks = w1.join(AGY_HOOKS_REL);
        wait_for_ok("setup writing agy files in w1", || {
            if agy_hooks.exists() || setup_done.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("waiting for aigit-setup to install agy in w1")
            }
        });
        fs::write(&claude_release, b"1").unwrap();
        (t_claude.join().unwrap(), t_setup.join().unwrap())
    });
    assert_eq!(
        out_claude.code, 0,
        "claude host setup failed:\nstdout: {}\nstderr: {}",
        out_claude.out, out_claude.err
    );
    assert_eq!(
        out_setup.code, 0,
        "setup --only agent failed:\nstdout: {}\nstderr: {}",
        out_setup.out, out_setup.err
    );

    let w1_manifest = kit_owned::load_bound(&w1).expect("w1 manifest must be valid and bound");
    assert_eq!(
        w1_manifest.get("gen/other.txt").map(|f| f.owner.as_str()),
        Some("other"),
        "{:?}",
        w1_manifest.files
    );
    assert_eq!(
        w1_manifest.prove(&w1, CLAUDE_REL),
        kit_owned::Proof::Owned,
        "{:?}",
        w1_manifest.files
    );
    assert_eq!(
        w1_manifest.prove(&w1, AGY_HOOKS_REL),
        kit_owned::Proof::Owned,
        "{:?}",
        w1_manifest.files
    );
    assert_eq!(
        w1_manifest.prove(&w1, AGY_PLUGIN_REL),
        kit_owned::Proof::Owned,
        "{:?}",
        w1_manifest.files
    );

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert!(
        chk.json["unclaimed"]
            .as_array()
            .is_none_or(|items| items.is_empty()),
        "{}",
        chk.out
    );

    let rm = env.setup(&["--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
    assert!(!w1.join(CLAUDE_REL).exists());
    assert!(!w1.join(".agents").exists());
    let after_rm = fs::read_to_string(manifest_path(&env, &w1)).unwrap();
    assert!(after_rm.contains("\"owner\": \"other\""), "{after_rm}");
    assert!(!after_rm.contains(CLAUDE_REL), "{after_rm}");
    assert!(!after_rm.contains(AGY_HOOKS_REL), "{after_rm}");
}
