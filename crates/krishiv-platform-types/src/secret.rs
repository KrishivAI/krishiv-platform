// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! [`Secret`]: a password, a one-use code, a one-time-code seed or a token in a request or an answer. On the wire it
//! is a plain JSON string; in Rust it has no `Display` and its `Debug` prints `<redacted>`, so a `?body` in a log
//! line or an error that formats a request never writes the value.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A secret string. Read it with [`Secret::expose`], at the one place that hashes, checks or hands it out.
///
/// It has no `PartialEq`: `==` on two strings stops at the first differing byte, so `body.code == stored` would
/// compare in variable time. A secret is checked by its hash (argon2 for a password, a constant-time comparison
/// of digests for a token or code), never by comparing the value.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wraps a value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value. Never log what this returns, and never compare it with `==`: hash it and compare the hashes in
    /// constant time.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl utoipa::PartialSchema for Secret {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Password)))
            .build()
            .into()
    }
}

impl utoipa::ToSchema for Secret {}

#[cfg(test)]
mod tests {
    use super::Secret;

    #[test]
    fn debug_never_shows_the_value_and_the_wire_is_a_plain_string() -> Result<(), serde_json::Error>
    {
        let secret = Secret::new("hunter2-setup-code");
        let shown = format!("{secret:?} {:?}", Some(vec![secret.clone()]));
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("<redacted>"));
        assert_eq!(serde_json::to_string(&secret)?, "\"hunter2-setup-code\"");
        let back: Secret = serde_json::from_str("\"hunter2-setup-code\"")?;
        assert_eq!(back.expose(), "hunter2-setup-code");
        Ok(())
    }
}
