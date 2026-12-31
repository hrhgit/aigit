//! [length, start, records and pages, root, last event, checksum].
//! All offsets are relative to the beginning of the append area. Chaining the
//! checksum binds a COW page to the exact prefix its offsets refer to.
use crate::{index::Tree, invalid};
use std::io;

pub(crate) const HEADER: usize = 16;
const DIGEST: usize = 16;
pub(crate) const FOOTER: usize = 16 + DIGEST;
pub(crate) const MIN_LEN: usize = HEADER + FOOTER;

pub(crate) fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn checksum(prefix: &[u8], body: &[u8]) -> [u8; DIGEST] {
    let previous = if prefix.is_empty() {
        &[0; DIGEST][..]
    } else {
        &prefix[prefix.len() - DIGEST..]
    };
    let mut hash = blake3::Hasher::new();
    hash.update(previous);
    hash.update(body);
    hash.finalize().as_bytes()[..DIGEST].try_into().unwrap()
}

pub(crate) fn seal(prefix: &[u8], frame: &mut Vec<u8>) {
    let length = (frame.len() + DIGEST) as u64;
    frame[..8].copy_from_slice(&length.to_le_bytes());
    frame[8..HEADER].copy_from_slice(&(prefix.len() as u64).to_le_bytes());
    frame.extend_from_slice(&checksum(prefix, frame));
}

pub(crate) fn ends_with_empty_tree(bytes: &[u8]) -> bool {
    let Some(start) = bytes.len().checked_sub(MIN_LEN) else {
        return false;
    };
    word(bytes, start) == MIN_LEN as u64 && word(bytes, start + 8) == start as u64
}

/// A cursor always stands at a verified transaction boundary. Callers decide
/// whether an invalid next frame is a damaged checkpoint or a torn append.
#[derive(Default)]
pub(crate) struct Cursor {
    pub end: usize,
    pub sequence: u64,
}

impl Cursor {
    pub fn advance(&mut self, bytes: &[u8]) -> io::Result<()> {
        let (prefix, rest) = bytes.split_at(self.end);
        if rest.len() < MIN_LEN {
            return Err(invalid("帧头或页脚不完整"));
        }
        let length = usize::try_from(word(rest, 0)).map_err(|_| invalid("帧长溢出"))?;
        if length < MIN_LEN || length > rest.len() || word(rest, 8) != self.end as u64 {
            return Err(invalid("帧长或起点不符"));
        }
        let (body, digest) = rest[..length].split_at(length - DIGEST);
        if checksum(prefix, body) != digest {
            return Err(invalid("帧校验失败"));
        }
        let end = self.end + length;
        let tree = Tree::open(&bytes[..end]);
        tree.validate(self.sequence)?;
        self.sequence = tree.sequence;
        self.end = end;
        Ok(())
    }
}
