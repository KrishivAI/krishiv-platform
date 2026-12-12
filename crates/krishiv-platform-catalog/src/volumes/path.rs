// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The two written forms of a volume path (reading CT4: both) and the path of a file inside its volume.
//!
//! `/Volumes/<catalog>/<schema>/<volume>/<path>` is the form Spark's file APIs read; `vol://<catalog>.<schema>.<volume>/<path>`
//! is ours. Neither has an escape: a name holding `/` has no path of the first form, one holding `.` or `/` none of
//! the second.

use krishiv_platform_ext::storage::Prefix;

use crate::names::Name;

/// The folders at a volume's root that `platformd` keeps for itself: no path names them.
pub const RESERVED_FOLDERS: [&str; 2] = [".staging", ".versions"];

/// Why a text is not a volume path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VolumePathError {
    /// Neither `/Volumes/<catalog>/<schema>/<volume>` nor `vol://<catalog>.<schema>.<volume>`.
    #[error(
        "not a volume path: write /Volumes/<catalog>/<schema>/<volume>/<path> or vol://<catalog>.<schema>.<volume>/<path>"
    )]
    Form,
    /// The path inside the volume breaks a rule of the store's keys: an empty segment, a leading or trailing
    /// `/`, more than 512 bytes, a backslash or a control character.
    #[error("not a file path: {0}")]
    Invalid(String),
    /// A segment of the path inside the volume is `.` or `..`. The hidden folders at the root are refused where a write names them
    /// ([`HandleError::PathReserved`](crate::volumes::handles::HandleError::PathReserved)).
    #[error("the file path {0:?} has a reserved `.` or `..` segment")]
    Reserved(String),
}

impl VolumePathError {
    /// The error class of the platform API (`None`: a plain `400`).
    #[must_use]
    pub const fn class(&self) -> Option<&'static str> {
        match self {
            Self::Form => None,
            Self::Invalid(_) => Some("KRISHIV_FILE_PATH_INVALID"),
            Self::Reserved(_) => Some("KRISHIV_NAME_RESERVED"),
        }
    }
}

/// The path of one file or folder inside its volume: no leading or trailing `/`, every segment a name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FilePath(String);

impl FilePath {
    /// Checks `path` by the store's key rules (no empty, `.` or `..` segment, no control character or backslash).
    /// The full key's length is checked again when a key is cut, with the volume's folder in front.
    ///
    /// # Errors
    /// [`VolumePathError::Reserved`] for a `.` or `..` segment, else [`VolumePathError::Invalid`] with the rule
    /// broken. The reserved check runs first, so a path that breaks both (`a//..`, an empty segment too) is
    /// `Reserved`; the spec orders neither.
    pub fn new(path: &str) -> Result<Self, VolumePathError> {
        if path.split('/').any(|segment| matches!(segment, "." | "..")) {
            return Err(VolumePathError::Reserved(path.to_owned()));
        }
        Prefix::key(path).map_err(|e| VolumePathError::Invalid(e.to_string()))?;
        Ok(Self(path.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether a listing, a path or a key request may name it: not `.staging/` or `.versions/` at the volume's root
    /// (a folder of that name deeper is the user's own). A hidden path answers as absent. The names compare byte for
    /// byte: `.Staging` is visible, so the folder store needs a case-sensitive root.
    #[must_use]
    pub fn visible(&self) -> bool {
        let first = self.0.split('/').next().unwrap_or_default();
        !RESERVED_FOLDERS.contains(&first)
    }
}

/// A parsed volume path: the three names and, below the volume's root, the file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumePath {
    /// The catalog's name.
    pub catalog: Name,
    /// The schema's name.
    pub schema: Name,
    /// The volume's name.
    pub volume: Name,
    /// The path inside the volume; `None` is the volume's root.
    pub file: Option<FilePath>,
}

impl VolumePath {
    /// Reads either form. One trailing `/` (a folder) is dropped.
    ///
    /// # Errors
    /// [`VolumePathError`].
    pub fn parse(text: &str) -> Result<Self, VolumePathError> {
        let (names, rest): ([&str; 3], &str) = if let Some(body) = text.strip_prefix("/Volumes/") {
            let mut parts = body.splitn(4, '/');
            let names = [parts.next(), parts.next(), parts.next()];
            (all(names)?, parts.next().unwrap_or_default())
        } else if let Some(body) = text.strip_prefix("vol://") {
            let (head, rest) = body.split_once('/').unwrap_or((body, ""));
            let mut parts = head.split('.');
            let names = [parts.next(), parts.next(), parts.next()];
            if parts.next().is_some() {
                return Err(VolumePathError::Form);
            }
            (all(names)?, rest)
        } else {
            return Err(VolumePathError::Form);
        };
        let name = |s: &str| Name::lookup(s).ok_or(VolumePathError::Form);
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        Ok(Self {
            catalog: name(names[0])?,
            schema: name(names[1])?,
            volume: name(names[2])?,
            file: if rest.is_empty() {
                None
            } else {
                Some(FilePath::new(rest)?)
            },
        })
    }
}

/// The three names, none missing or empty.
fn all(names: [Option<&str>; 3]) -> Result<[&str; 3], VolumePathError> {
    match names {
        [Some(a), Some(b), Some(c)] if !a.is_empty() && !b.is_empty() && !c.is_empty() => {
            Ok([a, b, c])
        }
        _ => Err(VolumePathError::Form),
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn file(text: &str) -> Option<String> {
        VolumePath::parse(text)
            .unwrap()
            .file
            .map(|f| f.as_str().to_owned())
    }

    #[test]
    fn both_forms_name_the_same_file() {
        let a = VolumePath::parse("/Volumes/acme/ml/raw/a/b.csv").unwrap();
        let b = VolumePath::parse("vol://acme.ml.raw/a/b.csv").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.file.unwrap().as_str(), "a/b.csv");
    }

    #[test]
    fn the_root_is_no_file_and_one_trailing_slash_is_a_folder() {
        for root in [
            "/Volumes/a/b/c",
            "/Volumes/a/b/c/",
            "vol://a.b.c",
            "vol://a.b.c/",
        ] {
            assert_eq!(file(root), None, "{root}");
        }
        assert_eq!(file("/Volumes/a/b/c/d/"), Some("d".to_owned()));
    }

    #[test]
    fn other_texts_are_no_volume_path() {
        for bad in [
            "",
            "Volumes/a/b/c",
            "/volumes/a/b/c",
            "/Volumes/a/b",
            "/Volumes/a//c/x",
            "vol://a.b",
            "vol://a.b.c.d/x",
            "vol://a..c/x",
            "s3://b/k",
        ] {
            assert_eq!(VolumePath::parse(bad), Err(VolumePathError::Form), "{bad}");
        }
    }

    #[test]
    fn a_file_path_keeps_the_store_key_rules() {
        let long = "a".repeat(513);
        for bad in [
            "",
            "/a",
            "a/",
            "a//b",
            "a\\b",
            "a\nb",
            "a\u{7f}b",
            long.as_str(),
        ] {
            let e = FilePath::new(bad).unwrap_err();
            assert!(matches!(e, VolumePathError::Invalid(_)), "{bad:?}: {e:?}");
            assert_eq!(e.class(), Some("KRISHIV_FILE_PATH_INVALID"), "{bad:?}");
        }
        assert!(FilePath::new(&"a".repeat(512)).is_ok());
        assert!(matches!(
            VolumePath::parse("/Volumes/a/b/c/d//"),
            Err(VolumePathError::Invalid(_))
        ));
    }

    #[test]
    fn a_dot_segment_is_reserved() {
        for bad in ["a/../b", "./a", "..", ".", "a/.", "a/..", "a//.."] {
            let e = FilePath::new(bad).unwrap_err();
            assert_eq!(e, VolumePathError::Reserved(bad.to_owned()), "{bad:?}");
            assert_eq!(e.class(), Some("KRISHIV_NAME_RESERVED"), "{bad:?}");
        }
        for name in ["..a", "a.", ".x/b", "a/...", "a%2F..%2Fb"] {
            assert!(FilePath::new(name).is_ok(), "{name:?}");
        }
        assert_eq!(VolumePathError::Form.class(), None);
        assert!(matches!(
            VolumePath::parse("vol://a.b.c/x/../y"),
            Err(VolumePathError::Reserved(_))
        ));
    }

    #[test]
    fn only_the_root_reserved_folders_are_hidden() {
        for hidden in [".staging", ".staging/x", ".versions/f/s1"] {
            assert!(!FilePath::new(hidden).unwrap().visible(), "{hidden}");
        }
        for shown in ["a", "a/.staging/x", ".stagingx", ".Versions/a"] {
            assert!(FilePath::new(shown).unwrap().visible(), "{shown}");
        }
    }
}
