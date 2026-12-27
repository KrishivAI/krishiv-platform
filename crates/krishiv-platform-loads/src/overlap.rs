// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How far an `append` load reads back behind the last position.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// A distance behind the last position: `10m` for a time cursor, `500` for a number cursor. Never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlap {
    /// Seconds, for a cursor that is a time.
    Seconds(u32),
    /// A count, for a cursor that is a number.
    Count(u32),
}

impl Overlap {
    /// Reads `90s`, `10m`, `2h`, `1d` or a plain count.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim_end_matches(|c: char| c.is_ascii_lowercase());
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number: u32 = digits.parse().ok().filter(|n| *n > 0)?;
        let unit = match text.get(digits.len()..)? {
            "" => return Some(Self::Count(number)),
            "s" => 1,
            "m" => 60,
            "h" => 3_600,
            "d" => 86_400,
            _ => return None,
        };
        number.checked_mul(unit).map(Self::Seconds)
    }
}

impl Serialize for Overlap {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Seconds(seconds) => serializer.collect_str(&format_args!("{seconds}s")),
            Self::Count(count) => serializer.serialize_u32(*count),
        }
    }
}

impl<'de> Deserialize<'de> for Overlap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Count(u32),
            Text(String),
        }
        let read = match Written::deserialize(deserializer) {
            Ok(Written::Count(count)) => (count > 0).then_some(Self::Count(count)),
            Ok(Written::Text(text)) => Self::parse(&text),
            Err(_) => None,
        };
        read.ok_or_else(|| {
            de::Error::custom(
                "an overlap is a time such as `10m` (s, m, h or d) or a count, above zero",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_counts_are_read() {
        for (text, overlap) in [
            ("90s", Some(Overlap::Seconds(90))),
            ("10m", Some(Overlap::Seconds(600))),
            ("2h", Some(Overlap::Seconds(7_200))),
            ("1d", Some(Overlap::Seconds(86_400))),
            ("500", Some(Overlap::Count(500))),
            ("", None),
            ("m", None),
            ("0m", None),
            ("-5", None),
            ("+5", None),
            ("10 m", None),
            ("10min", None),
            ("1.5h", None),
            ("99999d", None),
        ] {
            assert_eq!(Overlap::parse(text), overlap, "{text:?}");
        }
    }

    #[test]
    fn json_keeps_the_kind() -> Result<(), serde_json::Error> {
        for overlap in [Overlap::Seconds(600), Overlap::Count(500)] {
            let text = serde_json::to_string(&overlap)?;
            assert_eq!(serde_json::from_str::<Overlap>(&text)?, overlap);
        }
        for refused in ["0", "-1", "1.5", "true", "\"soon\""] {
            assert!(
                serde_json::from_str::<Overlap>(refused).is_err(),
                "{refused}"
            );
        }
        Ok(())
    }
}
