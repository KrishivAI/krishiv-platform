// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The support id: the request's W3C trace id, made by `platformd` for every request whether or not tracing
//! exports, and never taken from a caller at a public root. It is the `support_id` of the error object and the
//! `X-Request-Id` header of every answer.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};

/// A request's support id: 16 bytes, not all zero, written as 32 lower-case hex digits (W3C Trace Context).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SupportId([u8; 16]);

/// Why a string or bytes are not a support id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SupportIdError {
    /// Not 32 lower-case hex digits.
    #[error("a support id is 32 lower-case hex digits")]
    Malformed,
    /// All zero, which W3C Trace Context makes invalid.
    #[error("a support id is not all zero")]
    Zero,
}

impl SupportId {
    /// Wraps 16 bytes (from the request's trace id); refuses all zero.
    ///
    /// # Errors
    /// [`SupportIdError::Zero`] when every byte is zero.
    pub fn from_bytes(bytes: [u8; 16]) -> Result<Self, SupportIdError> {
        if bytes == [0; 16] {
            Err(SupportIdError::Zero)
        } else {
            Ok(Self(bytes))
        }
    }

    /// The 16 bytes, as a trace exporter takes them.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl fmt::Display for SupportId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for SupportId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The value of one lower-case hex digit.
fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

impl FromStr for SupportId {
    type Err = SupportIdError;

    fn from_str(text: &str) -> Result<Self, SupportIdError> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return Err(SupportIdError::Malformed);
        }
        let mut bytes = [0u8; 16];
        for (byte, pair) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
            let (Some(high), Some(low)) = (hex_value(pair[0]), hex_value(pair[1])) else {
                return Err(SupportIdError::Malformed);
            };
            *byte = (high << 4) | low;
        }
        Self::from_bytes(bytes)
    }
}

impl Serialize for SupportId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl utoipa::PartialSchema for SupportId {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, Type};
        ObjectBuilder::new()
            .schema_type(Type::String)
            .description(Some(
                "The request's support id: its W3C trace id, also in the `X-Request-Id` header.",
            ))
            .pattern(Some("^[0-9a-f]{32}$"))
            .build()
            .into()
    }
}

impl utoipa::ToSchema for SupportId {}

impl<'de> Deserialize<'de> for SupportId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SupportIdVisitor;

        impl Visitor<'_> for SupportIdVisitor {
            type Value = SupportId;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("32 lower-case hex digits, not all zero")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<SupportId, E> {
                text.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(SupportIdVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let text = "4bf92f3577b34da6a3ce929d0e0e4736";
        let id: Result<SupportId, _> = text.parse();
        assert_eq!(id.map(|id| id.to_string()), Ok(text.to_owned()));
    }

    #[test]
    fn refusals() {
        assert_eq!(
            "0".repeat(32).parse::<SupportId>(),
            Err(SupportIdError::Zero)
        );
        assert_eq!(
            "4BF92F3577B34DA6A3CE929D0E0E4736".parse::<SupportId>(),
            Err(SupportIdError::Malformed)
        );
        assert_eq!(
            "4bf92f3577b34da6a3ce929d0e0e473".parse::<SupportId>(),
            Err(SupportIdError::Malformed)
        );
        assert_eq!(
            "4bf92f3577b34da6a3ce929d0e0e473g".parse::<SupportId>(),
            Err(SupportIdError::Malformed)
        );
        assert_eq!(SupportId::from_bytes([0; 16]), Err(SupportIdError::Zero));
    }

    #[test]
    fn serde_uses_the_hex_form() {
        let id = SupportId::from_bytes([0xab; 16]).ok();
        let json = id.map(|id| serde_json::to_string(&id).unwrap_or_default());
        assert_eq!(
            json.as_deref(),
            Some("\"abababababababababababababababab\"")
        );
        assert!(serde_json::from_str::<SupportId>("\"00000000000000000000000000000000\"").is_err());
    }
}
