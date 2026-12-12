//! Rewriting raw 40/64-hex OID conflict markers written by `git merge-tree`
//! into human-readable branch/trunk labels (e.g. `aigit/w2` vs `main (fe03233d)`).
use aigit_core::error::Result;
use aigit_core::{ExistingEntry, Git, TreeEdit, TreeEditor, TreeMode};
use std::collections::BTreeSet;

fn is_hex_oid(bytes: &[u8]) -> bool {
    matches!(bytes.len(), 40 | 64) && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn split_line_ending(line: &[u8]) -> (&[u8], &[u8]) {
    if let Some(body) = line.strip_suffix(b"\r\n") {
        (body, b"\r\n")
    } else if let Some(body) = line.strip_suffix(b"\n") {
        (body, b"\n")
    } else {
        (line, b"")
    }
}

/// Parse a conflict marker line consisting of `n >= 7` repeats of `ch`, one
/// space, and a raw 40/64-hex OID (optionally followed by `:<path>` for rename
/// conflicts). Returns `(marker_len, suffix_from_colon_if_any)`.
fn parse_oid_marker(body: &[u8], ch: u8) -> Option<(usize, &[u8])> {
    let n = body.iter().take_while(|&&b| b == ch).count();
    if n < 7 || body.get(n) != Some(&b' ') {
        return None;
    }
    let rest = &body[n + 1..];
    if let Some(colon) = rest.iter().position(|&b| b == b':') {
        if is_hex_oid(&rest[..colon]) {
            return Some((n, &rest[colon..]));
        }
        return None;
    }
    is_hex_oid(rest).then_some((n, &b""[..]))
}

fn rewrite_blob(
    bytes: &[u8],
    ours_label: &str,
    base_label: &str,
    theirs_label: &str,
) -> Option<Vec<u8>> {
    if bytes.contains(&0) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() + 64);
    let mut changed = false;
    let mut open_widths: Vec<usize> = Vec::new();
    for raw in bytes.split_inclusive(|&b| b == b'\n') {
        let (body, ending) = split_line_ending(raw);
        if let Some((n, suffix)) = parse_oid_marker(body, b'<') {
            open_widths.push(n);
            out.resize(out.len() + n, b'<');
            out.push(b' ');
            out.extend_from_slice(ours_label.as_bytes());
            out.extend_from_slice(suffix);
            out.extend_from_slice(ending);
            changed = true;
            continue;
        }
        if let Some(&top) = open_widths.last() {
            if let Some((n, suffix)) = parse_oid_marker(body, b'|')
                && n == top
            {
                out.resize(out.len() + n, b'|');
                out.push(b' ');
                out.extend_from_slice(base_label.as_bytes());
                out.extend_from_slice(suffix);
                out.extend_from_slice(ending);
                changed = true;
                continue;
            }
            if let Some((n, suffix)) = parse_oid_marker(body, b'>')
                && n == top
            {
                open_widths.pop();
                out.resize(out.len() + n, b'>');
                out.push(b' ');
                out.extend_from_slice(theirs_label.as_bytes());
                out.extend_from_slice(suffix);
                out.extend_from_slice(ending);
                changed = true;
                continue;
            }
        }
        out.extend_from_slice(raw);
    }
    changed.then_some(out)
}

/// Rewrite raw 40/64-hex OID conflict marker labels in `conflicts` blobs of
/// `tree` to readable labels (`ours_label`, `base_label`, `theirs_label`).
/// Non-blob entries, binaries, and already-labeled markers are left untouched.
pub(super) fn relabel_conflict_markers(
    git: &Git,
    tree: &str,
    conflicts: &[String],
    ours_label: &str,
    base_label: &str,
    theirs_label: &str,
) -> Result<String> {
    if conflicts.is_empty() {
        return Ok(tree.to_string());
    }
    let mut editor = TreeEditor::new(git);
    let mut targets: Vec<(&str, TreeMode, String)> = Vec::new();
    let mut ids = BTreeSet::new();
    for path in conflicts {
        let Ok(Some(ExistingEntry::File { mode, oid })) = editor.lookup(tree, path.as_bytes())
        else {
            continue;
        };
        if matches!(mode, TreeMode::Blob | TreeMode::BlobExecutable) {
            ids.insert(oid.clone());
            targets.push((path.as_str(), mode, oid));
        }
    }
    if ids.is_empty() {
        return Ok(tree.to_string());
    }
    let loaded = super::resolution::blobs(git, &ids)?;
    let mut edits = Vec::new();
    for (path, mode, oid) in targets {
        let Some(bytes) = loaded.get(&oid) else {
            continue;
        };
        if let Some(updated) = rewrite_blob(bytes, ours_label, base_label, theirs_label) {
            let new_oid = git.write_blob_bytes(&updated)?;
            edits.push((
                path.as_bytes().to_vec(),
                TreeEdit::Set { mode, oid: new_oid },
            ));
        }
    }
    if edits.is_empty() {
        return Ok(tree.to_string());
    }
    editor.apply(tree, &edits)
}

#[cfg(test)]
mod tests {
    use super::rewrite_blob;

    #[test]
    fn rewrites_standard_diff3_rename_crlf_and_skips_human_or_binary() {
        let h1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let h2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let h3 = "cccccccccccccccccccccccccccccccccccccccc";
        let standard = format!("top\n<<<<<<< {h1}\nours\n=======\ntheirs\n>>>>>>> {h2}\nbottom\n");
        let got = String::from_utf8(
            rewrite_blob(
                standard.as_bytes(),
                "aigit/w2",
                "base (11111111)",
                "main (fe03233d)",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            got,
            "top\n<<<<<<< aigit/w2\nours\n=======\ntheirs\n>>>>>>> main (fe03233d)\nbottom\n"
        );

        // diff3 + rename path + CRLF + custom marker width (9)
        let diff3 = format!(
            "<<<<<<<<< {h1}:old.txt\r\nours\r\n||||||||| {h3}:base.txt\r\nbase\r\n=========\r\ntheirs\r\n>>>>>>>>> {h2}:new.txt\r\n"
        );
        let got_diff3 = String::from_utf8(
            rewrite_blob(
                diff3.as_bytes(),
                "HEAD",
                "base (11111111)",
                "main (fe03233d)",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            got_diff3,
            "<<<<<<<<< HEAD:old.txt\r\nours\r\n||||||||| base (11111111):base.txt\r\nbase\r\n=========\r\ntheirs\r\n>>>>>>>>> main (fe03233d):new.txt\r\n"
        );

        // Already-labeled markers and binary blobs stay untouched.
        let labeled = b"<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> main\n";
        assert!(rewrite_blob(labeled, "a", "b", "c").is_none());
        let binary = format!("\0<<<<<<< {h1}\n=======\n>>>>>>> {h2}\n");
        assert!(rewrite_blob(binary.as_bytes(), "a", "b", "c").is_none());
    }
}
