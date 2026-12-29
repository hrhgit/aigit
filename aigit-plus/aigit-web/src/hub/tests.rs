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
            refreshing: false,
            refreshed_at: Instant::now(),
            stopped: false,
        }),
        wake: Condvar::new(),
    })
}

/// 回归 #35：0 客户端时收到 `poke()`，下一个客户端应唤醒拿数据线程。
#[test]
fn poke_before_stream_register_wakes_runner() {
    let hub = test_hub(None);
    let (done_tx, done_rx) = channel();
    let runner = {
        let hub = hub.clone();
        std::thread::spawn(move || {
            let ran = hub.wait_for_round();
            let _ = done_tx.send(ran);
        })
    };
    // 让拿数据线程先睡在 wait 上，再复现 poke -> register_client。
    std::thread::sleep(Duration::from_millis(30));
    hub.poke();
    let _client = hub.register_client().expect("client registered");
    let woke = done_rx.recv_timeout(Duration::from_secs(2));
    hub.stop();
    runner.join().unwrap();
    assert_eq!(
        woke,
        Ok(Some(Refresh::Full)),
        "poke 之后连上来的客户端应唤醒拿数据线程刷新"
    );
}

/// 最后一个客户端在刷新开始前断开，之后的读请求仍应触发刷新。
#[test]
fn poke_before_last_client_leaves_triggers_background_refresh() {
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
            if let Some(refresh) = ran {
                hub.finish_round(refresh);
            }
            let _ = done_tx.send(ran);
        })
    };
    assert_eq!(hub.state().as_str(), "{}");
    let woke = done_rx.recv_timeout(Duration::from_secs(2));
    hub.stop();
    runner.join().unwrap();
    assert_eq!(
        woke,
        Ok(Some(Refresh::Full)),
        "客户端断开后遗留的 poke 应触发按需刷新"
    );
}
