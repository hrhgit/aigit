//! Loose-ref fast path: reading resident loose refs (`refs/aigit/main`,
//! `refs/heads/main`) directly without re-reading `packed-refs`, while keeping
//! full parity with git for packed, symbolic, tag, and deleted refs.

use crate::common::{How, Repo, library_is_off, said};
use std::fs;

#[test]
fn repeated_ref_probe_rechecks_the_row_and_loose_shadow() {
    let repo = Repo::new("wait-packed-ref");
    let one = repo.commit("one");
    let two = repo.commit("two");
    let gitdir = repo.dir().join(".git");
    let name = "refs/aigit/main";
    repo.git(&["update-ref", name, &one]);
    repo.git(&["pack-refs", "--all", "--prune"]);
    let mut probe = aigit_git::RefCheck::new(&gitdir, name, &one).unwrap();
    assert!(probe.unchanged());
    assert!(probe.unchanged());

    let packed = gitdir.join("packed-refs");
    let mtime = packed.metadata().unwrap().modified().unwrap();
    let saved = fs::read_to_string(&packed).unwrap();
    fs::write(&packed, saved.replace(&one, &two)).unwrap();
    fs::File::options()
        .write(true)
        .open(&packed)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(!probe.unchanged());
    // The old bytes could be a suffix of another record, or name a different ref.
    fs::write(
        &packed,
        saved.replace(&format!("\n{one} "), &format!("x{one} ")),
    )
    .unwrap();
    assert!(!probe.unchanged());
    fs::write(&packed, saved.replace(name, "refs/aigit/else")).unwrap();
    assert!(!probe.unchanged());
    fs::write(&packed, saved).unwrap();
    repo.git(&["update-ref", name, &two]);
    assert!(!probe.unchanged());
    repo.git(&["symbolic-ref", name, "refs/heads/main"]);
    assert!(!probe.unchanged());
    fs::remove_file(gitdir.join(name)).unwrap();
    assert!(probe.unchanged());
    fs::remove_file(packed).unwrap();
    assert!(!probe.unchanged());
}

#[test]
fn loose_refs_skip_packed_refs_and_match_git_parity() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("loose-refs");
    let one = repo.commit("one");
    let gitdir = repo.dir().join(".git");
    repo.git(&["update-ref", "refs/aigit/main", &one]);
    repo.git(&["pack-refs", "--all", "--prune"]);
    // Move both refs forward so loose files shadow stale `packed-refs` entries.
    let two = repo.commit("two");
    repo.git(&["update-ref", "refs/aigit/main", &two]);
    assert!(gitdir.join("refs/heads/main").is_file());
    assert!(gitdir.join("refs/aigit/main").is_file());
    repo.git(&["tag", "-a", "-m", "t1", "t1", &two]);
    let tag_oid = repo.git(&["rev-parse", "t1"]);
    repo.git(&["update-ref", "refs/aigit/tagged", &tag_oid]);
    repo.git(&["symbolic-ref", "refs/aigit/sym", "refs/aigit/main"]);

    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));

    // Parity across loose-shadowing-packed, tag ref, and symbolic ref.
    for name in [
        "refs/aigit/main",
        "refs/heads/main",
        "refs/aigit/tagged",
        "refs/aigit/sym",
    ] {
        assert_eq!(
            said(lib.ref_commit(name)),
            said(program.ref_commit(name)),
            "ref_commit {name}"
        );
        assert_eq!(
            said(lib.has_ref(name)),
            said(program.has_ref(name)),
            "has_ref {name}"
        );
        assert_eq!(said(lib.rev(name)), said(program.rev(name)), "rev {name}");
        assert_eq!(
            said(lib.tree_of(name)),
            said(program.tree_of(name)),
            "tree_of {name}"
        );
    }

    let two_tree = program.tree_of("refs/aigit/main").unwrap();

    // Prove loose refs bypass `fresh()` / `packed-refs` completely:
    // after opening `lib`, replace `packed-refs` with unparseable garbage so any
    // `force_refresh_packed_buffer()` call would fail and fall back to git.
    let lib = repo.open(How::Library);
    assert!(lib.has_library());
    let packed = gitdir.join("packed-refs");
    let saved_packed = fs::read(&packed).unwrap();
    fs::write(&packed, b"not-a-valid-packed-refs-line\n").unwrap();
    let before = lib.started();
    assert_eq!(
        lib.ref_commit("refs/aigit/main").unwrap().as_deref(),
        Some(two.as_str())
    );
    assert!(lib.has_ref("refs/aigit/main").unwrap());
    assert_eq!(
        lib.rev("refs/aigit/main").unwrap().as_deref(),
        Some(two.as_str())
    );
    assert_eq!(lib.tree_of("refs/aigit/main").unwrap(), two_tree);
    assert_eq!(
        lib.head_in(&gitdir),
        Some((two.clone(), Some("refs/heads/main".to_string())))
    );
    assert_eq!(
        lib.started(),
        before,
        "loose ref lookups must not touch packed-refs or spawn git"
    );

    // Restore valid `packed-refs`, delete loose `refs/aigit/main`, and verify fallback sees packed.
    fs::write(&packed, &saved_packed).unwrap();
    fs::remove_file(gitdir.join("refs/aigit/main")).unwrap();
    assert_eq!(
        lib.ref_commit("refs/aigit/main").unwrap().as_deref(),
        Some(one.as_str())
    );
    assert!(lib.has_ref("refs/aigit/main").unwrap());
    assert_eq!(
        lib.started(),
        before,
        "packed ref fallback answered inside gix"
    );
}
