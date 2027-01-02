//! Read the two sides of a historical trial with one repository handle.
//! Usage: route_sources COMMIT PARENT_PATHS... -- COMMIT_PATHS...
use aigit_git::{ExistingEntry, Repository, TreeMode};
use gix::objs::{Kind, tree::EntryKind};
use std::io::{self, Write};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn append(archive: &mut tar::Builder<impl Write>, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(bytes.len() as u64);
    archive.append_data(&mut header, path, bytes)?;
    Ok(())
}

fn export(
    repo: &Repository,
    tree: &str,
    side: &str,
    paths: &[String],
    archive: &mut tar::Builder<impl Write>,
) -> Result<()> {
    for path in paths {
        let target = Path::new(side).join(path);
        let entry = repo
            .tree_lookup_raw(tree, path.as_bytes())
            .ok_or_else(|| format!("cannot look up {path} in {tree}"))?;
        match entry {
            // The same changed path may be absent on one side of an addition or deletion.
            None => continue,
            Some(ExistingEntry::File {
                mode: TreeMode::Blob,
                oid,
            }) => {
                let blob = repo.find(&oid, Kind::Blob).ok_or(oid)?;
                append(archive, &target, &blob.data)?;
            }
            Some(ExistingEntry::Dir { oid }) => {
                let dir = repo.find(&oid, Kind::Tree).ok_or(oid)?.into_tree();
                for file in dir.traverse().breadthfirst.files()? {
                    if file.mode.is_tree() {
                        continue;
                    }
                    if file.mode.kind() != EntryKind::Blob {
                        return Err(
                            format!("unsupported file mode in {path}: {}", file.filepath).into(),
                        );
                    }
                    let name = target.join(std::str::from_utf8(&file.filepath)?);
                    let blob = repo.raw().find_blob(file.oid)?;
                    append(archive, &name, &blob.data)?;
                }
            }
            Some(_) => return Err(format!("unsupported file mode: {path}").into()),
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let id = args.next().ok_or("expected a full commit id")?;
    let paths: Vec<_> = args.collect();
    let split = paths.iter().position(|s| s == "--").ok_or("expected --")?;
    let (_, repo) = aigit_git::locate(Path::new("."), |p| p.to_str().map(str::to_owned))
        .ok_or("cannot open this repository with aigit-git")?;
    let commit = repo.raw().find_commit(repo.commit(&id).ok_or(id)?)?;
    let parent = commit.parent_ids().next().ok_or("missing parent")?;
    let old = repo.raw().find_commit(parent)?.tree_id()?;
    let mut archive = tar::Builder::new(io::stdout().lock());
    export(
        &repo,
        &old.to_string(),
        "before",
        &paths[..split],
        &mut archive,
    )?;
    export(
        &repo,
        &commit.tree_id()?.to_string(),
        "new",
        &paths[split + 1..],
        &mut archive,
    )?;
    archive.finish()?;
    Ok(())
}
