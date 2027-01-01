//! 每个来源一条真实管道，每批都等上一份回执。
use super::*;
use aigit_multi_kit::notify::{Event, Signal};
use aigit_test_kit::{TestRepo, wait_for};
use serde_json::json;
use std::fs;

const MAIN: &str = "refs/heads/main";

struct Lab {
    git: TestRepo,
    repo: Repo,
    commits: Vec<String>,
}

impl Lab {
    fn new(tag: &str) -> Self {
        let git = TestRepo::scratch("multi", tag);
        git.git(&git.root, &["init", "-q", "-b", "objects", "repo"]);
        git.append_gitconfig("[user]\nname = tester\nemail = tester@example.invalid\n");
        let commits = (10..=14)
            .map(|n| {
                git.git(
                    &git.repo,
                    &["commit", "--allow-empty", "-qm", &n.to_string()],
                );
                git.git(&git.repo, &["rev-parse", "HEAD"])
            })
            .collect();
        let repo = Repo::discover(&git.repo).unwrap();
        Self { git, repo, commits }
    }

    fn prepare(&self, name: &str, frames: &[String]) -> Config {
        let dir = self.repo.common_dir.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("frames"), frames.join("\n") + "\n").unwrap();
        Config {
            wait_command: Some(format!(
                r#"
                set -e
                cd "$AIGIT_MULTI_REMOTE"
                printf '%s\n' '{}'
                IFS= read -r request
                printf '%s\n' "$request" > request
                while IFS= read -r frame <&3; do
                    printf '%s\n' "$frame"
                    IFS= read -r ack
                    printf '%s\n' "$ack" >> receipts
                done 3<frames
            "#,
                json!({"protocol": PROTOCOL, "event": "ready"})
            )),
            ..Default::default()
        }
    }

    fn selection() -> Selection {
        Selection {
            branch: "main".into(),
            candidate: None,
            machines: false,
            facts: false,
            drafts: true,
        }
    }

    fn connect(&self, name: &str, frames: &[String]) -> Connection {
        let cfg = self.prepare(name, frames);
        let request = Subscribe {
            protocol: PROTOCOL,
            want: Self::selection(),
            have: Tips::from([(MAIN.into(), self.commits[0].clone())]),
        };
        Connection::open(&self.repo, &cfg, name, "local", request).unwrap()
    }

    fn stream(&self, name: &str, frames: &[String]) -> Stream {
        self.track(name, 0);
        let mut stream = Stream {
            name: name.into(),
            want: Self::selection(),
            connection: None,
            tips: Tips::new(),
            before: BTreeMap::new(),
            pushed: BTreeMap::new(),
            status: ConnectionStatus::default(),
            tries: 0,
            retry_at: None,
        };
        stream.connect(&self.repo, &self.prepare(name, frames), "local");
        assert!(stream.connection.is_some());
        stream
    }

    fn track(&self, name: &str, index: usize) {
        let tracking = refs::local_shared_main_ref(name, "main");
        self.git.git(
            &self.git.repo,
            &["update-ref", &tracking, &self.commits[index]],
        );
        assert_eq!(
            self.git.git(&self.git.repo, &["rev-parse", &tracking]),
            self.commits[index]
        );
    }

    fn round(&self, subscriptions: &mut Notifications) -> Repo {
        let _lock = crate::acquire_round_lock(&self.repo).unwrap();
        aigit_plugin_kit::git::clear_queries();
        subscriptions.for_round(&self.repo)
    }

    fn receipts(&self, name: &str) -> usize {
        let path = self.repo.common_dir.join(name).join("receipts");
        let text = fs::read_to_string(path).unwrap_or_default();
        for line in text.lines() {
            let ack: Signal = serde_json::from_str(line).unwrap();
            assert_eq!(ack.protocol, PROTOCOL);
            assert!(matches!(ack.event, Event::Received));
        }
        text.lines().count()
    }
}

fn frame(old: &str, new: &str) -> String {
    json!({"protocol": PROTOCOL, "pack_bytes": 0,
        "changes": {(MAIN): {"old": old, "new": new}}})
    .to_string()
}

#[test]
fn paused_receivers_bound_receipts_per_source() {
    let lab = Lab::new("paused-receipts");
    let mut measured = Vec::new();
    for (sources, width, batches) in [(1, 1, 4), (1, 1, 64), (3, 8, 64)] {
        let frames: Vec<_> = (0..batches)
            .map(|i| {
                let mut batch: serde_json::Value =
                    serde_json::from_str(&frame(&lab.commits[i % 2], &lab.commits[(i + 1) % 2]))
                        .unwrap();
                for n in 1..width {
                    let oid = &lab.commits[1];
                    batch["changes"][refs::version_ref(&n.to_string(), oid)] = json!({
                        "old": (i%2 == 1).then_some(oid), "new": (i%2 == 0).then_some(oid),
                    });
                }
                batch.to_string()
            })
            .collect();
        let peers: Vec<_> = (0..sources)
            .map(|n| {
                let name = format!("peer-{width}-{batches}-{n}");
                let conn = lab.connect(&name, &frames);
                (name, conn)
            })
            .collect();
        wait_for("first receipt from each peer", || {
            peers.iter().all(|(name, _)| lab.receipts(name) > 0)
        });
        std::thread::sleep(Duration::from_millis(500));
        let counts: Vec<_> = peers.iter().map(|(name, _)| lab.receipts(name)).collect();
        let mut bytes = 0;
        for (name, conn) in &peers {
            for expected in &frames {
                let Message::Update(batch) = conn.events.recv().unwrap() else {
                    panic!("invalid batch")
                };
                let batch = batch.take();
                assert_eq!(serde_json::to_value(&batch).unwrap().to_string(), *expected);
                bytes = batch
                    .changes
                    .iter()
                    .map(|(key, c)| {
                        key.len()
                            + c.old.as_ref().map_or(0, String::len)
                            + c.new.as_ref().map_or(0, String::len)
                    })
                    .sum::<usize>();
            }
            assert!(conn.events.recv().is_err());
            assert_eq!(lab.receipts(name), batches);
        }
        eprintln!(
            "{sources} x {width} refs x {batches} batches: {counts:?} receipts, {bytes} string bytes/batch, {} queued string bytes",
            bytes * counts.iter().sum::<usize>()
        );
        measured.extend(counts);
    }
    assert_eq!(measured, [1; 5]);
}

fn subscriptions(streams: Vec<Stream>) -> Notifications {
    Notifications {
        streams,
        publishing: None,
        machine: "here".into(),
    }
}

fn delivered(round: &Repo, name: &str) -> String {
    let source = &round.deliveries[name];
    assert_eq!(source.status.mode, Mode::Listening);
    source.refs.as_ref().unwrap().main.clone().unwrap()
}

#[test]
fn hot_source_cannot_drain_before_cold_or_consume_twice_while_waiting_for_lock() {
    let lab = Lab::new("hot-cold");
    let ids = &lab.commits;
    let hot: Vec<_> = ids
        .windows(2)
        .map(|pair| frame(&pair[0], &pair[1]))
        .collect();
    // 这个来源只送包头，故意等回执而不送声明的包体。
    let partial = json!({"protocol": PROTOCOL, "pack_bytes": 1, "changes": {}});
    let mut subs = subscriptions(vec![
        lab.stream("hot", &hot),
        lab.stream("slow", &[partial.to_string()]),
        lab.stream("cold", &[frame(&ids[0], &ids[4])]),
    ]);
    wait_for("two sources ready, one receiving", || {
        let slow = subs.streams[1].connection.as_ref().unwrap();
        slow.receiving.load(Ordering::Relaxed) != 0
            && lab.receipts("hot") == 1
            && lab.receipts("cold") == 1
    });
    for index in 1..=4 {
        wait_for("next delivery", || subs.changed(&lab.repo));
        if index < 4 {
            wait_for("hot source immediately refills", || {
                lab.receipts("hot") == index + 1
            });
        }
        assert!(!subs.streams[0].changed(&lab.repo));
        let round = lab.round(&mut subs);
        assert_eq!(delivered(&round, "hot"), ids[index]);
        if index == 1 {
            assert_eq!(delivered(&round, "cold"), ids[4]);
        }
        assert!(round.deliveries["slow"].refs.is_none());
        lab.track("hot", index);
    }
    assert_eq!(lab.receipts("slow"), 0);
}

#[test]
fn stale_echo_cannot_roll_back_newer_push_or_acknowledge_gap() {
    let lab = Lab::new("echo-gap");
    let ids = &lab.commits;
    let frames = [
        frame(&ids[0], &ids[1]),
        frame(&ids[1], &ids[3]),
        frame(&ids[3], &ids[4]),
        frame(&ids[1], &ids[2]),
    ];
    let mut subs = subscriptions(vec![lab.stream("origin", &frames)]);
    for index in 1..=3 {
        lab.track("origin", index);
        subs.pushed(
            &lab.repo,
            &crate::round::RoundOutcome {
                pushed_main: true,
                ..Default::default()
            },
        );
    }
    for (tip, visible, remaining) in [(1, 3, 2), (3, 3, 0), (4, 4, 0)] {
        wait_for("echo or external change", || subs.changed(&lab.repo));
        let round = lab.round(&mut subs);
        assert_eq!(subs.streams[0].tips[MAIN], ids[tip]);
        assert_eq!(
            subs.streams[0].pushed.get(MAIN).map_or(0, Vec::len),
            remaining
        );
        assert_eq!(delivered(&round, "origin"), ids[visible]);
        assert_eq!(
            lab.repo
                .read_ref("refs/remotes/origin/main")
                .unwrap()
                .unwrap(),
            ids[3]
        );
    }
    lab.track("origin", 4);
    wait_for("reject out-of-order echo", || subs.changed(&lab.repo));
    let rejected = lab.round(&mut subs);
    assert!(rejected.deliveries["origin"].status.invalid_batch);
    assert!(rejected.deliveries["origin"].refs.is_none());
    assert_eq!(lab.receipts("origin"), 3);
    assert_eq!(
        lab.repo
            .read_ref("refs/remotes/origin/main")
            .unwrap()
            .unwrap(),
        ids[4]
    );
}

#[test]
fn manual_sync_overtakes_staged_and_queued_batches_then_reconnects_from_tracking() {
    let lab = Lab::new("manual-reconnect");
    let ids = &lab.commits;
    let mut subs = subscriptions(vec![lab.stream(
        "origin",
        &[frame(&ids[0], &ids[1]), frame(&ids[1], &ids[2])],
    )]);
    wait_for("stage first", || subs.changed(&lab.repo));
    wait_for("receive second", || lab.receipts("origin") == 2);
    {
        let _lock = crate::acquire_round_lock(&lab.repo).unwrap();
        lab.track("origin", 3);
    }
    let rejected = lab.round(&mut subs);
    assert!(rejected.deliveries["origin"].status.invalid_batch);
    assert!(rejected.deliveries["origin"].refs.is_none());
    assert_eq!(
        lab.repo
            .read_ref("refs/remotes/origin/main")
            .unwrap()
            .unwrap(),
        ids[3]
    );
    let cfg = lab.prepare("origin", &[frame(&ids[3], &ids[4])]);
    assert!(subs.on_poll(&lab.repo, &cfg));
    wait_for("reconnect", || subs.changed(&lab.repo));
    let request: Subscribe =
        serde_json::from_slice(&fs::read(lab.repo.common_dir.join("origin/request")).unwrap())
            .unwrap();
    assert_eq!(request.have[MAIN], ids[3]);
    assert_eq!(delivered(&lab.round(&mut subs), "origin"), ids[4]);
}
