use super::*;

#[test]
fn trim_kept_done_evicts_oldest_and_preserves_unfinished() {
    let mut s = DirState::fresh("/w");
    let mut todo = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "active-todo",
        true,
        vec!["a.rs".into()],
        "fix".into(),
    );
    todo.since = 1;
    s.inbox.notes.push(todo);
    for i in 0..(MAX_KEPT_DONE + 20) {
        let mut w = Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            TELL,
            &format!("k-{i}"),
            false,
            vec!["f.rs".into()],
            "n".into(),
        );
        w.since = (i as u64) + 10;
        w.finish((i as u64) + 10);
        s.inbox.notes.push(w);
    }
    s.tidy();
    assert_eq!(s.inbox.notes.len(), MAX_KEPT_DONE + 1);
    assert!(s.note(TELL, "active-todo").is_some());
    assert!(s.note(TELL, "k-0").is_none());
    assert!(s.note(TELL, "k-19").is_none());
    assert!(s.note(TELL, "k-20").is_some());
    assert!(s.note(TELL, &format!("k-{}", MAX_KEPT_DONE + 19)).is_some());
}

#[test]
fn note_new_keep_in_and_done_handle_2000_paths_linearly() {
    let mut paths: Vec<String> = (0..2000).map(|i| format!("src/f{i:04}.rs")).collect();
    paths.push("src/f0000.rs".into());
    let mut w = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "big",
        false,
        paths,
        "msg".into(),
    );
    assert_eq!(w.paths.len(), 2000);
    assert!(!w.finished());
    w.finish(42);
    assert!(w.finished());
    let subset: Vec<String> = w.paths.iter().take(1000).cloned().collect();
    let kept = keep_in(&w.told, &subset);
    assert_eq!(kept.len(), 1000);
}

#[test]
fn ended_recipient_stays_addressable_without_transfer() {
    let mut s = DirState::fresh("/w");
    s.register_agent("ended-agent", None, true, false, 1);
    let mut note = Note::new(
        crate::core::delivery::note::RecipientSpec::one(""),
        TELL,
        "ended",
        false,
        vec!["src/lib.rs".into()],
        "看一下".into(),
    );
    note.to_ids(["ended-agent"]);
    s.put(note, false);
    s.end_agent("ended-agent");

    let note = s.note(TELL, "ended").expect("note remains queued");
    assert!(note.to.matches("ended-agent"));
    assert!(!note.finished());
    assert!(s.session.agents.entry("ended-agent").unwrap().ended);
}
