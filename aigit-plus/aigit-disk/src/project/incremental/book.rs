//! A cursor and the rows it describes are read and published as one generation.
use super::{Roots, Rows, Walk, macos};
use crate::{Result, err, remove};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) const FORMAT: u32 = 1;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Book {
    pub(super) version: u32,
    pub(super) generation: u64,
    pub(super) roots: Roots,
    pub(super) rows: Rows,
}

pub(super) fn load(path: &Path, name: &str) -> Result<Book> {
    remove::check_optional_regular_file(path, name).map_err(remove::map_error)?;
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Book::default()),
        Err(e) => return Err(e.into()),
    };
    let book: Book = serde_json::from_slice(&data)?;
    if book.version != FORMAT {
        return err(
            "compare_format",
            format!("不支持第 {} 版计量记录，已保留原文件", book.version),
        );
    }
    Ok(book)
}

pub(super) fn observe<'a>(
    walk: &mut Walk,
    common: &'a Path,
    worktrees: impl Iterator<Item = &'a PathBuf>,
    before: Book,
    check: Option<(&Path, bool)>,
) -> Result<Roots> {
    let roots = worktrees
        .map(PathBuf::as_path)
        .chain(std::iter::once(common))
        .map(fs::canonicalize)
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    walk.before = before.rows;
    let (next, changes) = match check {
        Some((state, early)) => macos::observe(
            &roots,
            &before.roots,
            Some(&mut |root, device| {
                if early {
                    walk.prefetch(root, device, state)
                }
            }),
        ),
        None => macos::observe(&roots, &before.roots, None),
    };
    walk.changes = changes;
    for c in walk.changes.values_mut() {
        walk.aliases.append(&mut c.aliases);
    }
    Ok(next)
}
