//! Shared JSON object parsing with explicit format-version checks.
use serde_json::{Map, Value};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionedJsonError {
    InvalidJson(String),
    ExpectedObject,
    MissingVersion(String),
    UnsupportedVersion { field: String, found: u64 },
    InvalidVersion(String),
}

impl fmt::Display for VersionedJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(error) => write!(f, "invalid JSON: {error}"),
            Self::ExpectedObject => f.write_str("expected a JSON object"),
            Self::MissingVersion(field) => write!(f, "missing version field {field}"),
            Self::UnsupportedVersion { field, found } => {
                write!(f, "unsupported {field} version {found}")
            }
            Self::InvalidVersion(field) => write!(f, "invalid version field {field}"),
        }
    }
}

impl std::error::Error for VersionedJsonError {}

/// A parsed object that retains every field, including fields the caller does not know.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionedJson {
    version: u64,
    fields: Map<String, Value>,
}

impl VersionedJson {
    /// Parse an object and accept only versions explicitly listed by the caller.
    pub fn parse(
        bytes: &[u8],
        version_field: &str,
        supported_versions: &[u64],
    ) -> Result<Self, VersionedJsonError> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| VersionedJsonError::InvalidJson(error.to_string()))?;
        let Value::Object(fields) = value else {
            return Err(VersionedJsonError::ExpectedObject);
        };
        let version = fields
            .get(version_field)
            .ok_or_else(|| VersionedJsonError::MissingVersion(version_field.to_owned()))?
            .as_u64()
            .ok_or_else(|| VersionedJsonError::InvalidVersion(version_field.to_owned()))?;
        if !supported_versions.contains(&version) {
            return Err(VersionedJsonError::UnsupportedVersion {
                field: version_field.to_owned(),
                found: version,
            });
        }
        Ok(Self { version, fields })
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn fields(&self) -> &Map<String, Value> {
        &self.fields
    }

    pub fn into_value(self) -> Value {
        Value::Object(self.fields)
    }
}

#[cfg(test)]
mod tests {
    use super::{VersionedJson, VersionedJsonError};

    #[test]
    fn checks_declared_versions_and_keeps_unrecognized_fields() {
        let parsed = VersionedJson::parse(
            br#"{"format":1,"future":{"nested":[1,true]}}"#,
            "format",
            &[1, 2],
        )
        .unwrap();
        assert_eq!(parsed.version(), 1);
        assert_eq!(parsed.fields()["future"]["nested"][1], true);
        assert!(matches!(
            VersionedJson::parse(br#"{"format":3}"#, "format", &[1, 2]),
            Err(VersionedJsonError::UnsupportedVersion { found: 3, .. })
        ));
    }
}
