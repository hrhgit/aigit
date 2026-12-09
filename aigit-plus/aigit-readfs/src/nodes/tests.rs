use super::*;

#[test]
fn same_path_same_number_until_forgotten() {
    let n = Nodes::default();
    let a = n.lookup(Path::new("a"));
    assert_eq!(n.lookup(Path::new("a")), a);
    assert_eq!(n.path(a).unwrap(), Path::new("a"));
    n.forget(a, 2);
    assert_eq!(n.path(a), None);
    assert_ne!(n.lookup(Path::new("a")), a);
}

#[test]
fn rename_moves_children_and_hides_target() {
    let n = Nodes::default();
    let d = n.lookup(Path::new("d"));
    let f = n.lookup(Path::new("d/f"));
    let old = n.lookup(Path::new("e"));
    n.rename(Path::new("d"), Path::new("e"));
    assert_eq!(n.path(d).unwrap(), Path::new("e"));
    assert_eq!(n.path(f).unwrap(), Path::new("e/f"));
    assert_eq!(n.path(old), None);
    // 名字只是前缀相同的不跟着走。
    let other = n.lookup(Path::new("ee"));
    n.rename(Path::new("e"), Path::new("x"));
    assert_eq!(n.path(other).unwrap(), Path::new("ee"));
    n.assert_invariants();
}

#[test]
fn exchange_swaps_and_remove_detaches() {
    let n = Nodes::default();
    let a = n.lookup(Path::new("a"));
    let b = n.lookup(Path::new("b"));
    n.exchange(Path::new("a"), Path::new("b"));
    assert_eq!(n.path(a).unwrap(), Path::new("b"));
    assert_eq!(n.path(b).unwrap(), Path::new("a"));
    n.remove(Path::new("a"));
    assert_eq!(n.path(b), None);
    n.forget(b, 1);
    assert_eq!(n.len(), 2);
    n.forget(ROOT, 10);
    assert_eq!(n.path(ROOT).unwrap(), Path::new(""));
    n.remove(Path::new(""));
    assert_eq!(n.path(ROOT).unwrap(), Path::new(""));
    n.assert_invariants();
}

#[test]
fn rename_edge_cases_preserve_invariants() {
    let n = Nodes::default();
    let a = n.lookup(Path::new("a"));
    assert_eq!(n.lookup(Path::new("a")), a); // lookups == 2
    let ab = n.lookup(Path::new("ab"));
    let a2x = n.lookup(Path::new("a2/x"));

    // 同路径改名是无操作，不解绑、不丢引用计数。
    n.rename(Path::new("a"), Path::new("a"));
    assert_eq!(n.path(a).unwrap(), Path::new("a"));
    n.assert_invariants();

    // 改名不影响仅有字符串前缀相同的兄弟路径。
    n.rename(Path::new("a"), Path::new("b"));
    assert_eq!(n.path(a).unwrap(), Path::new("b"));
    assert_eq!(n.path(ab).unwrap(), Path::new("ab"));
    assert_eq!(n.path(a2x).unwrap(), Path::new("a2/x"));
    n.assert_invariants();
    // 引用计数保留（减 1 还在，再减 1 才忘掉）。
    n.forget(a, 1);
    assert_eq!(n.path(a).unwrap(), Path::new("b"));
    n.forget(a, 1);
    assert_eq!(n.path(a), None);

    // 目标目录残留了子路径缓存时，覆盖目标应连同子路径一起解绑。
    let d = n.lookup(Path::new("d"));
    let df = n.lookup(Path::new("d/f"));
    let e = n.lookup(Path::new("e"));
    let e_stale = n.lookup(Path::new("e/f"));
    n.rename(Path::new("d"), Path::new("e"));
    assert_eq!(n.path(d).unwrap(), Path::new("e"));
    assert_eq!(n.path(df).unwrap(), Path::new("e/f"));
    assert_eq!(n.path(e), None);
    assert_eq!(n.path(e_stale), None);
    n.assert_invariants();

    // 未缓存的源覆盖已缓存的目标：目标应被解绑。
    let target = n.lookup(Path::new("target"));
    n.rename(Path::new("uncached"), Path::new("target"));
    assert_eq!(n.path(target), None);
    n.assert_invariants();

    // 空路径和祖先/后代关系安全忽略，不破坏 ROOT 和双向映射。
    n.rename(Path::new(""), Path::new("x"));
    n.rename(Path::new("e"), Path::new(""));
    n.rename(Path::new("e"), Path::new("e/f"));
    n.rename(Path::new("e/f"), Path::new("e"));
    assert_eq!(n.path(d).unwrap(), Path::new("e"));
    assert_eq!(n.path(df).unwrap(), Path::new("e/f"));
    n.assert_invariants();
}

#[test]
fn exchange_subtrees_and_edge_cases() {
    let n = Nodes::default();
    // 目录带多层子节点互换，保留各自引用计数。
    let d1 = n.lookup(Path::new("d1"));
    assert_eq!(n.lookup(Path::new("d1")), d1); // lookups == 2
    let d1f = n.lookup(Path::new("d1/f"));
    let d1g = n.lookup(Path::new("d1/sub/g"));
    let d2 = n.lookup(Path::new("d2"));
    let d2h = n.lookup(Path::new("d2/h"));
    n.exchange(Path::new("d1"), Path::new("d2"));
    assert_eq!(n.path(d1).unwrap(), Path::new("d2"));
    assert_eq!(n.path(d1f).unwrap(), Path::new("d2/f"));
    assert_eq!(n.path(d1g).unwrap(), Path::new("d2/sub/g"));
    assert_eq!(n.path(d2).unwrap(), Path::new("d1"));
    assert_eq!(n.path(d2h).unwrap(), Path::new("d1/h"));
    assert_eq!(n.lookup(Path::new("d2")), d1); // lookups == 3
    n.forget(d1, 2);
    assert_eq!(n.path(d1).unwrap(), Path::new("d2"));
    n.assert_invariants();

    // 文件与带子节点的目录互换。
    let file = n.lookup(Path::new("file"));
    n.exchange(Path::new("file"), Path::new("d2"));
    assert_eq!(n.path(file).unwrap(), Path::new("d2"));
    assert_eq!(n.path(d1).unwrap(), Path::new("file"));
    assert_eq!(n.path(d1f).unwrap(), Path::new("file/f"));
    assert_eq!(n.path(d1g).unwrap(), Path::new("file/sub/g"));
    n.assert_invariants();

    // 半缓存与都未缓存。
    let only_a = n.lookup(Path::new("only_a"));
    n.exchange(Path::new("only_a"), Path::new("only_b"));
    assert_eq!(n.path(only_a).unwrap(), Path::new("only_b"));
    let fresh_a = n.lookup(Path::new("only_a"));
    assert_ne!(fresh_a, only_a);
    n.forget(fresh_a, 1);
    n.exchange(Path::new("only_a"), Path::new("only_b"));
    assert_eq!(n.path(only_a).unwrap(), Path::new("only_a"));
    n.exchange(Path::new("none1"), Path::new("none2"));
    n.assert_invariants();

    // 同路径、组件边界（a 与 ab / a2 / abc）、祖先/后代及空路径。
    let a = n.lookup(Path::new("a"));
    let ax = n.lookup(Path::new("a/x"));
    let ab = n.lookup(Path::new("ab"));
    let aby = n.lookup(Path::new("ab/y"));
    let abc = n.lookup(Path::new("abc"));
    let a2 = n.lookup(Path::new("a2"));
    n.exchange(Path::new("a"), Path::new("a"));
    assert_eq!(n.path(a).unwrap(), Path::new("a"));
    n.exchange(Path::new("a"), Path::new("ab"));
    assert_eq!(n.path(a).unwrap(), Path::new("ab"));
    assert_eq!(n.path(ax).unwrap(), Path::new("ab/x"));
    assert_eq!(n.path(ab).unwrap(), Path::new("a"));
    assert_eq!(n.path(aby).unwrap(), Path::new("a/y"));
    assert_eq!(n.path(abc).unwrap(), Path::new("abc"));
    assert_eq!(n.path(a2).unwrap(), Path::new("a2"));
    n.exchange(Path::new("a"), Path::new("a/y"));
    n.exchange(Path::new("a/y"), Path::new("a"));
    n.exchange(Path::new(""), Path::new("a"));
    n.exchange(Path::new("a"), Path::new(""));
    assert_eq!(n.path(ab).unwrap(), Path::new("a"));
    assert_eq!(n.path(aby).unwrap(), Path::new("a/y"));
    n.assert_invariants();
}

#[test]
fn concurrent_exchange_has_no_shared_sentinel_race() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let n = Arc::new(Nodes::default());
    let mut pairs = Vec::new();
    for i in 0..4 {
        let da = PathBuf::from(format!("d{i}/a"));
        let db = PathBuf::from(format!("d{i}/b"));
        let a_ino = n.lookup(&da);
        let ac_ino = n.lookup(&da.join("sub/f"));
        let b_ino = n.lookup(&db);
        let bc_ino = n.lookup(&db.join("sub/f"));
        pairs.push((i, da, db, [a_ino, ac_ino, b_ino, bc_ino]));
    }
    let shared_a = n.lookup(Path::new("shared/x"));
    let shared_b = n.lookup(Path::new("shared/y"));

    let done = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();

    for (_, da, db, _) in &pairs {
        let (n, da, db) = (Arc::clone(&n), da.clone(), db.clone());
        handles.push(std::thread::spawn(move || {
            for _ in 0..2000 {
                n.exchange(&da, &db);
            }
        }));
    }
    for _ in 0..2 {
        let n = Arc::clone(&n);
        handles.push(std::thread::spawn(move || {
            for _ in 0..2000 {
                n.exchange(Path::new("shared/x"), Path::new("shared/y"));
            }
        }));
    }

    let reader_pairs: Vec<(String, [u64; 4])> = pairs
        .iter()
        .map(|(i, _, _, inos)| (format!("d{i}"), *inos))
        .collect();
    let mut readers = Vec::new();
    for _ in 0..2 {
        let (n, done, rp) = (Arc::clone(&n), Arc::clone(&done), reader_pairs.clone());
        readers.push(std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                for (dir, inos) in &rp {
                    for &ino in inos {
                        let p = n
                            .path(ino)
                            .unwrap_or_else(|| panic!("ino {ino} detached under {dir}"));
                        assert!(p.starts_with(dir), "cross-dir leak: ino {ino} -> {p:?}");
                        assert!(!p.to_string_lossy().contains('\0'));
                    }
                }
                let sx = n.path(shared_a).expect("shared_a detached");
                let sy = n.path(shared_b).expect("shared_b detached");
                assert!(sx.starts_with("shared") && sy.starts_with("shared"));
                n.assert_invariants();
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for r in readers {
        r.join().unwrap();
    }
    // 偶数次互换回到原位，且所有子树路径都完好无损。
    for (_, da, db, [a_ino, ac_ino, b_ino, bc_ino]) in &pairs {
        assert_eq!(n.path(*a_ino).as_deref(), Some(da.as_path()));
        assert_eq!(n.path(*ac_ino).as_deref(), Some(da.join("sub/f").as_path()));
        assert_eq!(n.path(*b_ino).as_deref(), Some(db.as_path()));
        assert_eq!(n.path(*bc_ino).as_deref(), Some(db.join("sub/f").as_path()));
    }
    assert_eq!(n.path(shared_a).as_deref(), Some(Path::new("shared/x")));
    assert_eq!(n.path(shared_b).as_deref(), Some(Path::new("shared/y")));
    n.assert_invariants();

    for (_, _, _, inos) in pairs {
        for ino in inos {
            n.forget(ino, 1);
        }
    }
    n.forget(shared_a, 1);
    n.forget(shared_b, 1);
    assert_eq!(n.len(), 1);
    n.assert_invariants();
}

#[test]
fn concurrent_rename_stress() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let n = Arc::new(Nodes::default());
    let mut tracked = Vec::new();
    for i in 0..3 {
        let p = PathBuf::from(format!("p{i}/a"));
        let d = n.lookup(&p);
        let c = n.lookup(&p.join("f"));
        tracked.push((i, d, c));
    }
    let race_a = n.lookup(Path::new("race/a"));
    let done = Arc::new(AtomicBool::new(false));
    let mut writers = Vec::new();

    for i in 0..3 {
        let n = Arc::clone(&n);
        let a = PathBuf::from(format!("p{i}/a"));
        let b = PathBuf::from(format!("p{i}/b"));
        writers.push(std::thread::spawn(move || {
            for _ in 0..1500 {
                n.rename(&a, &b);
                n.rename(&b, &a);
            }
        }));
    }
    // 直接压测旧实现的 remove(to) -> lock() 间隙：并发 rename 与 lookup(to)。
    {
        let n = Arc::clone(&n);
        writers.push(std::thread::spawn(move || {
            for _ in 0..1500 {
                n.rename(Path::new("race/a"), Path::new("race/b"));
                n.rename(Path::new("race/b"), Path::new("race/a"));
            }
        }));
    }

    let mut helpers = Vec::new();
    {
        let (n, done) = (Arc::clone(&n), Arc::clone(&done));
        helpers.push(std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let ino = n.lookup(Path::new("race/b"));
                n.forget(ino, 1);
            }
        }));
    }
    {
        let (n, done, tracked) = (Arc::clone(&n), Arc::clone(&done), tracked.clone());
        helpers.push(std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                for &(i, d, c) in &tracked {
                    let prefix = format!("p{i}");
                    let dp = n.path(d).expect("ping-pong dir detached");
                    let cp = n.path(c).expect("ping-pong child detached");
                    assert!(dp.starts_with(&prefix) && cp.starts_with(&prefix));
                }
                n.assert_invariants();
            }
        }));
    }

    for w in writers {
        w.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for h in helpers {
        h.join().unwrap();
    }
    assert_eq!(n.path(race_a).as_deref(), Some(Path::new("race/a")));
    n.assert_invariants();
}

#[test]
fn ino_for_matches_lookup_without_bumping_refcount() {
    let n = Nodes::default();
    let hinted = n.ino_for(Path::new("sub/a.txt"));
    assert_eq!(n.lookup(Path::new("sub/a.txt")), hinted);
    // 只有一次 lookup，forget(1) 后应正常释放。
    n.forget(hinted, 1);
    assert_eq!(n.path(hinted), None);
    assert_eq!(n.len(), 1);
    n.assert_invariants();

    // 仅由 ino_for 预分配（lookups == 0）的目标及子路径被改名覆盖时，直接回收不泄漏。
    let src = n.ino_for(Path::new("src/file"));
    let dst = n.ino_for(Path::new("dst"));
    let dst_child = n.ino_for(Path::new("dst/stale"));
    assert_eq!(n.len(), 4);
    n.rename(Path::new("src"), Path::new("dst"));
    assert_eq!(n.path(dst), None);
    assert_eq!(n.path(dst_child), None);
    assert_eq!(n.path(src).as_deref(), Some(Path::new("dst/file")));
    assert_eq!(n.len(), 2);
    n.assert_invariants();

    // 对调保留 ino_for 节点的编号，后续 lookup 不重复发号，forget(1) 后干净释放。
    n.exchange(Path::new("dst"), Path::new("alt"));
    assert_eq!(n.path(src).as_deref(), Some(Path::new("alt/file")));
    assert_eq!(n.lookup(Path::new("alt/file")), src);
    n.forget(src, 1);
    assert_eq!(n.len(), 1);
    n.assert_invariants();
}

#[test]
fn ino_for_hints_evict_lru_and_stay_bounded() {
    let n = Nodes::with_hint_cap(4);
    let a = n.ino_for(Path::new("a"));
    let b = n.ino_for(Path::new("b"));
    let c = n.ino_for(Path::new("c"));
    let d = n.ino_for(Path::new("d"));
    assert_eq!(n.len(), 5); // ROOT + 4 hints

    // 再次访问 `a` 刷新其 LRU 顺序；随后把 `b` 提升为 lookup(1)，不再占提示配额。
    assert_eq!(n.ino_for(Path::new("a")), a);
    assert_eq!(n.lookup(Path::new("b")), b);
    // 此时只有 3 个提示（c, d, a）+ 1 个 lookup（b）；新增 2 个提示应只淘汰最旧的 `c`。
    let e = n.ino_for(Path::new("e"));
    let f = n.ino_for(Path::new("f"));
    assert_eq!(n.path(c), None, "最久未用的提示节点 c 应被淘汰");
    assert_eq!(n.path(a).as_deref(), Some(Path::new("a")));
    assert_eq!(n.path(b).as_deref(), Some(Path::new("b")));
    assert_eq!(n.path(d).as_deref(), Some(Path::new("d")));
    assert_eq!(n.path(e).as_deref(), Some(Path::new("e")));
    assert_eq!(n.path(f).as_deref(), Some(Path::new("f")));
    assert_eq!(n.len(), 6); // ROOT + b(lookup) + 4 hints
    n.assert_invariants();

    // 大量只走 readdir 的条目不会导致表或队列无界膨胀。
    for i in 0..500 {
        let p = PathBuf::from(format!("dir/file-{i}"));
        let _ = n.ino_for(&p);
    }
    assert_eq!(n.len(), 6); // ROOT + b(lookup) + 4 hints
    assert_eq!(n.path(b).as_deref(), Some(Path::new("b")));
    n.assert_invariants();

    // 反复碰同一个提示节点也不会撑大队列。
    let hot = Path::new("dir/file-499");
    let hot_ino = n.ino_for(hot);
    for _ in 0..300 {
        assert_eq!(n.ino_for(hot), hot_ino);
    }
    n.assert_invariants();

    n.forget(b, 1);
    assert_eq!(n.len(), 5); // ROOT + 4 hints
    n.assert_invariants();
}

#[test]
fn remove_subtree_detaches_root_and_descendants_without_touching_siblings() {
    let n = Nodes::default();
    let d = n.lookup(Path::new("d"));
    let df = n.lookup(Path::new("d/f"));
    let dsub = n.lookup(Path::new("d/sub/g"));
    let d_hint = n.ino_for(Path::new("d/hint"));
    let sibling = n.lookup(Path::new("d2/x"));
    let sibling_prefix = n.lookup(Path::new("dir/y"));

    n.remove_subtree(Path::new("d"));
    assert_eq!(n.path(d), None);
    assert_eq!(n.path(df), None);
    assert_eq!(n.path(dsub), None);
    assert_eq!(n.path(d_hint), None);
    assert_eq!(n.path(sibling).as_deref(), Some(Path::new("d2/x")));
    assert_eq!(n.path(sibling_prefix).as_deref(), Some(Path::new("dir/y")));
    assert_eq!(n.path(ROOT).as_deref(), Some(Path::new("")));
    // 之后重新 lookup 拿到全新编号（S6）。
    let d_new = n.lookup(Path::new("d"));
    assert_ne!(d_new, d);
    // 空路径（ROOT）不受影响。
    n.remove_subtree(Path::new(""));
    assert_eq!(n.path(ROOT).as_deref(), Some(Path::new("")));
    n.assert_invariants();
}
