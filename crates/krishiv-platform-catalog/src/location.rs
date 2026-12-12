// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Storage locations and the location rules: the one normaliser, "lies under", and the refusal of a client's
//! location in managed storage.
//!
//! A location is compared as the literal key: nothing is percent-decoded, so `%2F` is three characters and not a
//! separator. Only the schemes of `storage.md` are read, `s3` and `file`, and only the scheme is rewritten (`s3a`
//! and `s3n` are `s3`). Any other scheme (`https` too) and any userinfo is refused: a reader would take it for a
//! bucket that the comparison of the text takes for another one.

use std::collections::BTreeMap;

/// The table properties that name a folder the engine or another Iceberg writer writes under.
pub const PATH_PROPERTIES: [&str; 4] = [
    "write.data.path",
    "write.metadata.path",
    "write.object-storage.path",
    "write.folder-storage.path",
];

/// The table property that hands the choice of every file's place to a class of the writer's, which no check of a
/// path can read: a managed table takes none.
const LOCATION_PROVIDER: &str = "write.location-provider.impl";

/// Why a location is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocationError {
    /// The text is not a location in its normal form.
    #[error("not a storage location: {why}")]
    Invalid {
        /// What is wrong with it. The text itself is not repeated.
        why: &'static str,
    },
    /// A client's location or path property that managed storage does not allow: answered with
    /// `KRISHIV_MANAGED_LOCATION_NOT_ALLOWED`.
    #[error("`{field}` is not allowed: managed storage sets where its data lives")]
    ManagedNotAllowed {
        /// The refused field: `location`, a path property's name, `write.location-provider.impl`, or `url` of an
        /// external location.
        field: &'static str,
    },
}

impl LocationError {
    /// The platform error class of the refusal, where it has one of its own.
    #[must_use]
    pub fn error_class(&self) -> Option<&'static str> {
        match self {
            Self::ManagedNotAllowed { .. } => Some("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED"),
            Self::Invalid { .. } => None,
        }
    }
}

/// A storage URL in its normal form: `<scheme>://<authority>/<segments>`, without a final `/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Location(String);

impl Location {
    /// Reads and normalises `url`. A final `/` is dropped; `s3a` and `s3n` become `s3`.
    ///
    /// # Errors
    ///
    /// [`LocationError::Invalid`] for a text with a control character, a `?` or a `#`, without `://`, with a scheme other
    /// than `s3`, `s3a`, `s3n` and `file` (upper case is read as lower case), with a bucket holding anything outside
    /// `a-z0-9._-` (so no userinfo and no port; empty only for `file`, which allows no other) or starting or ending
    /// with `.` or `-`, or with a `.`, `..` or empty path segment.
    pub fn parse(url: &str) -> Result<Self, LocationError> {
        let invalid = |why| LocationError::Invalid { why };
        if url.chars().any(char::is_control) {
            return Err(invalid("it holds a control character"));
        }
        let (scheme, rest) = url.split_once("://").ok_or(invalid("it has no `://`"))?;
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "s3" | "s3a" | "s3n" => "s3",
            "file" => "file",
            _ => return Err(invalid("its scheme is not `s3` or `file`")),
        };
        // Iceberg's `S3URI` ends the key at either, so the checked text would not be the key that is read.
        if rest.contains(['?', '#']) {
            return Err(invalid("it holds a `?` or a `#`"));
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !authority
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        {
            return Err(invalid("its bucket holds a character outside `a-z0-9._-`"));
        }
        if authority.starts_with(['.', '-']) || authority.ends_with(['.', '-']) {
            return Err(invalid("its bucket starts or ends with `.` or `-`"));
        }
        if (scheme == "file") != authority.is_empty() {
            return Err(invalid(
                "only `file` has an empty bucket, and it has no other",
            ));
        }
        let trimmed = path.strip_suffix('/').unwrap_or(path);
        // `path`, not `trimmed`: the path `/` of `s3://lake//` is one empty segment.
        if !path.is_empty() && trimmed.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return Err(invalid("its path has a `.`, `..` or empty segment"));
        }
        let path = trimmed;
        let mut normal = format!("{scheme}://{authority}");
        if !path.is_empty() {
            normal.push('/');
            normal.push_str(path);
        }
        Ok(Self(normal))
    }

    /// This folder with `segment` below it. The segment is the caller's own text (a fixed folder name or an id),
    /// never a client's: it is not checked.
    pub(crate) fn child(&self, segment: impl std::fmt::Display) -> Self {
        Self(format!("{}/{segment}", self.0))
    }

    /// The normal form, without a final `/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `other` lies under this location: strictly below it, compared with a final `/`.
    #[must_use]
    pub fn contains(&self, other: &Self) -> bool {
        other
            .0
            .strip_prefix(&self.0)
            .is_some_and(|rest| rest.starts_with('/'))
    }

    /// Whether `other` is this folder or lies under it.
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        self == other || self.contains(other)
    }

    /// Whether one of the two covers the other, so that they share keys.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.covers(other) || other.covers(self)
    }
}

/// The check of a create or alter of a managed object whose folder the catalog set to `folder`: a `location` the
/// client names must be that folder, every path property of [`PATH_PROPERTIES`] must lie under it, and
/// `write.location-provider.impl` is not set at all.
///
/// # Errors
///
/// [`LocationError::ManagedNotAllowed`], naming the field, also for a value that is not a location.
pub fn check_managed(
    folder: &Location,
    location: Option<&str>,
    properties: &BTreeMap<String, String>,
) -> Result<(), LocationError> {
    if location.is_some_and(|l| Location::parse(l).as_ref() != Ok(folder)) {
        return Err(LocationError::ManagedNotAllowed { field: "location" });
    }
    if properties.contains_key(LOCATION_PROVIDER) {
        return Err(LocationError::ManagedNotAllowed {
            field: LOCATION_PROVIDER,
        });
    }
    for field in PATH_PROPERTIES {
        let inside = |v: &String| Location::parse(v).is_ok_and(|l| folder.contains(&l));
        if properties.get(field).is_some_and(|v| !inside(v)) {
            return Err(LocationError::ManagedNotAllowed { field });
        }
    }
    Ok(())
}

/// The check of an external location's `url` against the root of managed storage (MS2 lock 1): managed storage is
/// never an external location, so a URL under the root, the root itself and a URL that holds the root are refused.
///
/// # Errors
///
/// [`LocationError::Invalid`] for a `url` that is not a location; [`LocationError::ManagedNotAllowed`] for one that
/// shares keys with `root`.
pub fn check_external(root: &Location, url: &str) -> Result<Location, LocationError> {
    let location = Location::parse(url)?;
    if root.overlaps(&location) {
        return Err(LocationError::ManagedNotAllowed { field: "url" });
    }
    Ok(location)
}
