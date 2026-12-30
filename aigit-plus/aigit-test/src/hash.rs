//! Length-prefixed fields for test result keys.

pub use aigit_plugin_kit::hash::sha256_hex;

/// Append `field` to `buf` length-prefixed, so that fields cannot run into
/// one another (`"ab","c"` and `"a","bc"` hash apart).
pub fn push_field(buf: &mut Vec<u8>, field: &str) {
    push_bytes(buf, field.as_bytes());
}

pub(crate) fn push_bytes(buf: &mut Vec<u8>, field: &[u8]) {
    buf.extend_from_slice(&(field.len() as u64).to_be_bytes());
    buf.extend_from_slice(field);
}
