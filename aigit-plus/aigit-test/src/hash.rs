//! Length-prefixed fields for test result keys.

pub use aigit_plugin_kit::hash::sha256_hex;

/// Append `field` to `buf` length-prefixed, so that fields cannot run into
/// one another (`"ab","c"` and `"a","bc"` hash apart).
pub fn push_field(buf: &mut Vec<u8>, field: &str) {
    buf.extend_from_slice(&(field.len() as u64).to_be_bytes());
    buf.extend_from_slice(field.as_bytes());
}
