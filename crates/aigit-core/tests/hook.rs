//! How a program from outside is run and waited for.
#![cfg(unix)]
use aigit_core::hook::{self, Ran};
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

// 86. 马上就答的程序不用等满一步（20 毫秒）：问 20 次，总共用的时间比“每次至少等一步”少。
#[test]
fn a_program_that_answers_at_once_is_not_waited_for_a_whole_step() {
    let dir = std::env::temp_dir().join(format!("aigit-test-step-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (times, step) = (20, Duration::from_millis(20));
    let start = Instant::now();
    for _ in 0..times {
        let ran = hook::run(
            Command::new("true"),
            &dir.join("ask"),
            "",
            Duration::from_secs(30),
            &|| Ok(false),
        );
        assert!(matches!(ran, Ok(Ran::Exited { status, .. }) if status.success()));
    }
    let took = start.elapsed();
    fs::remove_dir_all(&dir).unwrap();
    assert!(took < step * times, "{took:?}");
}
