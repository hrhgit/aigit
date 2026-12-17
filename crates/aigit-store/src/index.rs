//! Copy-on-write B+ tree in the journal. Keys and values occur once in
//! records. Leaves contain record offsets. Internal entries contain the
//! offset of the child's smallest record and the child's page offset.
//! A batch rewrites each affected page once, from the leaves up.
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;

const FANOUT: usize = 32;
const FOOTER: usize = 16;
pub(crate) type Changes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn key(bytes: &[u8], at: usize) -> &[u8] {
    let len = word(bytes, at) as usize;
    &bytes[at + 16..at + 16 + len]
}

fn value(bytes: &[u8], at: usize) -> &[u8] {
    let start = at + 16 + word(bytes, at) as usize;
    let size = word(bytes, at + 8) as usize;
    &bytes[start..start + size]
}

#[derive(Clone, Copy)]
struct Page<'a> {
    bytes: &'a [u8],
    level: u8,
    count: usize,
    start: usize,
}

impl<'a> Page<'a> {
    fn at(bytes: &'a [u8], pos: usize) -> Self {
        Self {
            bytes,
            level: bytes[pos],
            count: bytes[pos + 1] as usize,
            start: pos + 2,
        }
    }

    fn record(self, i: usize) -> usize {
        let stride = if self.level == 0 { 8 } else { 16 };
        word(self.bytes, self.start + stride * i) as usize
    }

    fn key(self, i: usize) -> &'a [u8] {
        key(self.bytes, self.record(i))
    }

    fn child(self, i: usize) -> usize {
        word(self.bytes, self.start + 16 * i + 8) as usize
    }

    /// Number of minima strictly before the needle, or before and including it.
    fn partition(self, needle: &[u8], inclusive: bool) -> usize {
        let (mut left, mut right) = (0, self.count);
        while left < right {
            let mid = (left + right) / 2;
            let order = self.key(mid).cmp(needle);
            if order == Ordering::Less || (inclusive && order == Ordering::Equal) {
                left = mid + 1;
            } else {
                right = mid;
            }
        }
        left
    }

    fn get(mut self, needle: &[u8]) -> Option<&'a [u8]> {
        while self.level != 0 {
            let child = self.partition(needle, true).checked_sub(1)?;
            self = Self::at(self.bytes, self.child(child));
        }
        let i = self.partition(needle, false);
        (i < self.count && self.key(i) == needle).then(|| value(self.bytes, self.record(i)))
    }

    fn visit(
        self,
        range: &Range<&[u8]>,
        reverse: bool,
        visit: &mut impl FnMut(&[u8], &[u8]) -> bool,
    ) -> bool {
        let start = if self.level == 0 {
            self.partition(range.start, false)
        } else {
            self.partition(range.start, true).saturating_sub(1)
        };
        let end = self.partition(range.end, false);
        for offset in start..end {
            let i = if reverse {
                end - 1 - (offset - start)
            } else {
                offset
            };
            let more = if self.level == 0 {
                visit(self.key(i), value(self.bytes, self.record(i)))
            } else {
                Self::at(self.bytes, self.child(i)).visit(range, reverse, visit)
            };
            if !more {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Tree<'a> {
    bytes: &'a [u8],
    root: usize,
    pub sequence: u64,
}

impl<'a> Tree<'a> {
    pub fn open(bytes: &'a [u8]) -> Self {
        if bytes.is_empty() {
            return Self {
                bytes,
                root: 0,
                sequence: 0,
            };
        }
        let footer = bytes.len() - FOOTER;
        Self {
            bytes,
            root: word(bytes, footer) as usize,
            sequence: word(bytes, footer + 8),
        }
    }

    pub fn get(self, needle: &[u8]) -> Option<&'a [u8]> {
        if self.root == 0 {
            return None;
        }
        Page::at(self.bytes, self.root).get(needle)
    }

    pub fn visit(
        self,
        range: Range<&[u8]>,
        reverse: bool,
        mut visitor: impl FnMut(&[u8], &[u8]) -> bool,
    ) {
        if self.root != 0 {
            Page::at(self.bytes, self.root).visit(&range, reverse, &mut visitor);
        }
    }

    pub fn frame(self, changes: Changes, sequence: u64) -> Vec<u8> {
        let mut frame = Frame {
            base: self.bytes.len(),
            data: Vec::new(),
        };
        let edits: Vec<_> = changes.into_iter().collect();
        let (mut level, mut links) = if self.root == 0 {
            (0, frame.leaf(None, &edits))
        } else {
            let root = Page::at(self.bytes, self.root);
            (root.level, frame.rewrite(root, &edits))
        };
        while links.len() > 1 {
            level += 1;
            links = frame.pages(level, &links);
        }
        let root = links.first().map_or(0, |link| link.page);
        frame.push(root);
        frame.data.extend_from_slice(&sequence.to_le_bytes());
        frame.data
    }
}

struct Frame {
    base: usize,
    data: Vec<u8>,
}

type Edit = (Vec<u8>, Option<Vec<u8>>);

struct Link {
    record: usize,
    page: usize,
}

impl Frame {
    fn position(&self) -> usize {
        self.base + self.data.len()
    }

    fn push(&mut self, number: usize) {
        self.data.extend_from_slice(&(number as u64).to_le_bytes());
    }

    fn pages(&mut self, level: u8, entries: &[Link]) -> Vec<Link> {
        let mut links = Vec::new();
        if entries.is_empty() {
            return links;
        }
        // Split overflowing pages evenly to leave room for later insertions.
        let capacity = entries.len().div_ceil(entries.len().div_ceil(FANOUT));
        for chunk in entries.chunks(capacity) {
            links.push(Link {
                record: chunk[0].record,
                page: self.position(),
            });
            self.data.extend_from_slice(&[level, chunk.len() as u8]);
            for entry in chunk {
                self.push(entry.record);
                if level > 0 {
                    self.push(entry.page);
                }
            }
        }
        links
    }

    fn leaf(&mut self, old: Option<Page<'_>>, edits: &[Edit]) -> Vec<Link> {
        let mut entries = Vec::with_capacity(old.map_or(0, |p| p.count) + edits.len());
        let mut i = 0;
        for (key, value) in edits {
            if let Some(page) = old {
                while i < page.count && page.key(i) < key.as_slice() {
                    entries.push(Link {
                        record: page.record(i),
                        page: 0,
                    });
                    i += 1;
                }
                if i < page.count && page.key(i) == key.as_slice() {
                    i += 1;
                }
            }
            if let Some(value) = value {
                entries.push(Link {
                    record: self.position(),
                    page: 0,
                });
                self.push(key.len());
                self.push(value.len());
                self.data.extend_from_slice(key);
                self.data.extend_from_slice(value);
            }
        }
        if let Some(page) = old {
            for j in i..page.count {
                entries.push(Link {
                    record: page.record(j),
                    page: 0,
                });
            }
        }
        self.pages(0, &entries)
    }

    fn rewrite(&mut self, page: Page<'_>, mut edits: &[Edit]) -> Vec<Link> {
        if page.level == 0 {
            return self.leaf(Some(page), edits);
        }
        let mut children = Vec::with_capacity(page.count);
        for i in 0..page.count {
            let count = if i + 1 == page.count {
                edits.len()
            } else {
                let next_key = page.key(i + 1);
                edits.partition_point(|(k, _)| k.as_slice() < next_key)
            };
            if count == 0 {
                children.push(Link {
                    record: page.record(i),
                    page: page.child(i),
                });
            } else {
                let child = Page::at(page.bytes, page.child(i));
                children.extend(self.rewrite(child, &edits[..count]));
                edits = &edits[count..];
            }
        }
        self.pages(page.level, &children)
    }
}
