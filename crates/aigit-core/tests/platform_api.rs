//! Integration tests for cross-platform helpers in `aigit_core::platform`.
use aigit_core::platform;
use std::fs::{self, OpenOptions};
use std::time::{Duration, Instant};

#[test]
fn file_identity_and_stamp_track_replacement_and_edits() {
    let dir = std::env::temp_dir().join(format!(
        "aigit-platform-id-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("f");
    assert_eq!(platform::file_identity(&path), None);
    assert_eq!(platform::file_stamp(&path), None);

    fs::write(&path, "abc").unwrap();
    let held = fs::File::open(&path).unwrap();
    let id1 = platform::file_identity(&path).unwrap();
    let st1 = platform::file_stamp(&path).unwrap();
    assert_eq!(st1.id, id1);
    assert_eq!(st1.len, 3);

    // Replacing via temp + rename while an open handle holds the old inode yields a new identity.
    let tmp = dir.join("f.tmp");
    fs::write(&tmp, "abcdef").unwrap();
    fs::rename(&tmp, &path).unwrap();
    let id2 = platform::file_identity(&path).unwrap();
    let st2 = platform::file_stamp(&path).unwrap();
    assert_ne!(id2, id1);
    assert_ne!(st2, st1);
    assert_eq!(st2.len, 6);

    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn kill_tree_terminates_process_group_without_external_kill() {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "sleep 60 & wait"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    platform::own_group(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    platform::kill_tree(&mut child);
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn lock_timeout_waits_for_release_and_times_out_when_held() {
    let path = std::env::temp_dir().join(format!(
        "aigit-platform-lock-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let open = || {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .unwrap()
    };
    let holder = open();
    holder.lock().unwrap();

    let got = platform::lock_timeout(open(), Duration::from_millis(40)).unwrap();
    assert!(got.is_none());

    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        drop(holder);
    });
    let start = Instant::now();
    let got = platform::lock_timeout(open(), Duration::from_secs(2)).unwrap();
    assert!(got.is_some());
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(got);
    t.join().unwrap();
    let _ = fs::remove_file(&path);
}

#[cfg(unix)]
#[test]
fn write_shell_script_sets_exec_bits_matching_read_bits() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!(
        "aigit-platform-chmod-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::write(&path, "").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    platform::write_shell_script(&path, "exit 0\n").unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    platform::write_shell_script(&path, "exit 0\n").unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o750
    );
    let _ = fs::remove_file(&path);
}

#[test]
fn process_alive_tracks_current_and_exited_child() {
    assert!(!platform::process_alive(0));
    assert!(platform::process_alive(std::process::id()));
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(platform::process_alive(pid));
    let _ = child.kill();
    let _ = child.wait();
    assert!(!platform::process_alive(pid));
}

/// Children of this process that are zombies, read from `/proc` (empty where there is none).
fn zombie_children() -> Vec<String> {
    let me = std::process::id();
    let Ok(tasks) = fs::read_dir(format!("/proc/{me}/task")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for t in tasks.flatten() {
        let kids = fs::read_to_string(t.path().join("children")).unwrap_or_default();
        for pid in kids.split_whitespace() {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let state = stat.rsplit(") ").next().and_then(|s| s.split(' ').next());
            if state == Some("Z") {
                out.push(pid.to_string());
            }
        }
    }
    out
}

#[test]
fn detached_logs_keep_the_previous_generation() {
    let dir = std::env::temp_dir().join(format!("aigit-log-rotate-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for name in ["queue.log", "plugin.log"] {
        let path = dir.join(name);
        let mut previous = vec![b'x'; 1 << 20];
        previous.extend_from_slice(b"\nlatest\n");
        fs::write(&path, &previous).unwrap();
        platform::spawn_detached(std::path::Path::new("git"), &["--version"], &dir, &path).unwrap();
        assert_eq!(fs::read(dir.join(format!("{name}.1"))).unwrap(), previous);
        let start = Instant::now();
        while fs::metadata(&path).unwrap().len() == 0 && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with("git version")
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

// A long-lived caller (`aigit request --stream`) starts background programs with
// `spawn_detached`: each one is reaped when it ends, none is left a zombie.
#[test]
fn spawn_detached_leaves_no_zombie() {
    let dir = std::env::temp_dir().join(format!("aigit-detached-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let git = std::path::Path::new("git");
    for _ in 0..3 {
        platform::spawn_detached(git, &["--version"], &dir, &dir.join("log")).unwrap();
    }
    let start = Instant::now();
    let done = || {
        let log = fs::read_to_string(dir.join("log")).unwrap_or_default();
        log.matches("git version").count() == 3
    };
    while !done() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(done(), "the three programs did not run");
    std::thread::sleep(Duration::from_millis(200));
    // Tests running beside this one have children of their own, which are zombies
    // for a moment before they are waited for. One that is left stays.
    let mut left = zombie_children();
    while !left.is_empty() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
        let now = zombie_children();
        left.retain(|pid| now.contains(pid));
    }
    assert_eq!(left, Vec::<String>::new());
    let _ = fs::remove_dir_all(&dir);
}
