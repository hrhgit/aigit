//! 形式化对照审查 S5：`main_in` 带着本机看到的服务器主干（`base`）。拉回主干到送上
//! 去之间服务器被 git 退回，退掉的提交不会被悄悄送回去：服务器的 `advance` 看到主干已经
//! 不在 `base` 后面，不收（`rewound`）。这里退回在 `main_in` 之前，服务器自己记的退回
//! 位置（`rewound_tips`）先拦下；退回落在 `main_in` 核对完、移主干之前的那一下，靠的是
//! 内核 `advance` 每次移主干前对 `base` 的核对（内核的测试见验收 178）。

use crate::net::Faults;
use crate::world::Sim;
use serde_json::json;

#[test]
fn main_in_refuses_what_the_server_put_back_meanwhile() {
    let mut sim = Sim::new("gap-base", 1, 26);
    let repo = sim.ms[0].repo.clone();
    let server = sim.w.server.clone();
    let start = sim.w.main_of(&server);
    // 本机 main 分支上一个 git 提交 c1，同步送上去。
    std::fs::write(repo.join("c1.txt"), "c1\n").unwrap();
    sim.w.git(&repo, &["add", "c1.txt"]);
    sim.w.git(&repo, &["commit", "-q", "-m", "c1"]);
    sim.w.ok(&repo, &["status"]);
    sim.pass(0, Faults::none(), None).unwrap();
    let c1 = sim.w.main_of(&server);
    assert_ne!(c1, start, "c1 进了服务器主干");

    // 本机在 c1 上又做 c2，推上去了；送 `main_in` 之前服务器被退回到 c1 之前。
    std::fs::write(repo.join("c2.txt"), "c2\n").unwrap();
    sim.w.git(&repo, &["add", "c2.txt"]);
    sim.w.git(&repo, &["commit", "-q", "-m", "c2"]);
    let c2 = sim.w.git(&repo, &["rev-parse", "HEAD"]);
    let into = format!("{c2}:refs/aigit/upstream/in/test");
    sim.w
        .git(&repo, &["push", "-q", server.to_str().unwrap(), &into]);
    sim.w
        .git(&server, &["update-ref", "refs/aigit/main", &start]);

    let said = sim.server.handle(&json!({
        "op": "main_in", "commit": c2, "machine": "test", "base": c1,
    }));
    assert_eq!(said["ok"], false, "{said}");
    assert_eq!(said["error"], "rewound", "{said}");
    assert_eq!(sim.w.main_of(&server), start, "退掉的 c1 没有被送回去");
}
