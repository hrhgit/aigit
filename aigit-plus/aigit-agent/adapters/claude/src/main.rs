mod setup;

use aigit_host_claude::Claude;

const ID: &str = "claude";

fn main() {
    aigit_plugin_kit::version::handle("aigit-agent-claude", env!("CARGO_PKG_VERSION"));
    std::process::exit(
        aigit_host_kit::adapter::run_with_hook(
            &Claude,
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
        contract::{HookEvent, Host},
        frame,
        wire::Ack,
    };
    use serde_json::{Value, json};
    use std::io::{self, Write};

    fn prompt() -> HookEvent {
        Claude
            .parse(
                Some("UserPromptSubmit"),
                &json!({"session_id":"s", "prompt":"private"}),
            )
            .unwrap()
            .unwrap()
    }

    #[test]
    fn confirm_only_after_the_host_accepts_a_flushed_reply() {
        struct BrokenFlush;
        impl Write for BrokenFlush {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        for written in [true, false] {
            let mut input = concat!(
                "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"context\",\"text\":\"todo\"},\"ack\":true}\n",
                "{\"version\":1,\"ok\":true,\"confirmed\":false}\n"
            ).as_bytes();
            let mut wire = Vec::new();
            let mut native = Vec::new();
            let result = if written {
                client::exchange(&Claude, ID, &prompt(), &mut input, &mut wire, &mut native)
            } else {
                client::exchange(
                    &Claude,
                    ID,
                    &prompt(),
                    &mut input,
                    &mut wire,
                    &mut BrokenFlush,
                )
            };
            assert_eq!(result.is_ok(), written);
            let mut frames = wire.as_slice();
            let request: Value = frame::read_line(&mut frames, "request").unwrap();
            assert_eq!(request["event"]["host"], ID);
            assert!(request["event"]["raw"].is_null());
            let ack: Ack = frame::read_line(&mut frames, "ack").unwrap();
            assert_eq!(ack.written, written);
            assert!(frames.is_empty() && input.is_empty());
        }
    }

    #[test]
    fn unexpected_or_mixed_frames_never_produce_native_output() {
        for response in [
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
                    &Claude,
                    ID,
                    &prompt(),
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
