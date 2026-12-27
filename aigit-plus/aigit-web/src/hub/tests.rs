use super::*;
use aigit_plugin_kit::git::Git;
use std::path::PathBuf;

fn test_hub(refresh: Option<Duration>) -> Arc<Hub> {
    let source = Source {
        cwd: PathBuf::new(),
        git: Git {
            common_dir: PathBuf::new(),
            data_dir: PathBuf::new(),
            config_error: None,
        },
        timeout: Duration::from_secs(1),
        landings: 1,
    };
    Arc::new(Hub {
        source,
        refresh,
        inner: Mutex::new(Inner {
            seq: 0,
            state: Arc::new("{}".to_string()),
            work: Arc::new("{}".to_string()),
            work_rev: 1,
            turns: Arc::new(Value::Null),
            clients: vec![],
            next_client: 1,
            dirty: false,
            demand: false,
            round_gen: 0,
            refreshed_at: Instant::now(),
            stopped: false,
        }),
        wake: Condvar::new(),
        done: Condvar::new(),
    })
}

/// 回归 #35：0 客户端时 `stream()` 刚过 `ensure_fresh()`、`poke()` 进来只记了脏，
/// 随后客户端注册进来并唤醒拿数据线程；即使 `refresh = 0`（无周期轮询）也不能永久卡住。
#[test]
fn poke_between_ensure_fresh_and_stream_register_wakes_runner() {
    let hub = test_hub(None);
    let (done_tx, done_rx) = channel();
    let runner = {
        let hub = hub.clone();
        std::thread::spawn(move || {
            let ran = hub.wait_for_round();
            let _ = done_tx.send(ran);
        })
    };
    // 让拿数据线程先睡在 wait 上，再复现 ensure_fresh 返回 -> poke -> register_client 的交错。
    std::thread::sleep(Duration::from_millis(30));
    hub.ensure_fresh();
    hub.poke();
    let _client = hub.register_client().expect("client registered");
    let woke = done_rx.recv_timeout(Duration::from_secs(2));
    hub.stop();
    runner.join().unwrap();
    assert_eq!(
        woke,
        Ok(true),
        "poke 之后连上来的客户端应唤醒拿数据线程刷新"
    );
}

/// 有客户端时来了 `poke()`、最后一个客户端在刷新开始前断开，之后的 `ensure_fresh()`
/// 仍须看到未刷的变化并按需刷新。
#[test]
fn poke_before_last_client_leaves_triggers_ensure_fresh() {
    let hub = test_hub(None);
    {
        let _client = hub.register_client().expect("client registered");
        hub.poke();
    }
    let (done_tx, done_rx) = channel();
    let runner = {
        let hub = hub.clone();
        std::thread::spawn(move || {
            let ran = hub.wait_for_round();
            if ran {
                hub.finish_round();
            }
            let _ = done_tx.send(ran);
        })
    };
    let fresh = {
        let hub = hub.clone();
        std::thread::spawn(move || hub.ensure_fresh())
    };
    let woke = done_rx.recv_timeout(Duration::from_secs(2));
    hub.stop();
    runner.join().unwrap();
    fresh.join().unwrap();
    assert_eq!(woke, Ok(true), "客户端断开后遗留的 poke 应触发按需刷新");
}
