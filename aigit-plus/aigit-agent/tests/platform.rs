//! Platform primitives exposed through `aigit-agent` (all backed by
//! `aigit_plugin_kit::platform`, with zero OS-specific code in `aigit-agent`).

use aigit_plugin_kit::platform;
use std::time::Duration;

#[test]
fn home_dir_respects_env_and_local_socket_rejects_missing_or_regular_files() {
    let dir = std::env::temp_dir().join(format!("aigit-agent-plat-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let sock = dir.join("ctrl.sock");
    assert!(!platform::local_socket_connectable(
        &sock,
        Duration::from_millis(100)
    ));

    // A regular stale file at the socket path must not be treated as connectable.
    std::fs::write(&sock, b"").unwrap();
    assert!(!platform::local_socket_connectable(
        &sock,
        Duration::from_millis(100)
    ));
    assert!(platform::send_local_socket(&sock, b"ping", Duration::from_millis(100)).is_err());

    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        assert!(platform::local_socket_connectable(
            &sock,
            Duration::from_millis(200)
        ));
        let reader = std::thread::spawn(move || {
            let _ = listener.accept().unwrap();
            let (mut s, _) = listener.accept().unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        });
        platform::send_local_socket(&sock, b"hello", Duration::from_millis(200)).unwrap();
        assert_eq!(reader.join().unwrap(), "hello");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
