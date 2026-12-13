//! Replies an external host adapter confirms after writing them out
//! (docs/plus/agent/delivery.md, "外部宿主的回执").
//!
//! A native adapter renders the reply in the process that decided it. An
//! external adapter is another program: the core decides, the adapter writes
//! the native reply, and only then says it was written. So notes carried by
//! such a reply are not taken as said when decided. Each keeps its undelivered
//! state (the files it mentions wait in `due`), is marked in flight under the
//! receipt (`Note::pending`), and counts as said only when the receipt is
//! confirmed. Everything else the call did (versions, landing requests, holds,
//! session) is saved before the reply goes out and is never undone here.
//!
//! Without a receipt the mark is let go (dropped [`Receipt`], process gone, or
//! [`IN_FLIGHT_SECS`] passed) and the next hook that can carry the note says
//! it again; confirming never decides anything again.

use super::note::Note;
use crate::contract::{CONTRACT_VERSION, HookInput, NoResolvers, Reply, ReplyCapabilities};
use crate::core::hook;
use crate::core::place::Place;
use crate::core::run::now;
use crate::core::state::{self, DirState};
use aigit_plugin_kit::util::Fnv1a64;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Longest time a reply may stay unconfirmed while its process lives.
pub const IN_FLIGHT_SECS: u64 = 30;

/// A note handed to an external adapter, waiting for the write receipt.
/// Absent in older state files: nothing is in flight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pending {
    /// The receipt it waits for.
    pub id: String,
    /// The process holding the receipt; once it is gone, nothing will come.
    pub pid: u32,
    /// In flight until then at the latest.
    pub until: u64,
    /// `session.session_gen` when handed out: a later session does not confirm it.
    pub session_gen: u64,
    /// What was handed out (`fingerprint`): a note changed since is said again.
    pub of: u64,
    /// Files to count as told once confirmed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<String>,
    /// Said as a whole (todos, one-shot and unattached notes): finished once confirmed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

impl Pending {
    fn is_process_live(&self, at: u64) -> bool {
        at < self.until
            && (self.pid == std::process::id() || crate::platform::is_process_alive(self.pid))
    }

    pub(super) fn matches_note(&self, note: &Note) -> bool {
        matches_fingerprint(note, self.of)
    }

    pub(super) fn is_live(&self, note: &Note, at: u64) -> bool {
        self.is_process_live(at) && self.matches_note(note)
    }

    pub(super) fn is_live_for(&self, note: &Note, session_gen: u64, at: u64) -> bool {
        self.session_gen == session_gen && self.is_live(note, at)
    }

    pub(super) fn can_confirm(&self, note: &Note, session_gen: u64) -> bool {
        self.session_gen == session_gen && self.matches_note(note)
    }
}

/// One external hook call's claim on the notes its reply carries.
pub struct Ticket {
    id: String,
    pid: u32,
    /// `(data, dir)` of the directory whose notes this call may mark.
    place: RefCell<Option<(PathBuf, String)>>,
    /// `(from, key)` of every note marked under this ticket.
    marked: RefCell<Vec<(String, String)>>,
}

impl Ticket {
    fn new() -> Ticket {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        Ticket {
            id: format!("{pid:x}-{nanos:x}-{seq:x}"),
            pid,
            place: RefCell::new(None),
            marked: RefCell::new(Vec::new()),
        }
    }

    /// The directory the hook resolved to; notes are marked only there.
    pub(in crate::core) fn bind(&self, place: &Place) {
        let dir = place.root.to_string_lossy().into_owned();
        *self.place.borrow_mut() = Some((place.data(), dir));
    }
}

/// How a reply reaches the agent: written by this process (`ticket: None`), or
/// handed to an external adapter that confirms the write later.
#[derive(Clone, Copy)]
pub struct Carry<'a> {
    pub replies: ReplyCapabilities,
    pub ticket: Option<&'a Ticket>,
}

impl From<ReplyCapabilities> for Carry<'static> {
    fn from(replies: ReplyCapabilities) -> Self {
        Carry {
            replies,
            ticket: None,
        }
    }
}

impl<'a> hook::Call<'a> {
    /// What this call's reply can carry, and how its notes count as said.
    pub(in crate::core) fn carry(&self) -> Carry<'a> {
        Carry {
            replies: self.replies,
            ticket: self.ticket,
        }
    }
}

/// What a note says as handed out: its text, files, premise, owner and creation time.
/// Shared by external receipts ([`Pending`]) and wake leases (`delivery::wake::PickedNote`).
pub(super) fn fingerprint(note: &Note) -> u64 {
    let mut h = Fnv1a64::new();
    h.update(note.text.as_bytes())
        .update(&[u8::from(note.todo), u8::from(note.once)]);
    for p in &note.paths {
        h.update(b"\0").update(p.as_bytes());
    }
    // Equal words can be a new instruction for a different version, main
    // commit or owner. Ignore transient delivery bookkeeping itself.
    h.update(&note.since.to_be_bytes());
    for field in [
        note.owner.as_deref(),
        note.premise.as_ref().and_then(|p| p.version.as_deref()),
        note.premise
            .as_ref()
            .and_then(|p| p.version_tree.as_deref()),
        note.premise.as_ref().and_then(|p| p.main.as_deref()),
    ] {
        h.update(&[u8::from(field.is_some())]);
        if let Some(value) = field {
            h.update(&(value.len() as u64).to_be_bytes())
                .update(value.as_bytes());
        }
    }
    h.finish()
}

pub(super) fn matches_fingerprint(note: &Note, expected: u64) -> bool {
    fingerprint(note) == expected
}

impl Note {
    /// Waiting for a receipt or wake lease that may still confirm this note.
    pub fn in_flight(&self, at: u64) -> bool {
        self.is_waking(at) || self.pending.as_ref().is_some_and(|p| p.is_live(self, at))
    }

    /// Clear any in-flight receipt or wake lease once the note's identity changed.
    pub(super) fn invalidate_inflight(&mut self) {
        self.pending = None;
        self.waking_until = None;
    }

    /// Single delivery-settlement path shared by direct native delivery, merged
    /// peer delivery, and confirmed external write receipts.
    pub(super) fn apply_delivered(&mut self, mentioned: &[String], whole: bool, at: u64) {
        self.invalidate_inflight();
        for p in mentioned {
            if !self.told.contains(p) {
                self.told.push(p.clone());
            }
        }
        self.due.retain(|p| !self.told.contains(p));
        if self.due.is_empty() {
            self.set_due_tree(None);
        }
        if whole {
            self.finish(at);
        } else {
            self.said.get_or_insert(at);
        }
    }
}

impl DirState {
    /// Note `i` was put in a reply: settled immediately (`ticket: None`), or
    /// held for the receipt with retry triggers preserved (`due` for path
    /// deliveries, `due_next_turn` for whole-todo boundary/turn deliveries)
    /// and `whole` remembered.
    pub(super) fn mark_said(
        &mut self,
        i: usize,
        ticket: Option<&Ticket>,
        mentioned: &[String],
        whole: bool,
        at: u64,
    ) {
        let Some(ticket) = ticket else {
            self.inbox.notes[i].apply_delivered(mentioned, whole, at);
            return;
        };
        let session_gen = self.session.session_gen;
        let w = &mut self.inbox.notes[i];
        for p in mentioned {
            if w.paths.contains(p) && !w.told.contains(p) && !w.due.contains(p) {
                w.due.push(p.clone());
            }
        }
        if w.todo && whole && mentioned.is_empty() {
            w.due_next_turn = true;
        }
        match &mut w.pending {
            Some(p) if p.id == ticket.id => {
                for f in mentioned {
                    if !p.told.contains(f) {
                        p.told.push(f.clone());
                    }
                }
                p.whole |= whole;
            }
            _ => {
                w.pending = Some(Pending {
                    id: ticket.id.clone(),
                    pid: ticket.pid,
                    until: at.saturating_add(IN_FLIGHT_SECS),
                    session_gen,
                    of: fingerprint(w),
                    told: mentioned.to_vec(),
                    whole,
                });
                let mut marked = ticket.marked.borrow_mut();
                let who = (w.from.clone(), w.key.clone());
                if !marked.contains(&who) {
                    marked.push(who);
                }
            }
        }
    }
}

/// The write receipt for one external reply. Confirm it once the adapter has
/// written the native reply; dropping it unconfirmed lets the notes go back
/// to waiting at once.
pub struct Receipt {
    data: PathBuf,
    dir: String,
    id: String,
    notes: Vec<(String, String)>,
    armed: bool,
}

impl Receipt {
    /// The reply was written: count its notes as said. `Ok(false)` when some
    /// were not counted (session changed, note replaced, withdrawn, or handed
    /// out again); those stay to be said again.
    pub fn confirm(mut self) -> Result<bool, String> {
        self.armed = false;
        let mut locked = state::lock_light(&self.data, &self.dir)?;
        let at = now();
        let session_gen = locked.state.session.session_gen;
        let mut all = true;
        for (from, key) in &self.notes {
            let Some(i) = locked.state.find(from, key) else {
                all = false;
                continue;
            };
            let w = &mut locked.state.inbox.notes[i];
            let Some(pending) = w.pending.take_if(|p| p.id == self.id) else {
                all = false;
                continue;
            };
            if pending.can_confirm(w, session_gen) {
                w.apply_delivered(&pending.told, pending.whole, at);
            } else {
                all = false;
            }
        }
        locked.state.tidy();
        locked.save(false)?;
        Ok(all)
    }

    fn release(&self) -> Result<(), String> {
        let mut locked = state::lock_light(&self.data, &self.dir)?;
        let mut changed = false;
        for w in &mut locked.state.inbox.notes {
            if w.pending.take_if(|p| p.id == self.id).is_some() {
                changed = true;
            }
        }
        if changed {
            locked.save(false)?;
        }
        Ok(())
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if self.armed
            && let Err(e) = self.release()
        {
            eprintln!("aigit-agent: {e}");
        }
    }
}

/// One hook from an external host adapter (normalized facts, no native `raw`).
/// Versions, landing requests and holds are saved before this returns. When the
/// reply carries notes, the returned [`Receipt`] must be confirmed after the
/// native reply is written; with `None` there is nothing to confirm.
pub fn decide_external(input: &HookInput) -> Result<(Reply, Option<Receipt>), String> {
    decide_bound(input, &NoResolvers)
}

pub(crate) fn decide_bound(
    input: &HookInput,
    resolvers: &dyn crate::contract::HookResolvers,
) -> Result<(Reply, Option<Receipt>), String> {
    if input.version != CONTRACT_VERSION {
        return Err(format!(
            "不支持的事件版本 {}（只认 {CONTRACT_VERSION}）",
            input.version
        ));
    }
    if !input.event.raw.is_null() {
        return Err("事件不能带宿主原始内容（raw），原生字段留在适配程序里".into());
    }
    if input.event.host.trim().is_empty() {
        return Err("事件缺少宿主标识（event.host）".into());
    }
    let ticket = Ticket::new();
    let reply = hook::decide_with(input, resolvers, Some(&ticket))?;
    let notes = ticket.marked.take();
    let receipt = match ticket.place.take() {
        Some((data, dir)) if !notes.is_empty() => Some(Receipt {
            data,
            dir,
            id: ticket.id,
            notes,
            armed: true,
        }),
        _ => None,
    };
    if reply == Reply::Nothing {
        // Nothing goes out, so nothing is in flight.
        drop(receipt);
        return Ok((reply, None));
    }
    Ok((reply, receipt))
}

#[cfg(test)]
#[path = "receipt_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "receipt_inflight_tests.rs"]
mod inflight_tests;
