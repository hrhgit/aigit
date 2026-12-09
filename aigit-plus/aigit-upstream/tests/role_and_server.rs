//! 统一角色规则与服务器端管理（第六轮审查 S12、S13、S15、S16、M8、M9、L3、L4 与 upformal3 unsynced_stuck）。

mod common;

use common::World;
use serde_json::json;

/// S12 + S13 + L4：
/// - 裸服务器仓漏加 `--server` 跑 `install` 必须显式拒绝，不会设 `aigit.landHere false`；
/// - 服务器仓误设 `aigit.landHere false` 时：`hello` 拒收（`lands_here_disabled`）、
///   `install --server` 拒绝、服务器 `status` 报 `lands_here_disabled` 警报；
/// - 服务器仓误跑一次 `aigit upstream` 报 `role_conflict`/`no_remote`，绝不建 `state.db`、
///   绝不写入假 `not_installed`、即使全局有 `aigit.preLand=upstream` 也绝不写 `aigit.landHere false`；
/// - 服务器 `status` 文本输出不含客户端专属行（`本机服务没在跑`、`服务器主干（上次拉到的）`）。
#[test]
fn server_role_guards_land_here_rejects_client_commands_and_renders_server_text() {
    let w = World::new("role-s12-s13-l4");
    let a = w.machine("alpha");

    // 1. S12：裸服务器漏加 `--server` 跑 `install` 被显式拒绝。
    let bad_inst = w.aigit(&w.server, &["upstream", "install", "--json"]);
    assert_ne!(
        bad_inst.code, 0,
        "裸服务器不能跑客户端 install：{}",
        bad_inst.out
    );
    assert_eq!(bad_inst.json["error"], "usage", "{}", bad_inst.out);

    // 2. 正常 `install --server` 设 `aigit-upstream.role = server`，文本输出无客户端专属行（L4）。
    let inst = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(
        w.git(
            &w.server,
            &["config", "--local", "--get", "aigit-upstream.role"]
        ),
        "server"
    );
    let human = w.aigit(&w.server, &["upstream", "status"]);
    assert_eq!(human.code, 0, "{}", human.err);
    assert!(human.out.contains("角色：服务器"), "{}", human.out);
    assert!(
        !human.out.contains("本机服务没在跑") && !human.out.contains("服务器主干（上次拉到的）"),
        "L4：服务器 status 文本不应含客户端专属行：\n{}",
        human.out
    );

    // 3. S13：在服务器仓误跑一次 `aigit upstream`（即使全局配了 aigit.preLand=upstream）：
    //    显式拒绝、不建 state.db、不写 not_installed、不写 aigit.landHere=false。
    let gcfg = w.root.join("gitconfig");
    let old_gcfg = std::fs::read_to_string(&gcfg).unwrap();
    std::fs::write(
        &gcfg,
        format!("{old_gcfg}\n[aigit]\n\tpreLand = upstream\n"),
    )
    .unwrap();
    let accidental = w.aigit(&w.server, &["upstream", "--json"]);
    assert_ne!(accidental.code, 0, "服务器跑 aigit upstream 应被拒");
    assert_eq!(
        accidental.json["error"], "role_conflict",
        "{}",
        accidental.out
    );
    assert!(
        !w.server.join("aigit/upstream/state.db").exists(),
        "S13：服务器误跑 aigit upstream 不得建 state.db"
    );
    let srv_main = w
        .aigit_in(&w.server, &["request"], Some(r#"{"op":"main"}"#))
        .json;
    assert_eq!(
        srv_main["lands"], true,
        "S13：服务器 lands 必须仍为 true：{srv_main}"
    );
    std::fs::write(&gcfg, &old_gcfg).unwrap();

    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv_st["role"], "server", "{srv_st}");
    assert_eq!(
        srv_st["alarms"],
        json!([]),
        "S13：服务器不得出现假 not_installed：{srv_st}"
    );

    // 4. S12：人为在服务器设 `aigit.landHere false`：
    //    - 服务器 status 立刻报 `lands_here_disabled` 警报且 `installed: false`；
    //    - 客户端同步在 `hello` 即被拒收（`lands_here_disabled`）；
    //    - `install --server` 也显式拒绝。
    w.git(&w.server, &["config", "--local", "aigit.landHere", "false"]);
    let srv_bad = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv_bad["installed"], false, "{srv_bad}");
    assert!(
        srv_bad["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "lands_here_disabled")),
        "S12：服务器误设 landHere=false 必须报 lands_here_disabled：{srv_bad}"
    );
    let sync_err = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(
        sync_err.code, 0,
        "S12：客户端连接 landHere=false 服务器应被拒"
    );
    assert_eq!(
        sync_err.json["error"], "lands_here_disabled",
        "S12：hello 应明确报 lands_here_disabled：{}",
        sync_err.out
    );
    let re_srv = w.aigit(&w.server, &["upstream", "install", "--server", "--json"]);
    assert_ne!(
        re_srv.code, 0,
        "S12：服务器有 landHere=false 时 install --server 必须拒绝"
    );
    assert_eq!(re_srv.json["error"], "config", "{}", re_srv.out);
}

/// S15 + S16 + M9：
/// - `ensure_land_here_compat` 不覆盖 `--global` 显式设置的 `aigit.landHere true`；
/// - local 多值 `aigit.landHere` 下 `install` 自愈不崩；
/// - `extensions.worktreeConfig` 下 `--worktree` 覆写 `aigit.landHere true` 时 `install` 显式报错不假成功；
/// - 客户端删掉 `aigit-upstream.remote` 后不被误判为服务器，报 `role_conflict`；
/// - 半安装（撤掉 `onEvent` 或 `status`）同步时报 `not_installed`。
#[test]
fn client_config_conflicts_multi_value_worktree_override_and_half_install() {
    let w = World::new("role-s15-s16-m9");
    let a = w.machine("alpha");

    // 1. S15：全局显式设为 `aigit.landHere true`，删掉 local 后同步：绝不能静默写回 false 覆盖全局配置。
    w.git(
        &a.repo,
        &["config", "--local", "--unset-all", "aigit.landHere"],
    );
    let gcfg = w.root.join("gitconfig");
    let old_gcfg = std::fs::read_to_string(&gcfg).unwrap();
    std::fs::write(&gcfg, format!("{old_gcfg}\n[aigit]\n\tlandHere = true\n")).unwrap();
    w.sync(&a);
    let local_lh = w
        .cmd(aigit_plugin_kit::platform::git_program(), &a.repo)
        .args(["config", "--local", "--get", "aigit.landHere"])
        .output()
        .unwrap();
    assert!(
        !local_lh.status.success(),
        "S15：全局显式设 true 时 ensure_land_here_compat 不得往 local 静默写 false"
    );
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "not_installed")),
        "S15：全局 true 应报 not_installed：{st}"
    );
    std::fs::write(&gcfg, &old_gcfg).unwrap();

    // 2. S15：local 多值 `aigit.landHere` 下 `install` 用 `--replace-all` 自愈，不报 exit 5。
    w.git(
        &a.repo,
        &["config", "--local", "--add", "aigit.landHere", "true"],
    );
    w.git(
        &a.repo,
        &["config", "--local", "--add", "aigit.landHere", "false"],
    );
    let fix_multi = w.aigit(&a.repo, &["upstream", "install", "--json"]);
    assert_eq!(
        fix_multi.code, 0,
        "S15：多值 local 应自愈：{} {}",
        fix_multi.out, fix_multi.err
    );
    assert_eq!(
        w.git(
            &a.repo,
            &["config", "--local", "--get-all", "aigit.landHere"]
        ),
        "false"
    );

    // 3. S15：`extensions.worktreeConfig` 开启且 `--worktree` 设 `aigit.landHere true` 时，`install` 显式报错。
    w.git(&a.repo, &["config", "extensions.worktreeConfig", "true"]);
    w.git(&a.repo, &["config", "--worktree", "aigit.landHere", "true"]);
    let wt_override = w.aigit(&a.repo, &["upstream", "install", "--json"]);
    assert_ne!(
        wt_override.code, 0,
        "S15：worktreeConfig 覆盖成 true 时 install 不得假成功：{}",
        wt_override.out
    );
    assert_eq!(wt_override.json["error"], "config", "{}", wt_override.out);
    w.git(
        &a.repo,
        &["config", "--worktree", "--unset-all", "aigit.landHere"],
    );
    w.git(&a.repo, &["config", "--unset", "extensions.worktreeConfig"]);
    assert_eq!(w.aigit(&a.repo, &["upstream", "install", "--json"]).code, 0);

    // 4. M9：撤掉 `aigit.onEvent`（半安装）后同步必须报 `not_installed`。
    w.ok(&a.repo, &["plugin", "remove", "upstream", "--on-event"]);
    w.sync(&a);
    let st_half = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st_half["installed"], false, "{st_half}");
    assert!(
        st_half["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "not_installed")),
        "M9：缺少 onEvent 应报 not_installed：{st_half}"
    );
    assert_eq!(w.aigit(&a.repo, &["upstream", "install", "--json"]).code, 0);
    w.sync(&a);

    // 5. S16：客户端删掉 `aigit-upstream.remote` 后不被误判为健康服务器，而是报 `role_conflict`。
    w.git(&a.repo, &["config", "--unset", "aigit-upstream.remote"]);
    let st_no_rem = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        st_no_rem["role"], "client",
        "S16：不得误判为 server：{st_no_rem}"
    );
    assert_eq!(st_no_rem["installed"], false, "{st_no_rem}");
    assert!(
        st_no_rem["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "role_conflict")),
        "S16：删 remote 后应报 role_conflict：{st_no_rem}"
    );
    // 运行 uninstall 干净退回单机模式（role=none, alarms=[]）。
    let un = w.aigit(&a.repo, &["upstream", "uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    let st_solo = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st_solo["role"], "none", "{st_solo}");
    assert_eq!(st_solo["alarms"], json!([]), "{st_solo}");
}

/// M8 + L3 + upformal3 `unsynced_stuck`：
/// - `aigit upstream machine ls` 与 `machine forget <前缀>` 注销退役机器，清除 `machine_offline` 与 `apart`；
/// - 服务器主干被退回后，客户端同步第 1 轮结束时服务器立刻出现 `apart:<id>`（L3，不滞后一轮）；
/// - 客户端处于 `rewound` 且存在 `settling` 请求时，`aigit upstream status` 说清哪些请求在等、为什么、怎么办。
#[test]
fn machine_forget_clears_retired_alarms_and_apart_syncs_same_pass_and_unsynced_stuck_explained() {
    let w = World::new("role-m8-l3-stuck");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);
    let a = w.machine("alpha");
    let start = w.main_of(&w.server);

    // 落一版并同步，随后服务器 git 退回 start。
    w.edit(&a, "f0.txt", 1, "will-be-rewound");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert_ne!(w.main_of(&w.server), start);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // 服务器退回 start：客户端仅同步 1 轮，本轮末尾应立刻在服务器上看到 client_apart:<alpha_id>（L3）。
    w.git(&w.server, &["update-ref", "refs/heads/main", &start]);
    w.git(&w.server, &["update-ref", "refs/aigit/main", &start]);
    w.ok(&w.server, &["queue", "ls"]);
    w.sync(&a);
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    let apart_kind = format!("client_apart:{alpha_id}");
    assert!(
        srv_st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == apart_kind)),
        "L3：客户端检出 rewound 当轮末尾服务器应立即出现 client_apart：{srv_st}"
    );

    // upformal3 unsynced_stuck：给客户端造一条 settling 行，验证 status 说清哪条在等、原因和办法。
    {
        let st_db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
        st_db
            .db
            .execute("UPDATE requests SET state='settling' WHERE entry=1", [])
            .unwrap();
    }
    let stuck_json = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        stuck_json["requests"][0]["state"], "settling",
        "{stuck_json}"
    );
    assert_eq!(
        stuck_json["requests"][0]["blocked_by"], "rewound",
        "{stuck_json}"
    );
    assert!(
        stuck_json["requests"][0]["action"]
            .as_str()
            .is_some_and(|s| s.contains("aigit upstream reset")),
        "{stuck_json}"
    );
    let stuck_text = w.aigit(&a.repo, &["upstream", "status"]).out;
    assert!(
        stuck_text.contains("受 rewound 阻塞") && stuck_text.contains("aigit upstream reset"),
        "unsynced_stuck 文本输出应说清原因和怎么办：\n{stuck_text}"
    );

    // M8：再让 alpha 看起来已掉线（last_seen 很久以前），验证 `machine ls` 与 `machine forget` 清理掉两类警报。
    let old = aigit_plugin_kit::now() - 600;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
        conn.execute(
            "UPDATE machines SET last_seen=?1 WHERE machine_id=?2",
            rusqlite::params![old, &alpha_id],
        )
        .unwrap();
    }
    let ls = w.aigit(&w.server, &["upstream", "machine", "ls", "--json"]);
    assert_eq!(ls.code, 0, "{} {}", ls.out, ls.err);
    assert_eq!(ls.json["machines"][0]["offline"], true, "{}", ls.out);

    let prefix = &alpha_id[..8];
    let fg = w.aigit(
        &w.server,
        &["upstream", "machine", "forget", prefix, "--json"],
    );
    assert_eq!(fg.code, 0, "{} {}", fg.out, fg.err);
    assert_eq!(fg.json["forgotten"], alpha_id.as_str(), "{}", fg.out);

    let srv_after = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv_after["machines"], json!([]), "{srv_after}");
    assert_eq!(
        srv_after["alarms"],
        json!([]),
        "M8：注销退役机器后 machine_offline 与 apart 应全清：{srv_after}"
    );
}
