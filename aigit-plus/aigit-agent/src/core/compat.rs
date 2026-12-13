//! Transitional format compatibility helpers for `aigit-agent`.
//! Every piece of code that reads or migrates older on-disk state lives here,
//! with a concrete condition for deleting it:
//!
//! - **Format 9 -> 10 migration** (`migrate_format_9_to_10`, `already_queued`,
//!   `clear_legacy_landings`, and `Inbox::legacy_landings` in `state.rs`):
//!   v0.3.0 wrote format 9 (`reverted_seen` held `"reverted:<landing>"`, no
//!   `reverted_total`, legacy `catch-up-blocked` note, and `reverted:*` notes
//!   with `keep: true` / `due`).
//!   **Deletion condition**: delete in the release after v0.4.0 (format 11)
//!   once all surviving v0.3.x workdir state files have been upgraded past
//!   format 9 and in-place v0.3.x migration is no longer needed.
//! - **Format 10 -> 11 migration** (`migrate_format_10_to_11`,
//!   `legacy_main_conflict_blocked`, `legacy_peer_meta`):
//!   Format 11 removes duplicate `Note::blocked` (unifying on
//!   `RepoTrack::main_conflict.count`, dropping `keep: true` on `main-conflict`),
//!   removes write-only `RepoTrack::recorded`, and requires every `peer:*` note
//!   to carry structured `Note::peer` (backfilling older format 9/10 `peer:*`
//!   notes persisted before `4b600dde7`).
//!   **Deletion condition**: delete two weeks after v0.4.0 ships (or once all
//!   pre-v0.4.0 format 10 state files have been rewritten to format 11).
//! - **Removed JSON fields** (`RepoTrack::recorded`, `Note::blocked`):
//!   `#[serde(default)]` ignores unknown fields on read and the next save drops
//!   them automatically; no extra deserialization shim is needed beyond folding
//!   any diverged `Note::blocked` during format 10 -> 11 migration above.

use super::{
    conflict,
    delivery::note::{CORE, Note},
    peer::{self, PeerActivity, PeerMeta},
    snapshot::RevertedItem,
    state::{DirState, FORMAT},
};
use serde_json::Value;

/// Deserialize `bytes` into [`DirState`], transparently migrating formats 9 and
/// 10 to [`FORMAT`] (`11`). Current-format files take the zero-overhead fast path.
pub(super) fn parse_and_migrate(bytes: &[u8]) -> Result<DirState, serde_json::Error> {
    let state: DirState = serde_json::from_slice(bytes)?;
    if state.format == FORMAT {
        return Ok(state);
    }
    Ok(migrate(state, bytes))
}

fn migrate(mut state: DirState, raw: &[u8]) -> DirState {
    if state.format == 9 {
        migrate_format_9_to_10(&mut state);
    }
    if state.format == 10 {
        migrate_format_10_to_11(&mut state, raw);
    }
    state
}

/// Format 9 (v0.3.0) -> 10: move landing-based `reverted_seen` keys to
/// `legacy_landings`, drop `catch-up-blocked`, and normalize `reverted:*` notes.
/// Deletion condition: delete in the release after v0.4.0 once all v0.3.x
/// format-9 state files have upgraded past format 9.
fn migrate_format_9_to_10(state: &mut DirState) {
    state.format = 10;
    state.inbox.legacy_landings = state.inbox.reverted_seen.take().unwrap_or_default();
    state.inbox.reverted_seen = Some(Default::default());
    state.inbox.notes.retain(|n| n.key != "catch-up-blocked");
    let active_session = state.session.ended.is_none();
    for n in &mut state.inbox.notes {
        if n.from == CORE && n.key.starts_with("reverted:") {
            state.inbox.legacy_landings.insert(n.key.clone());
            n.once = true;
            n.todo = active_session;
            n.keep = false;
            n.due.clear();
            n.set_due_tree(None);
        }
    }
}

/// Format 10 -> 11: fold any legacy `main-conflict` `Note::blocked` count into
/// `repo.main_conflict.count`, drop `keep: true` (and finished `main-conflict`
/// notes), and backfill missing `Note::peer` metadata on legacy `peer:*` notes.
/// Deletion condition: delete two weeks after v0.4.0 ships once all format-10
/// state files have been rewritten to format 11.
fn migrate_format_10_to_11(state: &mut DirState, raw: &[u8]) {
    if let Some(c) = state.repo.main_conflict.as_mut()
        && let Some(legacy_blocked) = legacy_main_conflict_blocked(raw)
    {
        c.count = c.count.max(legacy_blocked);
    }
    state.inbox.notes.retain_mut(|n| {
        if n.from == CORE && n.key == conflict::FIRST {
            n.keep = false;
            return !n.finished();
        }
        true
    });
    for n in &mut state.inbox.notes {
        if peer::is_peer_note(n) && n.peer.is_none() {
            n.peer = Some(legacy_peer_meta(n));
        }
    }
    state.format = FORMAT;
}

/// Extract legacy `Note::blocked` from the raw format 9/10 `main-conflict` note
/// so a conflict alarm count can never decrease during upgrade to format 11.
/// Deletion condition: delete together with `migrate_format_10_to_11`.
fn legacy_main_conflict_blocked(raw: &[u8]) -> Option<u32> {
    let val: Value = serde_json::from_slice(raw).ok()?;
    val["inbox"]["notes"].as_array()?.iter().find_map(|n| {
        (n["from"] == CORE && n["key"] == conflict::FIRST)
            .then(|| n["blocked"].as_u64().and_then(|v| u32::try_from(v).ok()))
            .flatten()
    })
}

/// Synthesize minimal [`PeerMeta`] for format 9/10 `peer:*` notes persisted
/// without a `peer` object (before `4b600dde7`).
/// Deletion condition: delete together with `migrate_format_10_to_11`.
fn legacy_peer_meta(note: &Note) -> PeerMeta {
    PeerMeta {
        change: note
            .key
            .strip_prefix(peer::KEY_PREFIX)
            .unwrap_or("")
            .to_string(),
        dir: None,
        dir_gone: false,
        activity: PeerActivity::Active,
    }
}

/// Whether `r` was already acknowledged or queued under format 9 landing keys.
/// Deletion condition: delete together with `migrate_format_9_to_10`.
pub(super) fn already_queued(state: &DirState, r: &RevertedItem) -> bool {
    !state.inbox.legacy_landings.is_empty()
        && state
            .inbox
            .legacy_landings
            .contains(&format!("reverted:{}", r.landing))
}

/// Clear transitional format-9 landing keys after the first reverted refresh.
/// Deletion condition: delete together with `migrate_format_9_to_10`.
pub(super) fn clear_legacy_landings(state: &mut DirState) {
    state.inbox.legacy_landings.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn migrates_format_9_and_10_to_11_with_peer_backfill_and_conflict_count() {
        let f9 = json!({
            "format": 9,
            "dir": "/wt/a",
            "repo": {
                "recorded": "deadbeef",
                "main_conflict": {"paths": ["f.txt"], "count": 2, "since": 50}
            },
            "inbox": {
                "reverted_seen": ["reverted:l1"],
                "notes": [
                    {"key": "catch-up-blocked", "from": CORE, "todo": false, "paths": ["f.txt"], "text": "old"},
                    {"key": "reverted:l2", "from": CORE, "todo": true, "paths": ["f.txt"], "text": "rev", "due": ["f.txt"], "keep": true},
                    {"key": conflict::FIRST, "from": CORE, "todo": true, "paths": ["f.txt"], "text": "mc", "said": 100, "keep": true, "blocked": 3},
                    {"key": "peer:chg12345678", "from": CORE, "todo": false, "paths": ["g.txt"], "text": "old peer", "keep": true}
                ]
            }
        });
        let st9 = parse_and_migrate(&serde_json::to_vec(&f9).unwrap()).unwrap();
        assert_eq!(st9.format, FORMAT);
        assert_eq!(st9.repo.main_conflict.as_ref().unwrap().count, 3);
        assert!(st9.note(CORE, conflict::FIRST).is_none());
        assert!(st9.note(CORE, "catch-up-blocked").is_none());
        assert!(st9.inbox.legacy_landings.contains("reverted:l1"));
        assert!(st9.inbox.legacy_landings.contains("reverted:l2"));
        let rev = st9.note(CORE, "reverted:l2").unwrap();
        assert!(rev.once && rev.todo && !rev.keep && rev.due.is_empty());
        let peer = st9.note(CORE, "peer:chg12345678").unwrap();
        assert_eq!(
            peer.peer,
            Some(PeerMeta {
                change: "chg12345678".into(),
                dir: None,
                dir_gone: false,
                activity: PeerActivity::Active,
            })
        );

        let f10 = json!({
            "format": 10,
            "dir": "/wt/b",
            "repo": {"main_conflict": {"paths": ["f.txt"], "count": 1, "since": 80}},
            "inbox": {
                "notes": [
                    {"key": conflict::FIRST, "from": CORE, "todo": true, "paths": ["f.txt"], "text": "mc", "keep": true, "blocked": 1},
                    {"key": "peer:old11112222", "from": CORE, "todo": false, "paths": ["a.txt"], "text": "legacy", "keep": true},
                    {"key": "peer:new33334444", "from": CORE, "todo": false, "paths": ["b.txt"], "text": "new", "keep": true,
                     "peer": {"change": "new33334444", "dir": "/wt/other", "activity": {"state": "ended"}}}
                ]
            }
        });
        let st10 = parse_and_migrate(&serde_json::to_vec(&f10).unwrap()).unwrap();
        assert_eq!(st10.format, FORMAT);
        // Unfinished main-conflict stays queued for delivery, without `keep: true`.
        let mc = st10.note(CORE, conflict::FIRST).unwrap();
        assert!(!mc.keep && !mc.finished());
        assert_eq!(
            st10.note(CORE, "peer:old11112222")
                .unwrap()
                .peer
                .as_ref()
                .unwrap()
                .change,
            "old11112222"
        );
        let new_peer = st10
            .note(CORE, "peer:new33334444")
            .unwrap()
            .peer
            .as_ref()
            .unwrap();
        assert_eq!(new_peer.dir.as_deref(), Some("/wt/other"));
        assert_eq!(new_peer.activity, PeerActivity::Ended);

        // Unsupported formats (8 and future 12) are left untouched for `read_path` to reject.
        let f8 = json!({"format": 8, "dir": "/wt/c"});
        assert_eq!(
            parse_and_migrate(&serde_json::to_vec(&f8).unwrap())
                .unwrap()
                .format,
            8
        );
        let f12 = json!({"format": FORMAT + 1, "dir": "/wt/c"});
        assert_eq!(
            parse_and_migrate(&serde_json::to_vec(&f12).unwrap())
                .unwrap()
                .format,
            FORMAT + 1
        );
    }
}
