#![cfg(target_os = "linux")]

use crate::common::{Lab, make_tagged_cache, process_snapshot};
use aigit_plugin_kit::platform;
use std::fs;
use std::process::{Child, Command, Stdio};

struct Cat(Child);

impl Drop for Cat {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

#[test]
fn only_the_live_executable_keeps_its_cache() {
    let lab = Lab::new("deleted-executable");
    let cache = make_tagged_cache(&lab.repo(), "target", 100, 4096);
    let exe = cache.join("cat");
    aigit_plugin_kit::testing::copy_bin("/bin/cat", &exe);
    let cat = Cat(Command::new(&exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap());
    let pid = cat.0.id();
    process_snapshot(&lab, &[pid], 0);
    let active = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(active.json["kept"][0]["reason"], "open", "{}", active.out);
    assert!(exe.exists());

    let replacement = lab.root.join("new-cat");
    fs::copy("/bin/cat", &replacement).unwrap();
    fs::rename(replacement, &exe).unwrap();
    let table = platform::read_process_table().unwrap();
    let old = table.procs.iter().find(|proc| proc.pid == pid).unwrap();
    assert_eq!(old.exe.as_ref(), Some(&exe));
    assert!(old.exe_unlinked);
    assert!(!old.files_in_use().any(|p| p == exe));

    process_snapshot(&lab, &[pid], 0);
    let clean = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(
        clean.json["cleaned"].as_array().unwrap().len(),
        1,
        "{}",
        clean.out
    );
    assert!(!cache.exists());
}
