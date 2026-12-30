//! Optional Rust client for one v1 exchange. The adapter keeps the native
//! payload and owns the final write. The base owns session and delivery state.

use crate::adapter::HookError;
use crate::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, Host, Lineage, Moment, Reply, WakeCapabilities,
    WakeWitness,
};
use crate::frame;
use crate::wire::{Ack, Lookup};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, Write};

#[derive(Deserialize)]
struct Response {
    version: u32,
    ok: bool,
    lookup: Option<Lookup>,
    previous: Option<String>,
    #[serde(default)]
    tool_ids: Vec<String>,
    #[serde(default)]
    since: u64,
    reply: Option<Reply>,
    ack: Option<bool>,
    confirmed: Option<bool>,
    message: Option<String>,
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(flatten)]
    facts: HookInput,
    wake: WakeCapabilities,
    lookups: &'a [Lookup],
}

/// A child can need its parent and a main session its address. Either can
/// also have calls whose end the host never reported.
fn offered(host: &dyn Host, facts: &HookInput) -> Vec<Lookup> {
    let event = &facts.event;
    let mut lookups = Vec::new();
    if event.subagent.is_some() && host.can_resolve_lineage() {
        lookups.push(Lookup::Lineage);
    } else if matches!(facts.wake_witness, WakeWitness::Deferred { .. }) {
        lookups.push(Lookup::WakeAddress);
    }
    if matches!(
        event.moment,
        Moment::TurnStart | Moment::AfterTool | Moment::TurnEnd
    ) && host.can_tell_ended_tools()
    {
        lookups.push(Lookup::EndedTools);
    }
    lookups
}

fn receive(input: &mut impl BufRead) -> Result<Response, String> {
    let frame: Response = frame::read_line(input, "读取 aigit-agent 回复")?;
    if frame.version != CONTRACT_VERSION {
        return Err("aigit-agent 协议版本不匹配".into());
    }
    if !frame.ok {
        return Err(frame
            .message
            .unwrap_or_else(|| "aigit-agent 拒绝了请求".into()));
    }
    Ok(frame)
}

/// Return the native exit status after writing the reply and, if requested,
/// reporting exactly what was delivered. No-op bytes never settle a note.
pub fn exchange(
    host: &dyn Host,
    id: &str,
    event: &HookEvent,
    input: &mut impl BufRead,
    output: &mut impl Write,
    native_out: &mut impl Write,
) -> Result<i32, HookError> {
    let mut facts = host.normalize(event);
    facts.event.host = id.into();
    let lookups = offered(host, &facts);
    let mut unasked = lookups.clone();
    let request = Request {
        facts,
        wake: host.wake_capabilities(),
        lookups: &lookups,
    };
    frame::send(output, &request)?;
    let mut message = receive(input)?;
    // Asking for the same thing twice in place of the reply is a protocol error.
    while let Some(lookup) = message.lookup {
        let asked = unasked.iter().position(|offer| *offer == lookup);
        if asked.map(|i| unasked.remove(i)).is_none()
            || message.reply.is_some()
            || message.ack.is_some()
            || message.confirmed.is_some()
        {
            return Err("aigit-agent 请求了本次未提供的查询或混入回复".into());
        }
        let result = match lookup {
            Lookup::Lineage => json!(host.resolve_lineage(event).and_then(
                |(parent, parent_is_root)| {
                    (parent.is_some() || parent_is_root).then_some(Lineage {
                        parent,
                        parent_is_root,
                    })
                }
            )),
            Lookup::WakeAddress => {
                json!(host.wake_address_with_prev(event, message.previous.as_deref()))
            }
            Lookup::EndedTools => json!(host.ended_tools(event, &message.tool_ids, message.since)),
        };
        frame::send(
            output,
            &json!({"version":CONTRACT_VERSION,"lookup":lookup,"result":result}),
        )?;
        message = receive(input)?;
    }
    let (None, None, Some(reply), Some(ack)) = (
        message.lookup,
        message.confirmed,
        message.reply,
        message.ack,
    ) else {
        return Err("aigit-agent 没有返回完整的回复".into());
    };
    if !request.facts.replies.allows(&reply) || (ack && matches!(reply.non_empty(), Reply::Nothing))
    {
        return Err("本次调用无法交付 aigit-agent 回复".into());
    }
    let (rendered, carries_reply) = host.render_for_delivery(event, &reply);
    let written = native_out
        .write_all(rendered.stdout.as_bytes())
        .and_then(|()| native_out.flush());
    if ack {
        frame::send(
            output,
            &Ack {
                version: CONTRACT_VERSION,
                written: written.is_ok() && carries_reply,
            },
        )?;
        let result = receive(input)?;
        if result.confirmed.is_none()
            || result.lookup.is_some()
            || result.reply.is_some()
            || result.ack.is_some()
        {
            return Err("无法核对写出回执".into());
        }
        // A newer session or a replacement note can legitimately invalidate this receipt.
    }
    written.map_err(HookError::native_output)?;
    if !rendered.stderr.is_empty() {
        eprint!("{}", rendered.stderr);
    }
    Ok(rendered.code)
}
