//! Copy-on-write B+ tree in the journal. Keys and values occur once in
//! records. Leaves contain record offsets. Internal entries contain the
//! offset of the child's smallest record and the child's page offset.
//! A batch rewrites each affected page once, from the leaves up.
use crate::frame::{self, FOOTER, word};
use crate::invalid;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;

const FANOUT: usize = 32;
pub(crate) type Changes = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

fn record(bytes: &[u8], at: usize, limit: usize) -> std::io::Result<(&[u8], &[u8])> {
    let header_end = at
        .checked_add(16)
        .ok_or_else(|| invalid("record offset overflow"))?;
    if header_end > limit || header_end > bytes.len() {
        return Err(invalid("record header is outside the committed prefix"));
    }
    let key_size = usize::try_from(word(bytes, at))
        .map_err(|_| invalid("record key length is not representable"))?;
    let value_size = usize::try_from(word(bytes, at + 8))
        .map_err(|_| invalid("record value length is not representable"))?;
    let key_end = header_end
        .checked_add(key_size)
        .ok_or_else(|| invalid("record key length overflow"))?;
    let end = key_end
        .checked_add(value_size)
        .ok_or_else(|| invalid("record value length overflow"))?;
    if end > limit || end > bytes.len() {
        return Err(invalid("record extends beyond the committed prefix"));
    }
    Ok((&bytes[header_end..key_end], &bytes[key_end..end]))
}

#[derive(Clone, Copy)]
struct Page<'a> {
    bytes: &'a [u8],
    pos: usize,
    level: u8,
    count: usize,
    start: usize,
}

impl<'a> Page<'a> {
    fn at(bytes: &'a [u8], pos: usize, limit: usize) -> std::io::Result<Self> {
        let start = pos
            .checked_add(2)
            .ok_or_else(|| invalid("tree page offset overflow"))?;
        if start > limit || start > bytes.len() {
            return Err(invalid("tree page header is outside the committed prefix"));
        }
        let count = bytes[pos + 1] as usize;
        if count == 0 || count > FANOUT {
            return Err(invalid("tree page has an invalid item count"));
        }
        let page = Self {
            bytes,
            pos,
            level: bytes[pos],
            count,
            start,
        };
        let stride = if page.level == 0 { 8 } else { 16 };
        let end = count
            .checked_mul(stride)
            .and_then(|size| start.checked_add(size))
            .ok_or_else(|| invalid("tree page size overflow"))?;
        if end > limit {
            return Err(invalid("tree page extends beyond the committed prefix"));
        }
        Ok(page)
    }

    fn record_offset(self, i: usize) -> std::io::Result<usize> {
        if i >= self.count {
            return Err(invalid("tree page item index is out of range"));
        }
        let stride = if self.level == 0 { 8 } else { 16 };
        let at = self.start + stride * i;
        let record = usize::try_from(word(self.bytes, at))
            .map_err(|_| invalid("record offset is not representable"))?;
        if record >= self.pos {
            return Err(invalid("tree page points to a non-prior record"));
        }
        Ok(record)
    }

    fn key(self, i: usize) -> std::io::Result<&'a [u8]> {
        Ok(record(self.bytes, self.record_offset(i)?, self.pos)?.0)
    }

    fn value(self, i: usize) -> std::io::Result<&'a [u8]> {
        Ok(record(self.bytes, self.record_offset(i)?, self.pos)?.1)
    }

    fn child(self, i: usize) -> std::io::Result<Self> {
        if self.level == 0 || i >= self.count {
            return Err(invalid("leaf page has no child page"));
        }
        let child = usize::try_from(word(self.bytes, self.start + 16 * i + 8))
            .map_err(|_| invalid("child page offset is not representable"))?;
        if child >= self.pos {
            return Err(invalid("tree page points to a non-prior child page"));
        }
        let page = Self::at(self.bytes, child, self.pos)?;
        if page.level.checked_add(1) != Some(self.level) {
            return Err(invalid("tree page points to a child at the wrong level"));
        }
        Ok(page)
    }

    /// Number of minima strictly before the needle, or before and including it.
    fn partition(self, needle: &[u8], inclusive: bool) -> std::io::Result<usize> {
        let (mut left, mut right) = (0, self.count);
        while left < right {
            let mid = (left + right) / 2;
            let order = self.key(mid)?.cmp(needle);
            if order == Ordering::Less || (inclusive && order == Ordering::Equal) {
                left = mid + 1;
            } else {
                right = mid;
            }
        }
        Ok(left)
    }

    fn get(mut self, needle: &[u8]) -> std::io::Result<Option<&'a [u8]>> {
        while self.level != 0 {
            let Some(child) = self.partition(needle, true)?.checked_sub(1) else {
                return Ok(None);
            };
            self = self.child(child)?;
        }
        let i = self.partition(needle, false)?;
        if i < self.count && self.key(i)? == needle {
            Ok(Some(self.value(i)?))
        } else {
            Ok(None)
        }
    }

    // Walk leaves without a sentinel upper bound. Every byte string, including
    // the empty key and arbitrarily long runs of 0xff, is a legitimate key.
    fn copy_records(self, frame: &mut Frame, entries: &mut Vec<Link>) -> std::io::Result<()> {
        for i in 0..self.count {
            if self.level == 0 {
                let (key, value) = record(self.bytes, self.record_offset(i)?, self.pos)?;
                entries.push(frame.record(key, value));
            } else {
                self.child(i)?.copy_records(frame, entries)?;
            }
        }
        Ok(())
    }

    fn visit(
        self,
        range: &Range<&[u8]>,
        reverse: bool,
        visit: &mut impl FnMut(&[u8], &[u8]) -> bool,
    ) -> std::io::Result<bool> {
        let start = if self.level == 0 {
            self.partition(range.start, false)?
        } else {
            self.partition(range.start, true)?.saturating_sub(1)
        };
        let end = self.partition(range.end, false)?;
        if start > end {
            return Err(invalid("tree page range is inconsistent"));
        }
        for offset in start..end {
            let i = if reverse {
                end - 1 - (offset - start)
            } else {
                offset
            };
            let more = if self.level == 0 {
                visit(self.key(i)?, self.value(i)?)
            } else {
                self.child(i)?.visit(range, reverse, visit)?
            };
            if !more {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Tree<'a> {
    bytes: &'a [u8],
    root: u64,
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
            root: word(bytes, footer),
            sequence: word(bytes, footer + 8),
        }
    }

    fn root_page(self) -> std::io::Result<Option<Page<'a>>> {
        if self.root == 0 {
            return Ok(None);
        }
        let pos = usize::try_from(self.root)
            .map_err(|_| invalid("tree root offset is not representable"))?;
        Page::at(self.bytes, pos, self.bytes.len() - FOOTER).map(Some)
    }

    /// Validate the published root and its immediate references before lookup.
    pub fn validate(self, minimum_sequence: u64) -> std::io::Result<()> {
        if minimum_sequence > self.sequence {
            return Err(invalid("journal sequence is below the required watermark"));
        }
        if let Some(page) = self.root_page()? {
            return validate_page(page);
        }
        // Event-only transactions and deleting the last key have no pages.
        if !self.bytes.is_empty() && !frame::ends_with_empty_tree(self.bytes) {
            return Err(invalid("nonempty frame has an empty tree root"));
        }
        Ok(())
    }

    pub fn get_checked(self, needle: &[u8]) -> std::io::Result<Option<&'a [u8]>> {
        match self.root_page()? {
            Some(page) => page.get(needle),
            None => Ok(None),
        }
    }

    pub fn visit(
        self,
        range: Range<&[u8]>,
        reverse: bool,
        mut visitor: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> std::io::Result<()> {
        if let Some(page) = self.root_page()? {
            page.visit(&range, reverse, &mut visitor)?;
        }
        Ok(())
    }

    pub fn frame(self, changes: Changes, sequence: u64) -> std::io::Result<Vec<u8>> {
        let mut frame = Frame::new(self.bytes.len());
        let edits: Vec<_> = changes.into_iter().collect();
        let (level, links) = match self.root_page()? {
            None => (0, frame.leaf(None, &edits)?),
            Some(root) => (root.level, frame.rewrite(root, &edits)?),
        };
        frame.finish(self.bytes, sequence, level, links)
    }

    pub fn compact(self) -> std::io::Result<Vec<u8>> {
        let mut frame = Frame::new(0);
        let mut entries = Vec::new();
        if let Some(page) = self.root_page()? {
            page.copy_records(&mut frame, &mut entries)?;
        }
        let links = frame.pages(0, &entries);
        frame.finish(&[], self.sequence, 0, links)
    }
}

fn validate_page(page: Page<'_>) -> std::io::Result<()> {
    let mut previous: Option<&[u8]> = None;
    for i in 0..page.count {
        let current = page.key(i)?;
        if previous.is_some_and(|old| old >= current) {
            return Err(invalid("tree page record keys are not strictly ordered"));
        }
        previous = Some(current);
        if page.level != 0 {
            page.child(i)?;
        }
    }
    Ok(())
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
    fn new(base: usize) -> Self {
        Self {
            base,
            data: vec![0; frame::HEADER],
        }
    }

    fn finish(
        mut self,
        prefix: &[u8],
        sequence: u64,
        mut level: u8,
        mut links: Vec<Link>,
    ) -> std::io::Result<Vec<u8>> {
        while links.len() > 1 {
            level = level
                .checked_add(1)
                .ok_or_else(|| invalid("tree level overflow"))?;
            links = self.pages(level, &links);
        }
        self.push(links.first().map_or(0, |link| link.page));
        self.data.extend_from_slice(&sequence.to_le_bytes());
        frame::seal(prefix, &mut self.data);
        Ok(self.data)
    }

    fn record(&mut self, key: &[u8], value: &[u8]) -> Link {
        let record = self.position();
        self.push(key.len());
        self.push(value.len());
        self.data.extend_from_slice(key);
        self.data.extend_from_slice(value);
        Link { record, page: 0 }
    }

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

    fn leaf(&mut self, old: Option<Page<'_>>, edits: &[Edit]) -> std::io::Result<Vec<Link>> {
        let mut entries = Vec::with_capacity(old.map_or(0, |p| p.count) + edits.len());
        let mut i = 0;
        for (key, value) in edits {
            if let Some(page) = old {
                while i < page.count && page.key(i)? < key.as_slice() {
                    entries.push(Link {
                        record: page.record_offset(i)?,
                        page: 0,
                    });
                    i += 1;
                }
                if i < page.count && page.key(i)? == key.as_slice() {
                    i += 1;
                }
            }
            if let Some(value) = value {
                entries.push(self.record(key, value));
            }
        }
        if let Some(page) = old {
            for j in i..page.count {
                entries.push(Link {
                    record: page.record_offset(j)?,
                    page: 0,
                });
            }
        }
        Ok(self.pages(0, &entries))
    }

    fn rewrite(&mut self, page: Page<'_>, mut edits: &[Edit]) -> std::io::Result<Vec<Link>> {
        if page.level == 0 {
            return self.leaf(Some(page), edits);
        }
        let mut children = Vec::with_capacity(page.count);
        for i in 0..page.count {
            let count = if i + 1 == page.count {
                edits.len()
            } else {
                let next_key = page.key(i + 1)?;
                edits.partition_point(|(k, _)| k.as_slice() < next_key)
            };
            if count == 0 {
                children.push(Link {
                    record: page.record_offset(i)?,
                    page: page.child(i)?.pos,
                });
            } else {
                let child = page.child(i)?;
                children.extend(self.rewrite(child, &edits[..count])?);
                edits = &edits[count..];
            }
        }
        Ok(self.pages(page.level, &children))
    }
}
