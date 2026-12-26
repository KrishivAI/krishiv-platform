// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The folder a pipeline owns, in one canonical form.
//!
//! `storage` is a pipeline's identity, here and in the engine, so two spellings of one folder must read as one:
//! `s3a://` and `s3n://` become `s3://`, the Azure forms become `abfss://<container>@<account>.dfs.<suffix>`, the host
//! is lower case and a final `/` is dropped. Folders nest by whole segments: `/a/b` holds `/a/b/c`, not `/a/bc`.

/// A pipeline's storage folder in its canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageUri(String);

/// Why a text is not a storage folder. The text itself is not repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct StorageProblem(pub &'static str);

impl StorageUri {
    /// Reads and normalises `text`.
    ///
    /// # Errors
    ///
    /// [`StorageProblem`] for a text with a control character, a `?`, a `#` or a `%`, without `://`, with a scheme that
    /// is not object storage or `file`, with a host that is not plain (a port, a user name, a wrong Azure form), with a
    /// `.`, `..` or empty path segment, or that names a whole bucket.
    pub fn parse(text: &str) -> Result<Self, StorageProblem> {
        if text.chars().any(char::is_control) {
            return Err(StorageProblem("holds a control character"));
        }
        // An engine may decode `%`, so the checked text would not be the folder that is written.
        if text.contains(['?', '#', '%']) {
            return Err(StorageProblem("holds a `?`, a `#` or a `%`"));
        }
        let (scheme, rest) = text
            .split_once("://")
            .ok_or(StorageProblem("has no `://`"))?;
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.to_ascii_lowercase();
        let root = match scheme.to_ascii_lowercase().as_str() {
            "s3" | "s3a" | "s3n" if is_plain(&host) => format!("s3://{host}"),
            "s3" | "s3a" | "s3n" => {
                return Err(StorageProblem("has a bucket name that is not valid"));
            }
            "abfss" | "abfs" | "wasbs" | "wasb" => azure(&host)?,
            "file" if host.is_empty() => "file://".to_owned(),
            "file" => return Err(StorageProblem("is a `file` folder with a host")),
            _ => return Err(StorageProblem("is not an `s3`, `abfss` or `file` folder")),
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        if path.is_empty() {
            return Err(StorageProblem("names a whole bucket: name a folder in it"));
        }
        if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return Err(StorageProblem("has a `.`, `..` or empty segment"));
        }
        Ok(Self(format!("{root}/{path}")))
    }

    /// The canonical text, without a final `/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The folder `name` in this one.
    ///
    /// # Errors
    ///
    /// [`StorageProblem`] as [`StorageUri::parse`].
    pub fn child(&self, name: &str) -> Result<Self, StorageProblem> {
        Self::parse(&format!("{}/{name}", self.0))
    }

    /// Whether one of the two is the other or lies in it.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        let holds = |a: &str, b: &str| {
            b.strip_prefix(a)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        holds(&self.0, &other.0) || holds(&other.0, &self.0)
    }

    /// Every folder that holds this one, itself last: what a claim of it can collide with from above.
    #[must_use]
    pub fn and_parents(&self) -> Vec<String> {
        let start = self.0.find("://").map_or(0, |at| at + 3);
        self.0[start..]
            .match_indices('/')
            .map(|(at, _)| self.0[..start + at].to_owned())
            .chain(std::iter::once(self.0.clone()))
            .collect()
    }
}

/// A bucket or an Azure label: `a-z0-9._-`, not empty, no `.` or `-` at either end.
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
        && !name.starts_with(['.', '-'])
        && !name.ends_with(['.', '-'])
}

/// `<container>@<account>.dfs.<suffix>`; the `blob` host is the same account.
fn azure(host: &str) -> Result<String, StorageProblem> {
    let wrong =
        StorageProblem("is not `abfss://<container>@<account>.dfs.core.windows.net/<folder>`");
    let (container, account) = host.split_once('@').ok_or(wrong)?;
    let mut labels = account.splitn(3, '.');
    let (Some(name), Some("dfs" | "blob"), Some(suffix)) =
        (labels.next(), labels.next(), labels.next())
    else {
        return Err(wrong);
    };
    if !(is_plain(container) && is_plain(name) && is_plain(suffix)) {
        return Err(wrong);
    }
    Ok(format!("abfss://{container}@{name}.dfs.{suffix}"))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use super::*;

    fn read(text: &str) -> String {
        StorageUri::parse(text).unwrap().as_str().to_owned()
    }

    #[test]
    fn spellings_of_one_folder_read_as_one() {
        for text in ["s3://lake/p", "s3a://lake/p", "S3N://Lake/p/"] {
            assert_eq!(read(text), "s3://lake/p", "{text}");
        }
        for text in [
            "abfss://raw@acct.dfs.core.windows.net/p",
            "wasbs://raw@Acct.blob.core.windows.net/p/",
        ] {
            assert_eq!(
                read(text),
                "abfss://raw@acct.dfs.core.windows.net/p",
                "{text}"
            );
        }
        assert_eq!(read("file:///srv/p"), "file:///srv/p");
        // The path of an object store is case-sensitive.
        assert_eq!(read("s3://lake/P"), "s3://lake/P");
    }

    #[test]
    fn a_text_that_is_no_folder_is_refused() {
        for text in [
            "",
            "lake/p",
            "gs://lake/p",
            "s3://lake",
            "s3://lake/",
            "s3:///p",
            "s3://user@lake/p",
            "s3://lake:9/p",
            "s3://lake//p",
            "s3://lake/p//",
            "s3://lake/a/../p",
            "s3://lake/a%2fp",
            "s3://lake/p?x",
            "s3://lake/p#x",
            "s3://lake/p\n",
            "file://host/p",
            "file:///",
            "abfss://acct.dfs.core.windows.net/p",
            "abfss://raw@acct.queue.core.windows.net/p",
            "abfss://raw@acct/p",
        ] {
            assert!(StorageUri::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn folders_nest_by_whole_segments() {
        let of = |text| StorageUri::parse(text).unwrap();
        assert!(of("s3://l/a/b").overlaps(&of("s3a://l/a/b/")));
        assert!(of("s3://l/a/b").overlaps(&of("s3://l/a/b/c")));
        assert!(of("s3://l/a/b/c").overlaps(&of("s3://l/a/b")));
        assert!(!of("s3://l/a/b").overlaps(&of("s3://l/a/bc")));
        assert!(!of("s3://l/a").overlaps(&of("s3://m/a")));
    }

    #[test]
    fn a_child_is_one_folder_below() {
        let root = StorageUri::parse("s3a://l/a/").unwrap();
        let child = root.child("b").unwrap();
        assert_eq!(child.as_str(), "s3://l/a/b");
        assert!(root.overlaps(&child));
        for name in ["..", ".", "b%2fc", "b?c"] {
            assert!(root.child(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn the_parents_end_with_the_folder() {
        assert_eq!(
            StorageUri::parse("s3://l/a/b").unwrap().and_parents(),
            ["s3://l", "s3://l/a", "s3://l/a/b"]
        );
        assert_eq!(
            StorageUri::parse("file:///a/b").unwrap().and_parents(),
            ["file://", "file:///a", "file:///a/b"]
        );
    }
}
