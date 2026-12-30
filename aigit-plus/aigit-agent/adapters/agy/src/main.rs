mod setup;

use aigit_host_agy::{Agy, ID};

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    std::process::exit(
        aigit_host_kit::adapter::run_with_hook(
            &Agy,
            setup::run,
            Some(aigit_agent::run_bundled_hook),
        )
        .unwrap_or_else(|e| {
            aigit_plugin_kit::warn!("{ID}: {e}");
            1
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_host_kit::{
        client,
        contract::{HookEvent, Host, Reply},
        frame,
        wire::Ack,
    };
    use serde_json::{Value, json};
    use std::io::{self, Write};

    fn pre_invocation() -> HookEvent {
        Agy.parse(
            Some("PreInvocation"),
            &json!({
                "hookEventName": "PreInvocation",
                "conversationId": "c1",
                "rootConversationId": "c1",
                "invocationNum": 1,
                "lastUserInput": "private prompt"
            }),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn confirm_only_after_flushed_native_reply_on_pre_invocation_and_stop() {
        struct BrokenFlush;
        impl Write for BrokenFlush {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let stop = Agy
            .parse(
                Some("Stop"),
                &json!({
                    "hookEventName": "Stop",
                    "conversationId": "c1",
                    "rootConversationId": "c1",
                    "terminationReason": "NO_TOOL_CALL",
                    "fullyIdle": true
                }),
            )
            .unwrap()
            .unwrap();
        let cases = [
            (
                pre_invocation(),
                "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"context\",\"text\":\"todo\"},\"ack\":true}\n\
                 {\"version\":1,\"ok\":true,\"confirmed\":false}\n",
                "injectSteps",
            ),
            (
                stop,
                "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"continue\",\"reason\":\"keep going\"},\"ack\":true}\n\
                 {\"version\":1,\"ok\":true,\"confirmed\":false}\n",
                "\"decision\":\"continue\"",
            ),
        ];
        for (event, response, needle) in cases {
            for written in [true, false] {
                let mut input = response.as_bytes();
                let mut wire = Vec::new();
                let mut native = Vec::new();
                let result = if written {
                    client::exchange(&Agy, ID, &event, &mut input, &mut wire, &mut native)
                } else {
                    client::exchange(&Agy, ID, &event, &mut input, &mut wire, &mut BrokenFlush)
                };
                assert_eq!(result.is_ok(), written);
                if written {
                    let rendered = String::from_utf8(native).unwrap();
                    assert!(rendered.contains(needle), "{rendered}");
                }
                let mut frames = wire.as_slice();
                let request: Value = frame::read_line(&mut frames, "request").unwrap();
                assert_eq!(request["event"]["host"], ID);
                assert!(request["event"]["raw"].is_null());
                let ack: Ack = frame::read_line(&mut frames, "ack").unwrap();
                assert_eq!(ack.written, written);
                assert!(frames.is_empty() && input.is_empty());
            }
        }
    }

    #[test]
    fn deferred_wake_address_and_native_pre_tool_allow_stay_separate_from_delivery() {
        let event = Agy
            .parse(
                Some("PreToolUse"),
                &json!({
                    "conversationId": "s",
                    "artifactDirectoryPath": "test-app/brain/s/task",
                    "toolCall": {"name": "run_command", "args": {"CommandLine": "pwd"}},
                }),
            )
            .unwrap()
            .unwrap();
        let (noop, delivered) = Agy.render_for_delivery(&event, &Reply::Nothing);
        assert!(!delivered);
        assert_eq!(noop.stdout, "{\"decision\":\"allow\"}\n");
        let mut replies = concat!(
            "{\"version\":1,\"ok\":true,\"lookup\":\"wake_address\",\"previous\":\"test-app\"}\n",
            "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"nothing\"},\"ack\":false}\n"
        )
        .as_bytes();
        let mut wire = Vec::new();
        let mut native = Vec::new();
        let code =
            client::exchange(&Agy, ID, &event, &mut replies, &mut wire, &mut native).unwrap();
        assert_eq!(code, 0);
        assert_eq!(native, noop.stdout.as_bytes());
        let mut lines = wire.as_slice();
        let request: Value = frame::read_line(&mut lines, "request").unwrap();
        assert_eq!(request["lookups"], json!(["wake_address"]));
        assert_eq!(request["wake_witness"]["hint"], "test-app");
        let answer: Value = frame::read_line(&mut lines, "answer").unwrap();
        assert_eq!(
            answer,
            json!({"version":1,"lookup":"wake_address","result":null})
        );
        assert!(lines.is_empty() && replies.is_empty());
    }

    #[test]
    fn unexpected_or_mixed_frames_never_produce_native_output() {
        for response in [
            json!({"version":2, "ok":true, "reply":{"kind":"nothing"}, "ack":false}),
            json!({"version":1, "ok":true, "lookup":"lineage"}),
            json!({"version":1, "ok":true, "reply":{"kind":"deny","reason":"x"},"ack":true}),
            json!({"version":1, "ok":true, "reply":{"kind":"nothing"},"ack":true}),
            json!({"version":1, "ok":true, "reply":{"kind":"context","text":"x"},"confirmed":true,"ack":true}),
        ] {
            let mut output = Vec::new();
            let mut wire = Vec::new();
            let bytes = frame::encode(&response).unwrap();
            assert!(
                client::exchange(
                    &Agy,
                    ID,
                    &pre_invocation(),
                    &mut bytes.as_slice(),
                    &mut wire,
                    &mut output
                )
                .is_err()
            );
            assert!(output.is_empty());
            assert_eq!(wire.iter().filter(|&&b| b == b'\n').count(), 1);
        }
    }
}
