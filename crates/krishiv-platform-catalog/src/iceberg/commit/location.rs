// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Step 5 of the commit path (T2, S1): every path a commit brings must **lie under** the table's location. Both
//! sides are normalised the same way: the scheme is compared case-insensitively with `s3a` and `s3n` read as `s3`;
//! the authority (bucket) must be present except for `file`; a path with an empty, `.` or `..` segment is refused;
//! the location is compared with a final `/`. The comparison is on the **literal key and never percent-decodes**:
//! `%2F` is three characters of a key, so `name=a%2Fb/` passes and `%2E%2E` is not `..`. A `?` or `#` is refused:
//! Iceberg's `S3URI` ends the key there, so the checked string would not be the key that is read.
//!
//! Hadoop writes a local path with one slash, `file:/x`, and Spark commits its files so. It names the file
//! `file:///x` and is read as that ([`file_url`]), for `file` only: no other scheme has an address without `//`.

use std::borrow::Cow;

/// A path a commit brought that does not lie under its table's location (`KRISHIV_COMMIT_PATH_OUTSIDE_TABLE`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the path `{path}` is outside the table's location")]
pub struct PathOutsideTable {
    /// The path as the commit wrote it.
    pub path: String,
}

/// A `file` path with one slash or a scheme in upper case as `file:///x`, the one spelling the table's files are
/// read by and compared in; every other text unchanged. `file://host/x` names a host and stays as it is.
pub(crate) fn file_url(path: &str) -> Cow<'_, str> {
    match path.split_once(':') {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("file")
                && rest.starts_with('/')
                && (!rest.starts_with("//") || rest.starts_with("///")) =>
        {
            let path = rest.strip_prefix("//").unwrap_or(rest);
            Cow::Owned(format!("file://{path}"))
        }
        _ => Cow::Borrowed(path),
    }
}

/// A normalised storage address: scheme, authority and the segments after it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Address {
    scheme: String,
    authority: String,
    segments: Vec<String>,
}

impl Address {
    /// Normalises `raw`, or `None` when it is no address this check accepts. `trailing_slash` allows one final
    /// `/` (a location may carry it; a file path may not).
    fn parse(raw: &str, trailing_slash: bool) -> Option<Self> {
        let raw = file_url(raw);
        let (scheme, rest) = raw.split_once("://")?;
        if rest.contains(['?', '#']) {
            return None;
        }
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
        {
            return None;
        }
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "s3a" | "s3n" => "s3".to_owned(),
            other => other.to_owned(),
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        if authority.is_empty() && scheme != "file" {
            return None;
        }
        let path = if trailing_slash {
            path.strip_suffix('/').unwrap_or(path)
        } else {
            path
        };
        let segments: Vec<String> = if path.is_empty() {
            Vec::new()
        } else {
            path.split('/').map(str::to_owned).collect()
        };
        if segments
            .iter()
            .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return None;
        }
        Some(Self {
            scheme,
            authority: authority.to_owned(),
            segments,
        })
    }
}

/// A table's location, normalised once per commit; [`TableLocation::check`] is step 5's test of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableLocation(Address);

impl TableLocation {
    /// Normalises the table's stored location, or `None` when the stored value is no address this check
    /// accepts (a store defect: the caller answers `500`, never lets the commit through).
    #[must_use]
    pub fn parse(location: &str) -> Option<Self> {
        Address::parse(location, true).map(Self)
    }

    /// `Ok` when `path` lies strictly under the location (a file in it, never the location itself).
    ///
    /// # Errors
    /// [`PathOutsideTable`] when it does not, or when `path` is no address this check accepts.
    pub fn check(&self, path: &str) -> Result<(), PathOutsideTable> {
        let outside = || PathOutsideTable {
            path: path.to_owned(),
        };
        let a = Address::parse(path, false).ok_or_else(outside)?;
        let loc = &self.0;
        if a.scheme != loc.scheme
            || a.authority != loc.authority
            || a.segments.len() <= loc.segments.len()
            || a.segments[..loc.segments.len()] != loc.segments[..]
        {
            return Err(outside());
        }
        Ok(())
    }

    /// `Ok` when `location` (the new metadata's own `location`) is this location: the normalised forms are equal.
    ///
    /// # Errors
    /// [`PathOutsideTable`] when it is another address or none this check accepts.
    pub fn check_location(&self, location: &str) -> Result<(), PathOutsideTable> {
        match Address::parse(location, true) {
            Some(a) if a == self.0 => Ok(()),
            _ => Err(PathOutsideTable {
                path: location.to_owned(),
            }),
        }
    }

    /// [`TableLocation::check`] over every path, the first outside one refused.
    ///
    /// # Errors
    /// The first [`PathOutsideTable`].
    pub fn check_all<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), PathOutsideTable> {
        paths.into_iter().try_for_each(|p| self.check(p))
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests: a failed expect is the test failing"
    )]

    use super::*;

    fn loc(s: &str) -> TableLocation {
        TableLocation::parse(s).expect("location")
    }

    #[test]
    fn a_file_under_the_location_passes_with_or_without_its_final_slash() {
        for l in ["s3://lake/o/w/t/42", "s3://lake/o/w/t/42/"] {
            let l = loc(l);
            assert_eq!(l.check("s3://lake/o/w/t/42/data/a.parquet"), Ok(()));
            assert_eq!(l.check("s3://lake/o/w/t/42/metadata/snap-1.avro"), Ok(()));
        }
    }

    #[test]
    fn a_sibling_with_the_location_as_a_string_prefix_is_outside() {
        let l = loc("s3://lake/o/w/t/42");
        assert!(l.check("s3://lake/o/w/t/420/data/a.parquet").is_err());
        assert!(l.check("s3://lake/o/w/t/42x").is_err());
    }

    #[test]
    fn the_location_itself_is_not_a_file_under_it() {
        let l = loc("s3://lake/t/42/");
        assert!(l.check("s3://lake/t/42").is_err());
        assert!(l.check("s3://lake/t/42/").is_err());
    }

    #[test]
    fn the_metadatas_own_location_must_be_the_same_address() {
        let l = loc("s3://lake/t/42");
        for same in ["s3://lake/t/42", "s3://lake/t/42/", "s3a://lake/t/42"] {
            assert_eq!(l.check_location(same), Ok(()));
        }
        for other in [
            "s3://lake/t",
            "s3://lake/t/42/d",
            "s3://lake/t/420",
            "s3://o/t/42",
            "t/42",
        ] {
            assert!(l.check_location(other).is_err(), "{other}");
        }
    }

    #[test]
    fn a_query_or_fragment_is_refused() {
        let l = loc("s3://lake/t/42");
        for path in [
            "s3://lake/t/42/?x",
            "s3://lake/t/42/a#b",
            "s3://lake/t/42/d/a.parquet?v=1",
        ] {
            assert!(l.check(path).is_err(), "{path}");
        }
        assert!(TableLocation::parse("s3://lake/t/42?x").is_none());
    }

    #[test]
    fn s3a_and_s3n_read_as_s3_and_the_scheme_ignores_case() {
        let l = loc("s3://lake/t/42");
        assert_eq!(l.check("s3a://lake/t/42/d/a.parquet"), Ok(()));
        assert_eq!(l.check("s3n://lake/t/42/d/a.parquet"), Ok(()));
        assert_eq!(l.check("S3://lake/t/42/d/a.parquet"), Ok(()));
        assert_eq!(loc("s3a://lake/t/42").check("s3://lake/t/42/a"), Ok(()));
    }

    #[test]
    fn another_scheme_or_bucket_is_outside() {
        let l = loc("s3://lake/t/42");
        assert!(l.check("gs://lake/t/42/a.parquet").is_err());
        assert!(l.check("s3://other/t/42/a.parquet").is_err());
        assert!(l.check("s3://LAKE/t/42/a.parquet").is_err());
    }

    #[test]
    fn dot_dot_and_empty_segments_are_refused_even_when_they_would_land_inside() {
        let l = loc("s3://lake/t/42");
        assert!(l.check("s3://lake/t/42/../42/a.parquet").is_err());
        assert!(l.check("s3://lake/t/42/./a.parquet").is_err());
        assert!(l.check("s3://lake/t/42//a.parquet").is_err());
        assert!(l.check("s3://lake/t/42/d/").is_err());
        assert!(l.check("s3://lake/t/42/d/..").is_err());
    }

    #[test]
    fn percent_escapes_are_literal_key_characters_never_decoded() {
        let l = loc("s3://lake/t/42");
        assert_eq!(l.check("s3://lake/t/42/data/name=a%2Fb/f.parquet"), Ok(()));
        assert_eq!(l.check("s3://lake/t/42/%2E%2E/f.parquet"), Ok(()));
        assert!(l.check("s3://lake/t/42%2Fx/f.parquet").is_err());
        assert!(l.check("s3://lake/t%2F42/f.parquet").is_err());
    }

    #[test]
    fn a_path_without_a_scheme_or_bucket_is_outside() {
        let l = loc("s3://lake/t/42");
        assert!(l.check("/lake/t/42/a.parquet").is_err());
        assert!(l.check("lake/t/42/a.parquet").is_err());
        assert!(l.check("s3:///t/42/a.parquet").is_err());
        assert!(l.check("://lake/t/42/a").is_err());
        assert!(l.check("").is_err());
    }

    #[test]
    fn file_locations_have_no_authority() {
        let l = loc("file:///srv/lake/t/42/");
        assert_eq!(l.check("file:///srv/lake/t/42/data/a.parquet"), Ok(()));
        assert!(l.check("file:///srv/lake/t/4/a.parquet").is_err());
        assert!(l.check("file://host/srv/lake/t/42/a.parquet").is_err());
    }

    #[test]
    fn hadoops_file_path_with_one_slash_is_the_same_address() {
        for l in [loc("file:///srv/lake/t/42"), loc("file:/srv/lake/t/42/")] {
            for inside in [
                "file:/srv/lake/t/42/data/a.parquet",
                "FILE:/srv/lake/t/42/data/a.parquet",
                "file:///srv/lake/t/42/data/a.parquet",
            ] {
                assert_eq!(l.check(inside), Ok(()), "{inside}");
            }
            assert_eq!(l.check_location("file:/srv/lake/t/42"), Ok(()));
            for outside in [
                "file:/srv/lake/t/42",
                "file:/srv/lake/t/4/a.parquet",
                "file:/srv/lake/t/421/a.parquet",
                "file:/srv/lake/t/42/../43/a.parquet",
                "file:/srv/lake/t/42//a.parquet",
                "file:/srv/lake/t/42/a?b",
                "file://srv/lake/t/42/a.parquet",
                "file:////srv/lake/t/42/a.parquet",
                "file:srv/lake/t/42/a.parquet",
                "s3:/srv/lake/t/42/a.parquet",
                "x:file:/srv/lake/t/42/a.parquet",
            ] {
                assert!(l.check(outside).is_err(), "{outside}");
            }
        }
        // Only `file` is written so: a bucket needs its two slashes.
        assert!(loc("s3://lake/t").check("s3:/lake/t/a").is_err());
    }

    #[test]
    fn only_a_file_path_is_respelled() {
        assert_eq!(file_url("file:/a/b"), "file:///a/b");
        assert_eq!(file_url("FILE:///a/b"), "file:///a/b");
        for same in [
            "file:///a",
            "file://h/a",
            "file:a",
            "s3:/a",
            "s3://b/file:/a",
            "/a",
            "",
        ] {
            assert_eq!(file_url(same), same);
        }
    }

    #[test]
    fn a_stored_location_this_check_cannot_read_is_none() {
        assert!(TableLocation::parse("s3://lake/t/../42").is_none());
        assert!(TableLocation::parse("/srv/t").is_none());
        assert!(TableLocation::parse("s3://").is_none());
        assert!(TableLocation::parse("s3://lake/t//42").is_none());
    }

    #[test]
    fn check_all_names_the_first_outside_path() {
        let l = loc("s3://lake/t/42");
        assert_eq!(
            l.check_all(["s3://lake/t/42/a", "s3://lake/x", "s3://lake/y"]),
            Err(PathOutsideTable {
                path: "s3://lake/x".to_owned()
            })
        );
        assert_eq!(l.check_all(["s3://lake/t/42/a"]), Ok(()));
    }
}
