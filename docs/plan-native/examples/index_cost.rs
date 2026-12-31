//! Storage experiment only. The input is synthetic. Every run uses a new temporary directory.
use aigit_store::{Database, Durability};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::tempdir;

const HOT_FILES: u64 = 10;
const EDITS: u64 = 100_000;
type Hash = [u8; 32];

fn contents(file: u64, version: u64) -> [u8; 32] {
    let mut data = [b' '; 32];
    data[..8].copy_from_slice(&file.to_be_bytes());
    data[8..16].copy_from_slice(&version.to_be_bytes());
    data
}

fn digest(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

fn key(tag: u8, number: u64) -> Vec<u8> {
    [&[tag][..], &number.to_be_bytes()].concat()
}

fn blob(hash: &Hash) -> Vec<u8> {
    [b"b", hash.as_slice()].concat()
}

// Read the published length, excluding the journal's preallocated suffix.
fn length(path: &Path) -> io::Result<u64> {
    let mut buf = [0; 16];
    File::open(path)?.read_exact(&mut buf)?;
    assert_eq!(&buf[..8], b"AIGITDB2");
    Ok(u64::from_ne_bytes(buf[8..16].try_into().unwrap()))
}

fn edit(seq: u64) -> (u64, Hash, Hash, [u8; 32]) {
    let file = (seq - 1) % HOT_FILES;
    let data = contents(file, seq);
    let base = contents(file, seq.saturating_sub(HOT_FILES));
    (file, digest(&base), digest(&data), data)
}

fn store(initial: u64, edits: u64, batch: u64, indexes: bool) -> io::Result<()> {
    let temp = tempdir()?;
    let path = temp.path().join("history.db");
    let db = Database::open(&path, true)?;
    db.write(Durability::Sync, |db| -> io::Result<()> {
        for file in 0..initial {
            let data = contents(file, 0);
            let hash = digest(&data);
            db.put(blob(&hash), data.to_vec());
            db.put(key(b'p', file), hash.to_vec());
        }
        Ok(())
    })?;
    let origin = length(&path)?;
    for first in (0..edits).step_by(batch as usize) {
        db.write(Durability::Buffered, |db| -> io::Result<()> {
            for _ in first..edits.min(first + batch) {
                let seq = db.next_event();
                let (file, old, hash, data) = edit(seq);
                let record = [file.to_be_bytes().as_slice(), &old, &hash].concat();
                if indexes {
                    assert_eq!(db.get(&key(b'p', file))?.unwrap(), old);
                    db.put(blob(&hash), data.to_vec());
                    db.put(key(b'p', file), hash.to_vec());
                    db.put(key(b'e', seq), record);
                    db.put(
                        [key(b'h', file), seq.to_be_bytes().to_vec()].concat(),
                        Vec::new(),
                    );
                } else {
                    db.put(key(b'e', seq), [record, data.to_vec()].concat());
                }
            }
            Ok(())
        })?;
    }
    db.sync_events()?;
    let growth = length(&path)? - origin;
    drop(db);
    let db = Database::open(&path, false)?;
    db.read(|db| -> io::Result<()> {
        assert_eq!(db.watermarks()?, (edits, edits));
        for seq in 1..=edits {
            let (file, old, hash, data) = edit(seq);
            let row = db.get(&key(b'e', seq))?.unwrap();
            assert_eq!(&row[..8], &file.to_be_bytes());
            assert_eq!(&row[8..40], &old);
            assert_eq!(&row[40..72], &hash);
            if indexes {
                let entry = [key(b'h', file), seq.to_be_bytes().to_vec()].concat();
                assert!(db.get(&entry)?.is_some());
                assert_eq!(db.get(&blob(&hash))?.unwrap(), data);
                if seq + HOT_FILES > edits {
                    assert_eq!(db.get(&key(b'p', file))?.unwrap(), hash);
                }
            } else {
                assert_eq!(&row[72..], &data);
            }
        }
        Ok(())
    })?;
    println!("files={initial} edits={edits} batch={batch} indexes={indexes} bytes={growth}");
    Ok(())
}

// Reference layout for fixed-size inputs only. Build the index after writing the log.
const ROW: usize = 112;
type Index = BTreeMap<u64, Vec<(u64, u64)>>;

fn flat_row(seq: u64) -> [u8; ROW] {
    let (file, old, hash, data) = edit(seq);
    let mut row = [0; ROW];
    row[..8].copy_from_slice(&seq.to_be_bytes());
    row[8..16].copy_from_slice(&file.to_be_bytes());
    row[16..48].copy_from_slice(&old);
    row[48..80].copy_from_slice(&hash);
    row[80..].copy_from_slice(&data);
    row
}

fn append_index(log: &Path, index: &mut Index, from: u64, end: u64) -> io::Result<()> {
    let mut input = BufReader::new(File::open(log)?);
    input.seek(SeekFrom::Start(from * ROW as u64))?;
    for number in from..end {
        let mut row = [0; ROW];
        input.read_exact(&mut row)?;
        assert_eq!(row, flat_row(number + 1));
        let file = u64::from_be_bytes(row[8..16].try_into().unwrap());
        index
            .entry(file)
            .or_default()
            .push((number + 1, number * ROW as u64));
    }
    Ok(())
}

fn write_index(path: &Path, index: &Index, covered: u64) -> io::Result<()> {
    let mut out = BufWriter::new(File::create(path)?);
    out.write_all(&covered.to_be_bytes())?;
    out.write_all(&(index.len() as u64).to_be_bytes())?;
    for (file, rows) in index {
        out.write_all(&file.to_be_bytes())?;
        out.write_all(&(rows.len() as u64).to_be_bytes())?;
        for (seq, offset) in rows {
            out.write_all(&seq.to_be_bytes())?;
            out.write_all(&offset.to_be_bytes())?;
        }
    }
    out.flush()?;
    out.get_ref().sync_all()
}

fn read_index(path: &Path) -> io::Result<(u64, Index)> {
    let mut input = BufReader::new(File::open(path)?);
    let mut next = || -> io::Result<u64> {
        let mut buf = [0; 8];
        input.read_exact(&mut buf)?;
        Ok(u64::from_be_bytes(buf))
    };
    let covered = next()?;
    let mut index = Index::new();
    for _ in 0..next()? {
        let rows = index.entry(next()?).or_default();
        for _ in 0..next()? {
            rows.push((next()?, next()?));
        }
    }
    Ok((covered, index))
}

fn flat() -> io::Result<()> {
    let temp = tempdir()?;
    let log = temp.path().join("log");
    let path = temp.path().join("index");
    let mut output = File::create(&log)?;
    for seq in 1..=EDITS {
        output.write_all(&flat_row(seq))?;
    }
    output.sync_all()?;
    drop(output);
    for count in [EDITS, EDITS - 1235, 0] {
        let mut index = Index::new();
        append_index(&log, &mut index, 0, count)?;
        write_index(&path, &index, count)?;
        drop(index);
        let (covered, mut index) = read_index(&path)?;
        append_index(&log, &mut index, covered, EDITS)?;
        let mut input = File::open(&log)?;
        // A stride coprime to 100,000 visits each row once in nonsequential order.
        for i in 0..EDITS {
            let seq = i * 7919 % EDITS + 1;
            let rows = &index[&((seq - 1) % HOT_FILES)];
            let pos = rows.binary_search_by_key(&seq, |entry| entry.0).unwrap();
            input.seek(SeekFrom::Start(rows[pos].1))?;
            let mut row = [0; ROW];
            input.read_exact(&mut row)?;
            assert_eq!(row, flat_row(seq));
        }
        let bytes = input.metadata()?.len();
        let lookup = path.metadata()?.len();
        println!("flat bytes={bytes} covered={covered} index={lookup} verified={EDITS}");
    }
    Ok(())
}

fn main() -> io::Result<()> {
    for files in [10, 1000, 100_000] {
        store(files, 1000, 1, true)?;
    }
    for indexes in [true, false] {
        for batch in [1, 100] {
            store(1000, EDITS, batch, indexes)?;
        }
    }
    flat()
}
