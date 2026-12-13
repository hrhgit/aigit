use crate::hosts;
use aigit_host_kit::before_tool_peek::{Peek, check};
use aigit_host_kit::native;

#[test]
fn native_fast_path_preserves_actual_agy_noop_and_usage_errors() {
    let agy = hosts::by_name("agy").unwrap();
    let read =
        br#"{"hookEventName":"PreToolUse","toolCall":{"name":"read_file","args":{"Path":"a.rs"}}}"#;
    let skip = native::parse(&*agy, None, read, true).unwrap_err();
    assert_eq!(skip.stdout, "{\"decision\":\"allow\"}\n");
    assert!(skip.stderr.is_empty());
    assert!(native::parse(&*agy, None, read, false).is_ok());
    for fast in [true, false] {
        let error = native::parse(&*agy, Some("Stop"), read, fast).unwrap_err();
        assert_eq!(error.code, 2);
        assert!(error.stderr.contains("usage:"));
        assert!(error.stdout.is_empty());
    }
    let invalid = native::parse(&*agy, Some("PreToolUse"), b"bad-json", true).unwrap_err();
    assert_eq!(invalid.stdout, skip.stdout);
    assert!(!invalid.stderr.is_empty());
}

#[test]
fn serde_peek_skips_non_hold_and_catches_conflicts_and_escapes() {
    let claude = Box::new(aigit_host_claude::Claude);
    let big = format!(
        r#"{{"tool_input":{{"file_path":"a.rs","content":"{} \"Bash\" \"run_in_background\": true"}},"tool_name":"Edit"}}"#,
        "x".repeat(64 * 1024)
    );
    assert_eq!(
        check(&*claude, Some("PreToolUse"), big.as_bytes()),
        Peek::Skip("PreToolUse".into())
    );
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_name":"Edit","tool_input":{"name":"Bash","run_in_background":false}}"#
        ),
        Peek::Skip("PreToolUse".into())
    );
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_name":"Write","tool_input":{"file_path":"a.rs","content":"hi"}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_input":{"command":"ls"},"tool_name":"Bash"}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_name":"Agent","tool_input":{"run_in_background":true}}"#
        ),
        Peek::FullParse
    );
    // Unicode escapes are decoded properly by serde.
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_\u006eame":"Edit","tool_input":{}}"#
        ),
        Peek::Skip("PreToolUse".into())
    );
    assert_eq!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"tool_name":"Ba\u0073h","tool_input":{}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(&*claude, Some("PreToolUse"), br#"{broken json"#),
        Peek::FullParse
    );
    // Hook-name conflict is caught even on non-hold BeforeTool payloads.
    assert!(matches!(
        check(
            &*claude,
            Some("PreToolUse"),
            br#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{}}"#
        ),
        Peek::UsageError(_)
    ));
}

#[test]
fn serde_peek_handles_agy_and_dsh_whole_file_and_hold_tools() {
    let agy = hosts::by_name("agy").unwrap();
    assert_eq!(
            check(
                &*agy,
                Some("PreToolUse"),
                br#"{"toolCall":{"name":"edit_file","args":{"Replacement":"run_command IsDaemon: true"}}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
    assert_eq!(
        check(
            &*agy,
            Some("PreToolUse"),
            br#"{"toolCall":{"name":"write_to_file","args":{"TargetFile":"a.rs"}}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(
            &*agy,
            Some("PreToolUse"),
            br#"{"toolCall":{"name":"write_file","args":{"Path":"a.rs"}}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
            check(
                &*agy,
                None,
                br#"{"hookEventName":"PreToolUse","toolCall":{"name":"read_file","args":{"Path":"a.rs"}}}"#
            ),
            Peek::Skip("PreToolUse".into())
        );
    assert_eq!(
        check(
            &*agy,
            Some("PreToolUse"),
            br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(
            &*agy,
            Some("PreToolUse"),
            br#"{"toolCall":{"name":"custom","args":{"IsDaemon":true}}}"#
        ),
        Peek::FullParse
    );

    let dsh = hosts::by_name("dsh").unwrap();
    assert_eq!(
        check(
            &*dsh,
            Some("before-tool"),
            br#"{"tool_name":"subagent","tool_input":{"prompt":"hi"}}"#
        ),
        Peek::Skip("before-tool".into())
    );
    assert_eq!(
        check(
            &*dsh,
            Some("before-tool"),
            br#"{"tool_name":"write","tool_input":{"file_path":"a.rs"}}"#
        ),
        Peek::FullParse
    );
    assert_eq!(
        check(
            &*dsh,
            Some("before-tool"),
            br#"{"tool_name":"subagent","tool_input":{"run_in_background":true}}"#
        ),
        Peek::FullParse
    );
}
