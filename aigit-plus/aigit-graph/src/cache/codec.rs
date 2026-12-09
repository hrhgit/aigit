//! 整树快照的紧凑二进制编解码与 IEEE CRC-32 校验（纯内存，无磁盘 I/O）。
//!
//! 布局：`AGSNAP01` (8B) | `crc32` (4B LE) | 载荷（`parser_version`、`tree_oid`、字符串表、有序 `FileGraph`）。
//! 解码时严格校验魔数、CRC32、解析器版本、树对象号、边界、UTF-8、枚举范围与精确 EOF。

use crate::git::is_full_oid;
use crate::model::{
    Def, DefKind, FileGraph, FileStatus, Lang, Ref, RefForm, RefKind, UnknownReason,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

pub(crate) const SNAPSHOT_MAGIC: &[u8; 8] = b"AGSNAP01";
pub(crate) const SNAPSHOT_HEADER_LEN: usize = 12; // 8 magic + 4 crc32

pub(crate) fn encode_snapshot(
    tree_oid: &str,
    parser_version: u32,
    files: &BTreeMap<String, Arc<FileGraph>>,
) -> Vec<u8> {
    let mut interns = StringTable::default();
    for fg in files.values() {
        if !fg.is_ok() {
            continue;
        }
        for d in &fg.defs {
            interns.intern(&d.name);
            if let Some(c) = &d.container {
                interns.intern(c);
            }
        }
        for r in &fg.refs {
            interns.intern(&r.name);
            if let Some(q) = &r.qualifier {
                interns.intern(q);
            }
        }
    }

    let mut out = Vec::with_capacity(files.len() * 128 + 64);
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&[0u8; 4]); // CRC32 占位

    out.extend_from_slice(&parser_version.to_le_bytes());
    write_str(&mut out, tree_oid);
    write_varint(&mut out, interns.list.len() as u64);
    for s in &interns.list {
        write_str(&mut out, s);
    }

    write_varint(&mut out, files.len() as u64);
    for fg in files.values() {
        encode_file(&mut out, fg, &interns);
    }

    let crc = crc32(&out[SNAPSHOT_HEADER_LEN..]);
    out[8..12].copy_from_slice(&crc.to_le_bytes());
    out
}

fn encode_file(out: &mut Vec<u8>, fg: &FileGraph, interns: &StringTable<'_>) {
    write_str(out, &fg.path);
    write_blob_oid(out, &fg.blob);
    let lang_bits = match fg.lang {
        None => 0u8,
        Some(Lang::Rust) => 1,
        Some(Lang::Python) => 2,
        Some(Lang::TypeScript) => 3,
        Some(Lang::Tsx) => 4,
    };
    let status_bit = match fg.status {
        FileStatus::Ok => 0u8,
        FileStatus::Unknown => 1u8 << 3,
    };
    let reason_bits = match fg.reason {
        None => 0u8,
        Some(UnknownReason::UnsupportedLanguage) => 1u8 << 4,
        Some(UnknownReason::Binary) => 2u8 << 4,
        Some(UnknownReason::ParseError) => 3u8 << 4,
    };
    out.push(lang_bits | status_bit | reason_bits);

    if fg.status != FileStatus::Ok {
        return;
    }
    write_varint(out, fg.defs.len() as u64);
    for d in &fg.defs {
        let mut flags = def_kind_to_u8(d.kind);
        if d.container.is_some() {
            flags |= 1 << 5;
        }
        out.push(flags);
        write_varint(out, d.line as u64);
        write_varint(out, interns.id(&d.name) as u64);
        write_str(out, &d.signature);
        if let Some(c) = &d.container {
            write_varint(out, interns.id(c) as u64);
        }
    }
    write_varint(out, fg.refs.len() as u64);
    for r in &fg.refs {
        let form_bits = match r.form {
            None => 0u8,
            Some(RefForm::Free) => 1,
            Some(RefForm::Method) => 2,
            Some(RefForm::Member) => 3,
            Some(RefForm::Assoc) => 4,
        };
        let mut flags = ref_kind_to_u8(r.kind) | (form_bits << 2);
        if r.qualifier.is_some() {
            flags |= 1 << 5;
        }
        out.push(flags);
        write_varint(out, interns.id(&r.name) as u64);
        if let Some(q) = &r.qualifier {
            write_varint(out, interns.id(q) as u64);
        }
        write_varint(out, r.lines.len() as u64);
        let mut prev = 0u32;
        for &line in &r.lines {
            let delta = line.saturating_sub(prev);
            write_varint(out, delta as u64);
            prev = line;
        }
    }
}

pub(crate) fn decode_snapshot(
    bytes: &[u8],
    expected_tree_oid: &str,
    expected_parser_version: u32,
) -> Option<BTreeMap<String, Arc<FileGraph>>> {
    if bytes.len() < SNAPSHOT_HEADER_LEN || &bytes[..8] != SNAPSHOT_MAGIC {
        return None;
    }
    let stored_crc = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let payload = &bytes[SNAPSHOT_HEADER_LEN..];
    if crc32(payload) != stored_crc {
        return None;
    }

    let mut cur = Reader::new(payload);
    let ver = cur.read_u32_le()?;
    if ver != expected_parser_version {
        return None;
    }
    let tree_oid = cur.read_str()?;
    if tree_oid != expected_tree_oid {
        return None;
    }

    let table_len = cur.read_usize()?;
    if table_len > cur.remaining() {
        return None;
    }
    let mut table: Vec<&str> = Vec::with_capacity(table_len);
    for _ in 0..table_len {
        table.push(cur.read_str()?);
    }

    let file_count = cur.read_usize()?;
    if file_count > cur.remaining() / 3 {
        return None;
    }
    let mut files = BTreeMap::new();
    for _ in 0..file_count {
        let fg = decode_file(&mut cur, &table)?;
        files.insert(fg.path.clone(), Arc::new(fg));
    }
    if cur.remaining() != 0 {
        return None;
    }
    Some(files)
}

fn decode_file(cur: &mut Reader<'_>, table: &[&str]) -> Option<FileGraph> {
    let path = cur.read_str()?.to_string();
    let blob = read_blob_oid(cur)?;
    let meta = cur.read_u8()?;
    if meta & 0xC0 != 0 {
        return None;
    }
    let lang = match meta & 0x07 {
        0 => None,
        1 => Some(Lang::Rust),
        2 => Some(Lang::Python),
        3 => Some(Lang::TypeScript),
        4 => Some(Lang::Tsx),
        _ => return None,
    };
    let status = if meta & (1 << 3) == 0 {
        FileStatus::Ok
    } else {
        FileStatus::Unknown
    };
    let reason = match (meta >> 4) & 0x03 {
        0 => None,
        1 => Some(UnknownReason::UnsupportedLanguage),
        2 => Some(UnknownReason::Binary),
        3 => Some(UnknownReason::ParseError),
        _ => return None,
    };

    if status == FileStatus::Unknown {
        reason?;
        return Some(FileGraph {
            path,
            blob,
            lang,
            status,
            reason,
            defs: Vec::new(),
            refs: Vec::new(),
        });
    }
    if lang.is_none() || reason.is_some() {
        return None;
    }

    let defs = decode_defs(cur, table)?;
    let refs = decode_refs(cur, table)?;
    Some(FileGraph {
        path,
        blob,
        lang,
        status,
        reason,
        defs,
        refs,
    })
}

fn decode_defs(cur: &mut Reader<'_>, table: &[&str]) -> Option<Vec<Def>> {
    let def_count = cur.read_usize()?;
    if def_count > cur.remaining() / 4 {
        return None;
    }
    let mut defs = Vec::with_capacity(def_count);
    for _ in 0..def_count {
        let flags = cur.read_u8()?;
        if flags & 0xC0 != 0 {
            return None;
        }
        let kind = u8_to_def_kind(flags & 0x1F)?;
        let has_container = flags & (1 << 5) != 0;
        let line = cur.read_u32_varint()?;
        let name = table.get(cur.read_usize()?)?.to_string();
        let signature = cur.read_str()?.to_string();
        let container = if has_container {
            Some(table.get(cur.read_usize()?)?.to_string())
        } else {
            None
        };
        defs.push(Def {
            name,
            kind,
            line,
            signature,
            container,
        });
    }
    Some(defs)
}

fn decode_refs(cur: &mut Reader<'_>, table: &[&str]) -> Option<Vec<Ref>> {
    let ref_count = cur.read_usize()?;
    if ref_count > cur.remaining() / 3 {
        return None;
    }
    let mut refs = Vec::with_capacity(ref_count);
    for _ in 0..ref_count {
        let flags = cur.read_u8()?;
        if flags & 0xC0 != 0 {
            return None;
        }
        let kind = u8_to_ref_kind(flags & 0x03)?;
        let form = match (flags >> 2) & 0x07 {
            0 => None,
            1 => Some(RefForm::Free),
            2 => Some(RefForm::Method),
            3 => Some(RefForm::Member),
            4 => Some(RefForm::Assoc),
            _ => return None,
        };
        let has_qualifier = flags & (1 << 5) != 0;
        let name = table.get(cur.read_usize()?)?.to_string();
        let qualifier = if has_qualifier {
            Some(table.get(cur.read_usize()?)?.to_string())
        } else {
            None
        };
        let line_count = cur.read_usize()?;
        if line_count > cur.remaining() {
            return None;
        }
        let mut lines = Vec::with_capacity(line_count);
        let mut prev = 0u32;
        for _ in 0..line_count {
            let delta = cur.read_u32_varint()?;
            prev = prev.checked_add(delta)?;
            lines.push(prev);
        }
        refs.push(Ref {
            name,
            kind,
            lines,
            form,
            qualifier,
        });
    }
    Some(refs)
}

#[derive(Default)]
struct StringTable<'a> {
    map: HashMap<&'a str, u32>,
    list: Vec<&'a str>,
}

impl<'a> StringTable<'a> {
    fn intern(&mut self, s: &'a str) {
        if !self.map.contains_key(s) {
            let id = self.list.len() as u32;
            self.list.push(s);
            self.map.insert(s, id);
        }
    }

    fn id(&self, s: &str) -> u32 {
        self.map[s]
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_slice(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_u32_le(&mut self) -> Option<u32> {
        let s = self.read_slice(4)?;
        Some(u32::from_le_bytes(s.try_into().ok()?))
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut val = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let b = self.read_u8()?;
            val |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(val);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        None
    }

    fn read_u32_varint(&mut self) -> Option<u32> {
        u32::try_from(self.read_varint()?).ok()
    }

    fn read_usize(&mut self) -> Option<usize> {
        usize::try_from(self.read_varint()?).ok()
    }

    fn read_str(&mut self) -> Option<&'a str> {
        let len = self.read_usize()?;
        let raw = self.read_slice(len)?;
        std::str::from_utf8(raw).ok()
    }
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// 压缩存储 git blob OID：40 位 SHA-1 存 20 字节（tag=1），64 位 SHA-256 存 32 字节（tag=2），其余存原文（tag=0）。
fn write_blob_oid(out: &mut Vec<u8>, oid: &str) {
    if is_full_oid(oid) && oid.len() == 40 {
        out.push(1);
        push_hex_bytes(out, oid);
    } else if is_full_oid(oid) && oid.len() == 64 {
        out.push(2);
        push_hex_bytes(out, oid);
    } else {
        out.push(0);
        write_str(out, oid);
    }
}

fn push_hex_bytes(out: &mut Vec<u8>, hex: &str) {
    for &[hi, lo] in hex.as_bytes().as_chunks::<2>().0 {
        out.push((hex_nibble(hi) << 4) | hex_nibble(lo));
    }
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        _ => 0,
    }
}

fn read_blob_oid(cur: &mut Reader<'_>) -> Option<String> {
    match cur.read_u8()? {
        1 => Some(bytes_to_hex(cur.read_slice(20)?)),
        2 => Some(bytes_to_hex(cur.read_slice(32)?)),
        0 => Some(cur.read_str()?.to_string()),
        _ => None,
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn def_kind_to_u8(k: DefKind) -> u8 {
    match k {
        DefKind::Fn => 0,
        DefKind::Method => 1,
        DefKind::Struct => 2,
        DefKind::Enum => 3,
        DefKind::Union => 4,
        DefKind::Trait => 5,
        DefKind::Class => 6,
        DefKind::Interface => 7,
        DefKind::Type => 8,
        DefKind::Const => 9,
        DefKind::Static => 10,
        DefKind::Var => 11,
        DefKind::Mod => 12,
        DefKind::Macro => 13,
        DefKind::Variant => 14,
    }
}

fn u8_to_def_kind(v: u8) -> Option<DefKind> {
    Some(match v {
        0 => DefKind::Fn,
        1 => DefKind::Method,
        2 => DefKind::Struct,
        3 => DefKind::Enum,
        4 => DefKind::Union,
        5 => DefKind::Trait,
        6 => DefKind::Class,
        7 => DefKind::Interface,
        8 => DefKind::Type,
        9 => DefKind::Const,
        10 => DefKind::Static,
        11 => DefKind::Var,
        12 => DefKind::Mod,
        13 => DefKind::Macro,
        14 => DefKind::Variant,
        _ => return None,
    })
}

fn ref_kind_to_u8(k: RefKind) -> u8 {
    match k {
        RefKind::Call => 0,
        RefKind::Type => 1,
        RefKind::Import => 2,
        RefKind::Value => 3,
    }
}

fn u8_to_ref_kind(v: u8) -> Option<RefKind> {
    Some(match v {
        0 => RefKind::Call,
        1 => RefKind::Type,
        2 => RefKind::Import,
        3 => RefKind::Value,
        _ => return None,
    })
}

/// Slice-by-4 IEEE 802.3 CRC-32（纯 Rust、零外部依赖）。
const CRC_TABLES: [[u32; 256]; 4] = {
    let mut tables = [[0u32; 256]; 4];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut t = 1;
    while t < 4 {
        let mut i = 0;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xFF) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
};

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let (chunks, remainder) = data.as_chunks::<4>();
    for &c in chunks {
        let w = u32::from_le_bytes(c) ^ crc;
        crc = CRC_TABLES[3][(w & 0xFF) as usize]
            ^ CRC_TABLES[2][((w >> 8) & 0xFF) as usize]
            ^ CRC_TABLES[1][((w >> 16) & 0xFF) as usize]
            ^ CRC_TABLES[0][(w >> 24) as usize];
    }
    for &b in remainder {
        crc = CRC_TABLES[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}
