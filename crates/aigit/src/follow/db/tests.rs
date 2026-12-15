use super::*;
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct DiskDb {
    dir: PathBuf,
    path: PathBuf,
}

impl DiskDb {
    fn new(label: &str) -> Self {
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aigit-follow-db-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("cli").join("state.db");
        Self { dir, path }
    }

    fn pair(&self) -> (CliDb, CliDb) {
        (CliDb::new(self.path.clone()), CliDb::new(self.path.clone()))
    }

    fn raw_conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }
}

impl Drop for DiskDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn dir(id: &str, path: &[u8], recheck: bool) -> (String, Vec<u8>, bool) {
    (id.to_string(), path.to_vec(), recheck)
}

fn ticket_by_id(tickets: &[Ticket], id: &str) -> Ticket {
    tickets
        .iter()
        .find(|t| t.id == id)
        .unwrap_or_else(|| panic!("missing ticket {id}"))
        .clone()
}

#[test]
fn stale_observer_cannot_publish_inventory_or_settle() {
    let disk = DiskDb::new("stale");
    let (a, b) = disk.pair();

    assert_eq!(a.follow_target().unwrap(), None);
    assert_eq!(b.follow_target().unwrap(), None);
    assert!(!disk.path.exists());

    // Both observed None; A publishes first, stale B cannot publish over A.
    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert_eq!(t1.round, 1);
    assert_eq!(t1.inventory_round, 0);
    assert_eq!(b.publish_target(None, "m0", "main").unwrap(), None);
    assert_eq!(b.follow_target().unwrap(), Some(t1.clone()));

    // A completes inventory (inventory_round 0 -> 1); stale B holding pre-inventory t1 fails.
    assert!(a.inventory(&t1, &[dir("d1", b"/wt/1", false)]).unwrap());
    assert_eq!(b.publish_target(Some(&t1), "m2", "main").unwrap(), None);
    assert!(!b.inventory(&t1, &[dir("d2", b"/wt/2", false)]).unwrap());

    // A takes a round-1 ticket; B refreshes and advances to round 2 (main) and round 3 (config).
    let t1_inv = a.follow_target().unwrap().unwrap();
    assert_eq!(t1_inv.inventory_round, 1);
    let r1_ticket = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(a.current(&t1_inv, &r1_ticket).unwrap());

    let t2 = b
        .publish_target(Some(&t1_inv), "m2", "main")
        .unwrap()
        .unwrap();
    assert_eq!(t2.round, 2);
    assert_eq!(t2.epoch, t1.epoch);
    assert_eq!(t2.inventory_round, 1);
    let t3 = b.publish_target(Some(&t2), "m2", "trunk").unwrap().unwrap();
    assert_eq!(t3.round, 3);
    assert_eq!(t3.config, "trunk");

    // Stale A holding round-1 or round-2 targets cannot publish, inventory, or settle.
    assert_eq!(a.publish_target(Some(&t1_inv), "m9", "main").unwrap(), None);
    assert_eq!(a.publish_target(Some(&t2), "m9", "main").unwrap(), None);
    assert!(
        !a.inventory(&t1_inv, &[dir("d_stale", b"/wt/s", false)])
            .unwrap()
    );
    assert!(!a.current(&t1_inv, &r1_ticket).unwrap());
    assert!(!a.settle(&t1_inv, &r1_ticket, None, None).unwrap());

    // Round-3 state on B stays clean: d_stale absent, d1 still unchecked.
    assert_eq!(b.follow_target().unwrap(), Some(t3.clone()));
    assert!(b.inventory(&t3, &[dir("d1", b"/wt/1", false)]).unwrap());
    let t3_inv = b.follow_target().unwrap().unwrap();
    let rows = b.candidates(&t3_inv, 8).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "d1");
    assert_eq!(rows[0].checked, 0);
}

#[test]
fn same_round_idempotent_publish_inventory_and_settle() {
    let disk = DiskDb::new("idempotent");
    let (a, b) = disk.pair();

    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(a.due(&t1).unwrap());

    // Same (main, config) publish on the other connection does not bump round or epoch.
    let t1_b = b.follow_target().unwrap().unwrap();
    assert_eq!(
        b.publish_target(Some(&t1_b), "m1", "main").unwrap(),
        Some(t1.clone())
    );
    assert_eq!(a.follow_target().unwrap(), Some(t1.clone()));

    assert!(a.inventory(&t1, &[dir("d1", b"/wt/1", false)]).unwrap());
    let t1_inv = b.follow_target().unwrap().unwrap();
    assert_eq!(t1_inv.round, 1);
    assert_eq!(t1_inv.inventory_round, 1);
    assert_eq!(
        a.publish_target(Some(&t1_inv), "m1", "main").unwrap(),
        Some(t1_inv.clone())
    );

    // First settle succeeds; duplicate settle with the same ticket from B fails.
    let ticket = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(a.settle(&t1_inv, &ticket, None, None).unwrap());
    assert!(!b.settle(&t1_inv, &ticket, None, None).unwrap());
    assert!(!b.due(&t1_inv).unwrap());

    // Re-running inventory with unchanged path and recheck=false keeps d1 settled.
    assert!(b.inventory(&t1_inv, &[dir("d1", b"/wt/1", false)]).unwrap());
    assert!(!a.due(&t1_inv).unwrap());
    assert!(a.candidates(&t1_inv, 8).unwrap().is_empty());

    // Recheck=true pokes a settled dir; repeating recheck=true does not replace an active poke.
    assert!(a.inventory(&t1_inv, &[dir("d1", b"/wt/1", true)]).unwrap());
    assert!(b.due(&t1_inv).unwrap());
    let poked = ticket_by_id(&b.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(poked.poke.is_some());
    assert!(a.inventory(&t1_inv, &[dir("d1", b"/wt/1", true)]).unwrap());
    assert!(b.current(&t1_inv, &poked).unwrap());
    // Inventory also must not clobber gitdir while a poke is active.
    assert!(
        a.inventory(&t1_inv, &[dir("d1", b"/wt/1-alt", false)])
            .unwrap()
    );
    assert!(b.current(&t1_inv, &poked).unwrap());
    assert!(b.settle(&t1_inv, &poked, None, None).unwrap());
    assert!(!a.due(&t1_inv).unwrap());

    // Once poke is NULL, a gitdir change in inventory resets checked=0.
    assert!(
        b.inventory(&t1_inv, &[dir("d1", b"/wt/1-alt", false)])
            .unwrap()
    );
    assert!(a.due(&t1_inv).unwrap());
    let moved = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert_eq!(moved.gitdir, b"/wt/1-alt");
    assert_eq!(moved.checked, 0);
}

#[test]
fn poke_invalidates_late_settle_and_preserves_new_request() {
    let disk = DiskDb::new("poke");
    let (a, b) = disk.pair();

    // Poke before any target exists creates the table and survives initial publish_target.
    b.poke_follow_dir("d0", b"/wt/0").unwrap();
    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(a.inventory(&t1, &[dir("d1", b"/wt/1", false)]).unwrap());
    let t1_inv = b.follow_target().unwrap().unwrap();

    let rows = a.candidates(&t1_inv, 8).unwrap();
    let t_d0 = ticket_by_id(&rows, "d0");
    assert!(t_d0.poke.is_some());
    assert!(a.settle(&t1_inv, &t_d0, None, None).unwrap());

    // A takes d1 (unpoked), then B pokes d1 before A confirms -> A's late settle fails.
    let t_d1 = ticket_by_id(&rows, "d1");
    assert!(t_d1.poke.is_none());
    b.poke_follow_dir("d1", b"/wt/1").unwrap();
    assert!(!a.current(&t1_inv, &t_d1).unwrap());
    assert!(!a.settle(&t1_inv, &t_d1, None, None).unwrap());
    assert!(b.due(&t1_inv).unwrap());

    // B takes the poked ticket; A sends a newer poke with an updated gitdir -> B's settle fails.
    let poked1 = ticket_by_id(&b.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(poked1.poke.is_some());
    a.poke_follow_dir("d1", b"/wt/1-new").unwrap();
    assert!(!b.current(&t1_inv, &poked1).unwrap());
    assert!(!b.settle(&t1_inv, &poked1, None, None).unwrap());

    // Fresh ticket carries the latest poke & gitdir and settles cleanly.
    let poked2 = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert_eq!(poked2.gitdir, b"/wt/1-new");
    assert_ne!(poked2.poke, poked1.poke);
    assert!(a.settle(&t1_inv, &poked2, None, None).unwrap());
    assert!(!b.due(&t1_inv).unwrap());

    // Poking an already-settled directory makes it due again on the same round.
    b.poke_follow_dir("d1", b"/wt/1-new").unwrap();
    assert!(a.due(&t1_inv).unwrap());
    let poked3 = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert_eq!(poked3.checked, t1_inv.round);
    assert!(a.settle(&t1_inv, &poked3, None, None).unwrap());
    assert!(!b.due(&t1_inv).unwrap());
}

#[test]
fn wait_id_fences_stale_wake_and_competing_settle() {
    let disk = DiskDb::new("wait-id");
    let (a, b) = disk.pair();

    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(a.inventory(&t1, &[dir("d1", b"/wt/1", false)]).unwrap());
    let t1_inv = b.follow_target().unwrap().unwrap();

    // Register busy dependency -> gets wait_id w1.
    let tk1 = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(
        a.settle(&t1_inv, &tk1, Some("busy"), Some(b"f/lock1"))
            .unwrap()
    );
    assert!(!b.due(&t1_inv).unwrap());
    let waits = b.waits().unwrap();
    assert_eq!(waits.len(), 1);
    let (w1, dep1) = waits[0].clone();
    assert_eq!(dep1, b"f/lock1");

    // Wake w1 once; duplicate wake and waits() both see poke IS NOT NULL.
    assert!(b.wake(&w1).unwrap());
    assert!(!a.wake(&w1).unwrap());
    assert!(a.waits().unwrap().is_empty());

    // Two workers read the same woken ticket carrying w1; A settles busy -> new wait_id w2.
    let tk_a = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    let tk_b = ticket_by_id(&b.candidates(&t1_inv, 8).unwrap(), "d1");
    assert_eq!(tk_a.wait_id.as_deref(), Some(w1.as_str()));
    assert!(
        a.settle(&t1_inv, &tk_a, Some("busy"), Some(b"f/lock2"))
            .unwrap()
    );

    // Competing worker B is fenced out, and stale w1 cannot wake w2.
    assert!(!b.current(&t1_inv, &tk_b).unwrap());
    assert!(!b.settle(&t1_inv, &tk_b, None, None).unwrap());
    assert!(!b.wake(&w1).unwrap());

    let waits2 = b.waits().unwrap();
    assert_eq!(waits2.len(), 1);
    let (w2, dep2) = waits2[0].clone();
    assert_ne!(w2, w1);
    assert_eq!(dep2, b"f/lock2");

    // Wake w2 and settle cleanly -> wait_id becomes NULL, w2 is invalidated.
    assert!(b.wake(&w2).unwrap());
    let tk_clean = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert_eq!(tk_clean.wait_id.as_deref(), Some(w2.as_str()));
    assert!(a.settle(&t1_inv, &tk_clean, None, None).unwrap());
    assert!(b.waits().unwrap().is_empty());
    assert!(!b.wake(&w2).unwrap());

    // Inventory changing gitdir (when poke IS NULL) also clears an active wait_id.
    assert!(a.inventory(&t1_inv, &[dir("d1", b"/wt/1", true)]).unwrap());
    let tk_rebusy = ticket_by_id(&a.candidates(&t1_inv, 8).unwrap(), "d1");
    assert!(
        a.settle(&t1_inv, &tk_rebusy, Some("busy"), Some(b"f/lock3"))
            .unwrap()
    );
    let w3 = b.waits().unwrap()[0].0.clone();
    assert!(
        b.inventory(&t1_inv, &[dir("d1", b"/wt/1-moved", false)])
            .unwrap()
    );
    assert!(a.waits().unwrap().is_empty());
    assert!(!a.wake(&w3).unwrap());
}

#[test]
fn lost_target_rebuilds_epoch_and_invalidates_prior_tickets() {
    let disk = DiskDb::new("lost-target");
    let (a, b) = disk.pair();

    let t1 = a.publish_target(None, "m1", "main").unwrap().unwrap();
    assert!(
        a.inventory(
            &t1,
            &[
                dir("d_done", b"/wt/done", false),
                dir("d_busy", b"/wt/busy", false),
                dir("d_live", b"/wt/live", false),
            ],
        )
        .unwrap()
    );
    let t1_inv = b.follow_target().unwrap().unwrap();

    let rows = a.candidates(&t1_inv, 8).unwrap();
    assert!(
        a.settle(&t1_inv, &ticket_by_id(&rows, "d_done"), None, None)
            .unwrap()
    );
    assert!(
        a.settle(
            &t1_inv,
            &ticket_by_id(&rows, "d_busy"),
            Some("busy"),
            Some(b"d/idx.lock"),
        )
        .unwrap()
    );
    let old_wait = b.waits().unwrap()[0].0.clone();
    let old_live = ticket_by_id(&rows, "d_live");
    b.poke_follow_dir("d_poked", b"/wt/poked").unwrap();
    assert!(a.current(&t1_inv, &old_live).unwrap());

    // Drop the target row while follow_dir remains on disk.
    disk.raw_conn()
        .execute("DELETE FROM follow_target", [])
        .unwrap();
    assert_eq!(b.follow_target().unwrap(), None);

    // Rebuilding with the exact same (main, config) mints a fresh epoch and resets follow_dir.
    let rebuilt = b.publish_target(None, "m1", "main").unwrap().unwrap();
    assert_eq!(rebuilt.round, 1);
    assert_eq!(rebuilt.inventory_round, 0);
    assert_ne!(rebuilt.epoch, t1.epoch);
    assert_ne!(rebuilt, t1);

    // Prior tickets and wait_ids are invalidated; pending poke is preserved.
    assert!(!a.current(&t1_inv, &old_live).unwrap());
    assert!(!a.settle(&t1_inv, &old_live, None, None).unwrap());
    assert!(a.waits().unwrap().is_empty());
    assert!(!a.wake(&old_wait).unwrap());
    assert!(a.due(&rebuilt).unwrap());

    assert!(
        b.inventory(
            &rebuilt,
            &[
                dir("d_done", b"/wt/done", false),
                dir("d_busy", b"/wt/busy", false),
                dir("d_live", b"/wt/live", false),
            ],
        )
        .unwrap()
    );
    let rebuilt_inv = a.follow_target().unwrap().unwrap();
    let after = a.candidates(&rebuilt_inv, 10).unwrap();
    assert_eq!(after.len(), 4);
    assert_eq!(ticket_by_id(&after, "d_done").checked, 0);
    assert_eq!(ticket_by_id(&after, "d_busy").checked, 0);
    assert_eq!(ticket_by_id(&after, "d_busy").wait_id, None);
    assert!(ticket_by_id(&after, "d_poked").poke.is_some());

    // Removing the whole DB file and resetting connections rebuilds cleanly from scratch.
    a.reset();
    b.reset();
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", disk.path.display()));
    }
    assert_eq!(a.follow_target().unwrap(), None);
    assert!(!disk.path.exists());
    let fresh = b.publish_target(None, "m2", "main").unwrap().unwrap();
    assert_eq!(a.follow_target().unwrap(), Some(fresh));
}

#[path = "paging_tests.rs"]
mod paging;
