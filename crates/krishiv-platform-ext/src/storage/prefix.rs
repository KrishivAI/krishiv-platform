// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The one prefix normaliser: the grant check and the policy template use the same string.

use super::StorageError;

/// The longest prefix a key is cut for, in bytes.
pub const MAX_PREFIX_BYTES: usize = 512;

/// A normalised path under the storage root: a folder ending in `/`, or one exact object key.
///
/// A grant on `reports` is stored as `reports/`, so it never covers `reports-secret/` (test 14).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Prefix(String);

impl Prefix {
    /// A folder prefix: `path` with a `/` added when it has none.
    ///
    /// # Errors
    /// [`StorageError::InvalidPrefix`] or [`StorageError::PrefixTooLong`].
    pub fn folder(path: &str) -> Result<Self, StorageError> {
        let mut s = path.to_owned();
        if !s.ends_with('/') {
            s.push('/');
        }
        Self::check(s)
    }

    /// One exact object key (no trailing `/`).
    ///
    /// # Errors
    /// [`StorageError::InvalidPrefix`] or [`StorageError::PrefixTooLong`].
    pub fn key(path: &str) -> Result<Self, StorageError> {
        if path.ends_with('/') {
            return Err(invalid(path, "an object key does not end in `/`"));
        }
        Self::check(path.to_owned())
    }

    fn check(s: String) -> Result<Self, StorageError> {
        if s.len() > MAX_PREFIX_BYTES {
            return Err(StorageError::PrefixTooLong {
                len: s.len(),
                max: MAX_PREFIX_BYTES,
            });
        }
        if s.is_empty() || s == "/" {
            return Err(invalid(&s, "empty"));
        }
        if s.starts_with('/') {
            return Err(invalid(&s, "absolute"));
        }
        if s.chars().any(char::is_control) {
            return Err(invalid(&s, "control character"));
        }
        if s.contains('\\') {
            return Err(invalid(&s, "backslash"));
        }
        let body = s.strip_suffix('/').unwrap_or(&s);
        for segment in body.split('/') {
            match segment {
                "" => return Err(invalid(&s, "empty segment")),
                "." | ".." => return Err(invalid(&s, "`.` or `..` segment")),
                _ => {}
            }
        }
        Ok(Self(s))
    }

    /// The normalised string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is a folder (ends in `/`).
    #[must_use]
    pub fn is_folder(&self) -> bool {
        self.0.ends_with('/')
    }

    /// Whether `key` (a normalised key under the root) lies under this prefix: inside the folder, or equal to the
    /// exact key.
    #[must_use]
    pub fn covers(&self, key: &str) -> bool {
        if self.is_folder() {
            key.starts_with(&self.0)
        } else {
            key == self.0
        }
    }

    /// The prefix with the IAM special characters `*`, `?` and `$` written as `${*}`, `${?}` and `${$}`, for a
    /// resource ARN or an `s3:prefix` condition value.
    #[must_use]
    pub fn iam_escaped(&self) -> String {
        let mut out = String::with_capacity(self.0.len());
        for c in self.0.chars() {
            match c {
                '*' | '?' | '$' => {
                    out.push_str("${");
                    out.push(c);
                    out.push('}');
                }
                _ => out.push(c),
            }
        }
        out
    }
}

/// Where a store-relative path sits.1's volume layout, read from the positions of its components, never from one
/// component's name. has three volume shapes under `o/<org>/w/<workspace>/`: `c/<catalog id>/v/<volume id>/`
/// (managed volumes), `users/<principal id>/v/<volume id>/` (a personal schema's volumes) and `v/<volume id>/`
/// (`system.__workspace`'s hidden volumes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A folder above volume roots: a proper folder prefix of one of the three shapes (`o/`, `o/<org>/`,
    /// `o/<org>/w/`, the workspace folder, its `v/`, `c/`, `c/<catalog>/`, `c/<catalog>/v/`, `users/`,
    /// `users/<principal>/`, `users/<principal>/v/`).
    AboveVolumes,
    /// A volume's own folder in one of the three shapes.
    VolumeRoot,
    /// Inside a volume's `.staging/` or `.versions/` folder (the folder itself, a folder in it, or a key in it).
    VolumeReserved(Reserved),
    /// A workspace's `_staging/` (the folder itself, a folder or a key in it), except one attempt's own folder.
    LoadStaging,
    /// One load attempt's own folder, `o/<org>/w/<workspace>/_staging/loads/<operation>/<attempt>/`.
    LoadAttempt,
    /// One folder of a workspace volume's `shares/`, `o/<org>/w/<workspace>/v/<volume>/shares/<share>/`: where the
    /// hidden share volume keeps one result share's pages. The path does not say which volume it is, so a person's
    /// own volume may have such a folder too, and a client key reaches it as any folder of theirs.
    ShareFolder,
    /// Anywhere else: tables (`c/<catalog>/t/<id>/`, `users/<principal>/t/<id>/`), folders and files inside a
    /// volume (a user folder named `v/` or `.staging/` deeper in a volume included), paths outside the layout.
    Other,
}

/// Which of a volume's two reserved folders a [`Place::VolumeReserved`] path is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserved {
    /// `.staging/`: write handles' staging keys.
    Staging,
    /// `.versions/`: kept versions, written only by the copy worker and the keeper.
    Versions,
}

/// The first folder of every backup of the installation, beside the volume layout's `o/`. Whoever can write there can
/// replace a backup's files and whoever can read there can copy them, so no client key reaches it.
pub const BACKUPS_FOLDER: &str = "_krishiv_backups";

/// A load attempt's folder, component by component; `None` is an id. The first five are the workspace's
/// `_staging/`, which no client key reaches.
const LOAD_ATTEMPT: [Option<&str>; 8] = [
    Some("o"),
    None,
    Some("w"),
    None,
    Some("_staging"),
    Some("loads"),
    None,
    None,
];

/// The three volume shapes, component by component; `None` is an id.
const VOLUME_LAYOUTS: [&[Option<&str>]; 3] = [
    &[Some("o"), None, Some("w"), None, Some("v"), None],
    &[
        Some("o"),
        None,
        Some("w"),
        None,
        Some("c"),
        None,
        Some("v"),
        None,
    ],
    &[
        Some("o"),
        None,
        Some("w"),
        None,
        Some("users"),
        None,
        Some("v"),
        None,
    ],
];

impl Prefix {
    /// Whether this path is [`BACKUPS_FOLDER`] itself or in it: only the backup worker reads and writes there.
    /// [`Prefix::place`] says [`Place::Other`] of it.
    #[must_use]
    pub fn is_backups(&self) -> bool {
        self.0.split('/').next() == Some(BACKUPS_FOLDER)
    }

    /// Where this path, relative to the store's root, sits in the volume layout.
    #[must_use]
    pub fn place(&self) -> Place {
        let parts: Vec<&str> = self.0.trim_end_matches('/').split('/').collect();
        let n = parts.len();
        let fits = |layout: &[Option<&str>], upto: usize| {
            parts
                .iter()
                .zip(layout)
                .take(upto)
                .all(|(part, want)| want.is_none_or(|w| *part == w))
        };
        // `…/_staging` with no `/` is an object of that name, not the folder.
        if fits(&LOAD_ATTEMPT, 5) && (n > 5 || (n == 5 && self.is_folder())) {
            return if n == LOAD_ATTEMPT.len() && self.is_folder() && fits(&LOAD_ATTEMPT, n) {
                Place::LoadAttempt
            } else {
                Place::LoadStaging
            };
        }
        // The shapes differ at the fifth component (`v`, `c`, `users`), so at most one shape fits a path that
        // reaches it; a shorter path is a folder above all three or none.
        for layout in VOLUME_LAYOUTS {
            let len = layout.len();
            if n < len {
                if self.is_folder() && fits(layout, n) {
                    return Place::AboveVolumes;
                }
                continue;
            }
            if !fits(layout, len) {
                continue;
            }
            if n == len {
                // `…/v/<id>` with no `/` is an object beside the volumes, not a volume.
                return if self.is_folder() {
                    Place::VolumeRoot
                } else {
                    Place::Other
                };
            }
            // `<volume>/.staging` with no `/` is an object of that name, not the folder.
            let inside = n > len + 1 || self.is_folder();
            // Read by position, so only in the workspace's own volumes (the first component after `w/<id>` is `v`).
            let share = parts[4] == "v" && n == len + 2 && self.is_folder();
            return match parts[len] {
                ".staging" if inside => Place::VolumeReserved(Reserved::Staging),
                ".versions" if inside => Place::VolumeReserved(Reserved::Versions),
                "shares" if share => Place::ShareFolder,
                _ => Place::Other,
            };
        }
        Place::Other
    }
}

impl std::fmt::Display for Prefix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn invalid(prefix: &str, reason: &'static str) -> StorageError {
    StorageError::InvalidPrefix {
        prefix: prefix.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test fixture that does not parse fails the test at once"
    )]

    use super::{MAX_PREFIX_BYTES, Prefix};
    use crate::storage::StorageError;

    #[test]
    fn the_backups_folder_is_known_by_its_first_part() {
        for (path, want) in [
            ("_krishiv_backups/", true),
            ("_krishiv_backups/i/b/", true),
            ("_krishiv_backups2/", false),
            ("o/a/w/b/v/vol/_krishiv_backups/", false),
        ] {
            assert_eq!(Prefix::folder(path).unwrap().is_backups(), want, "{path}");
        }
        for (key, want) in [
            ("_krishiv_backups/i/b/manifest.json", true),
            ("_krishiv_backups", true),
            ("o/a/w/b/v/vol/_krishiv_backups/x", false),
        ] {
            assert_eq!(Prefix::key(key).unwrap().is_backups(), want, "{key}");
        }
    }

    #[test]
    fn load_staging_is_a_place_of_its_own() {
        use super::Place;
        let folder = |p: &str| Prefix::folder(p).unwrap().place();
        let key = |p: &str| Prefix::key(p).unwrap().place();
        assert_eq!(folder("o/a/w/b/_staging/loads/op/1/"), Place::LoadAttempt);
        for inside in [
            "o/a/w/b/_staging/",
            "o/a/w/b/_staging/loads/",
            "o/a/w/b/_staging/loads/op/",
            "o/a/w/b/_staging/loads/op/1/deeper/",
            "o/a/w/b/_staging/other/op/1/",
        ] {
            assert_eq!(folder(inside), Place::LoadStaging, "{inside}");
        }
        for inside in [
            "o/a/w/b/_staging/loads/op/1",
            "o/a/w/b/_staging/loads/op/1/part-0",
            "o/a/w/b/_staging/f",
        ] {
            assert_eq!(key(inside), Place::LoadStaging, "{inside}");
        }
        assert_eq!(key("o/a/w/b/_staging"), Place::Other);
        for elsewhere in [
            "o/a/w/b/v/vol/_staging/loads/op/1/",
            "o/a/w/b/c/cat/t/tbl/_staging/",
            "o/a/w/b/_staging2/loads/op/1/",
            "_staging/loads/op/1/",
        ] {
            assert_eq!(folder(elsewhere), Place::Other, "{elsewhere}");
        }
    }

    #[test]
    fn a_share_folder_is_one_folder_of_a_workspace_volume() {
        use super::Place;
        let folder = |p: &str| Prefix::folder(p).unwrap().place();
        assert_eq!(folder("o/a/w/b/v/vol/shares/s1/"), Place::ShareFolder);
        for elsewhere in [
            "o/a/w/b/v/vol/shares/",
            "o/a/w/b/v/vol/shares/s1/deeper/",
            "o/a/w/b/v/vol/shared/s1/",
            "o/a/w/b/v/vol/x/shares/s1/",
            "o/a/w/b/c/cat/v/vol/shares/s1/",
            "o/a/w/b/users/p/v/vol/shares/s1/",
        ] {
            assert_eq!(folder(elsewhere), Place::Other, "{elsewhere}");
        }
        for key in [
            "o/a/w/b/v/vol/shares/s1",
            "o/a/w/b/v/vol/shares/s1/page-0.json",
        ] {
            assert_eq!(Prefix::key(key).unwrap().place(), Place::Other, "{key}");
        }
    }

    #[test]
    fn the_volume_layout_is_read_by_position() {
        use super::{Place, Reserved};
        let place = |p: &str| {
            if p.ends_with('/') {
                Prefix::folder(p).unwrap().place()
            } else {
                Prefix::key(p).unwrap().place()
            }
        };
        for above in [
            "o/",
            "o/a/",
            "o/a/w/",
            "o/a/w/b/",
            "o/a/w/b/v/",
            "o/a/w/b/c/",
            "o/a/w/b/c/cat/",
            "o/a/w/b/c/cat/v/",
            "o/a/w/b/users/",
            "o/a/w/b/users/p/",
            "o/a/w/b/users/p/v/",
        ] {
            assert_eq!(place(above), Place::AboveVolumes, "{above}");
        }
        for root in [
            "o/a/w/b/v/vol/",
            "o/a/w/b/c/cat/v/vol/",
            "o/a/w/b/users/p/v/vol/",
        ] {
            assert_eq!(place(root), Place::VolumeRoot, "{root}");
            for (inside, want) in [
                (".staging/", Reserved::Staging),
                (".staging/h1", Reserved::Staging),
                (".versions/f1/", Reserved::Versions),
                (".versions/f1/s3", Reserved::Versions),
            ] {
                let path = format!("{root}{inside}");
                assert_eq!(place(&path), Place::VolumeReserved(want), "{path}");
            }
            for other in [
                "data/v/2024/",
                "data/.staging/",
                "v/x/",
                "data/c/x/v/y/",
                "data/users/p/v/y/",
                // A user folder named like a longer layout, directly in the volume (nit).
                "c/x/v/y/",
                "users/p/v/y/",
            ] {
                let path = format!("{root}{other}");
                assert_eq!(place(&path), Place::Other, "{path}");
            }
            let key = root.trim_end_matches('/');
            assert_eq!(place(key), Place::Other, "{key}");
            let staging_object = format!("{root}.staging");
            assert_eq!(place(&staging_object), Place::Other, "{staging_object}");
        }
        for other in [
            // Tables, and keys rather than folders above volumes.
            "o/a/w/b/c/cat/t/tbl/",
            "o/a/w/b/c/cat/t/tbl/x/",
            "o/a/w/b/c/cat/t/",
            "o/a/w/b/users/p/t/tbl/",
            "o/a/w/b/users/p/t/",
            "o/a/w/b",
            "o/a/w/b/c/cat",
            "o/a/w/b/users/p/v",
            // Outside the layout.
            "o/a/v/x/",
            "o/a/w/b/x/cat/v/vol/",
            "p/a/w/b/v/vol/",
            "x/",
        ] {
            assert_eq!(place(other), Place::Other, "{other}");
        }
    }

    #[test]
    fn a_folder_grant_never_covers_a_sibling_with_the_same_start() {
        let reports = Prefix::folder("o/a/w/b/v/c/reports").unwrap();
        assert_eq!(reports.as_str(), "o/a/w/b/v/c/reports/");
        assert!(reports.covers("o/a/w/b/v/c/reports/q1.csv"));
        assert!(!reports.covers("o/a/w/b/v/c/reports-secret/q1.csv"));
        assert!(!reports.covers("o/a/w/b/v/c/reports"));
    }

    #[test]
    fn an_exact_key_covers_only_itself() {
        let key = Prefix::key("o/a/v/x/.staging/h1").unwrap();
        assert!(key.covers("o/a/v/x/.staging/h1"));
        assert!(!key.covers("o/a/v/x/.staging/h10"));
        assert!(Prefix::key("o/a/").is_err());
    }

    #[test]
    fn iam_wildcards_and_variables_are_escaped() {
        let p = Prefix::folder("o/a/t/x/da*ta?/${aws:username}").unwrap();
        assert_eq!(p.iam_escaped(), "o/a/t/x/da${*}ta${?}/${$}{aws:username}/");
    }

    #[test]
    fn an_escaped_partition_value_stays_inside_its_folder() {
        let table = Prefix::folder("o/a/t/x").unwrap();
        let p = Prefix::key("o/a/t/x/data/p=a%2F..%2Fb/f.parquet").unwrap();
        assert!(table.covers(p.as_str()));
    }

    #[test]
    fn traversal_and_malformed_paths_are_refused() {
        for bad in [
            "", "/", "/o/a", "o//a", "o/../b", "o/./a", "o/a\u{0}", "o\\a", "o/a/..",
        ] {
            assert!(
                matches!(Prefix::folder(bad), Err(StorageError::InvalidPrefix { .. })),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn the_length_limit_counts_the_trailing_slash() {
        let at = "a".repeat(MAX_PREFIX_BYTES - 1);
        assert!(Prefix::folder(&at).is_ok());
        let over = "a".repeat(MAX_PREFIX_BYTES);
        assert!(matches!(
            Prefix::folder(&over),
            Err(StorageError::PrefixTooLong { len: 513, .. })
        ));
    }
}
