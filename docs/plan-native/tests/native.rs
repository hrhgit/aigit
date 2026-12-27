use aigit_native_model::{Center, Error, Files, Id, Result};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn receive(center: &Center, name: &str) -> Result<Id> {
    let plan = center.prepare(name)?;
    center.confirm(name, plan, &center.files(plan)?)?;
    Ok(plan)
}

fn snapshot(dir: &Path) -> Result<Files> {
    let mut files = Files::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().unwrap();
        files.insert(name, fs::read(entry.path())?);
    }
    Ok(files)
}

#[test]
fn unpublished_drafts_and_conflicts_survive_restart() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("center");
    let center = Center::open(&path)?;
    let mut drafts = Vec::new();
    for name in ["a", "b"] {
        let before = receive(&center, name)?;
        let files = Files::from([("same".into(), name.as_bytes().to_vec())]);
        drafts.push(center.save(name, before, &files)?);
    }
    drop(center);
    let reopened = Center::open(&path)?;
    let first = reopened.land(drafts[0])?;
    assert_eq!(reopened.land(drafts[0])?, first);
    assert!(matches!(reopened.land(drafts[1]), Err(Error::Conflict(path)) if path == "same"));
    assert_eq!(reopened.main()?, first);
    assert_eq!(reopened.files(drafts[1])?["same"], b"b");
    Ok(())
}

#[test]
fn simultaneous_landings_merge_independent_lines_and_revert_only_one() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("center");
    let center = Center::open(&path)?;
    let files = |lines: &str| Files::from([("code".into(), lines.as_bytes().to_vec())]);
    let start = receive(&center, "seed")?;
    center.land(center.save("seed", start, &files("1\n2\n3\n"))?)?;
    let left = center.save("a", receive(&center, "a")?, &files("a\n2\n3\n"))?;
    let right = center.save("b", receive(&center, "b")?, &files("1\n2\nb\n"))?;
    let barrier = std::sync::Barrier::new(2);
    let [first, second] = std::thread::scope(|scope| {
        let workers = [left, right].map(|draft| {
            let (path, barrier) = (&path, &barrier);
            scope.spawn(move || {
                let writer = Center::open(path)?;
                barrier.wait();
                writer.land(draft)
            })
        });
        workers.map(|worker| worker.join().unwrap())
    });
    let first = first?;
    assert_ne!(first, second?);
    assert_eq!(center.files(center.main()?)?, files("a\n2\nb\n"));
    let undone = center.revert(first)?;
    assert_eq!(center.files(undone)?, files("1\n2\nb\n"));
    assert_eq!(center.revert(first)?, undone);
    assert_eq!(center.files(left)?, files("a\n2\n3\n"));
    Ok(())
}

#[test]
fn a_landing_and_its_revert_before_delivery_keep_later_edits() -> Result<()> {
    let dir = tempdir()?;
    let center = Center::open(&dir.path().join("center"))?;
    let mut local = Files::from([("prep.txt".into(), b"initial".to_vec())]);
    let draft = center.save("a", receive(&center, "a")?, &local)?;
    let landed = center.land(draft)?;
    let peer = receive(&center, "b")?;
    center.revert(landed)?;
    local.insert("later".into(), b"after landing".to_vec());
    let next = center.save("a", draft, &local)?;
    let main = center.land(next)?;
    let wanted = Files::from([("later".into(), b"after landing".to_vec())]);
    assert_eq!(center.files(main)?, wanted);
    assert_eq!(center.files(receive(&center, "a")?)?, wanted);
    assert!(center.files(peer)?.contains_key("prep.txt"));
    assert_eq!(center.files(receive(&center, "b")?)?, wanted);
    Ok(())
}

#[test]
fn equal_files_with_different_origins_follow_a_revert_differently() -> Result<()> {
    let dir = tempdir()?;
    let center = Center::open(&dir.path().join("center"))?;
    let peer = Files::from([("prep.txt".into(), b"peer".to_vec())]);
    let old = receive(&center, "independent")?;
    let draft = center.save("author", receive(&center, "author")?, &peer)?;
    let step = center.land(draft)?;
    let received = receive(&center, "received")?;
    let local = center.save("independent", old, &peer)?;
    assert_eq!(center.files(local)?, center.files(received)?);
    center.revert(step)?;
    assert!(center.files(receive(&center, "received")?)?.is_empty());
    assert_eq!(center.files(receive(&center, "independent")?)?, peer);
    Ok(())
}

#[test]
fn a_partial_delivery_never_becomes_the_confirmed_workspace() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("center");
    let center = Center::open(&path)?;
    let old = receive(&center, "reader")?;
    let content = Files::from([("first".into(), vec![0, 255]), ("last".into(), vec![7])]);
    let draft = center.save("writer", receive(&center, "writer")?, &content)?;
    center.land(draft)?;
    let plan = center.prepare("reader")?;
    let partial = dir.path().join("partial");
    fs::create_dir(&partial)?;
    fs::write(partial.join("first"), &content["first"])?;
    drop(center);

    let center = Center::open(&path)?;
    assert_eq!(center.prepare("reader")?, plan);
    assert!(matches!(
        center.confirm("reader", plan, &snapshot(&partial)?),
        Err(Error::Incomplete)
    ));
    assert_eq!(center.current("reader")?, Some(old));
    let local = Files::from([("mine".into(), b"later edit".to_vec())]);
    let newer = center.save("reader", old, &local)?;
    assert!(matches!(
        center.confirm("reader", plan, &content),
        Err(Error::Changed)
    ));
    assert_eq!(center.current("reader")?, Some(newer));
    let next = center.prepare("reader")?;
    let complete = dir.path().join("rebuilt");
    fs::create_dir(&complete)?;
    for (name, bytes) in center.files(next)? {
        fs::write(complete.join(name), bytes)?;
    }
    let seen = snapshot(&complete)?;
    center.confirm("reader", next, &seen)?;
    center.confirm("reader", next, &seen)?;
    let mut wanted = content;
    wanted.extend(local);
    assert_eq!(seen, wanted);
    assert!(!complete.join(".git").exists());
    Ok(())
}
