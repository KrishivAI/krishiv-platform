// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd restore check-files`: the rows of a restored database against the files that are there now.
//!
//! A backup holds no files, so after a restore the two can disagree. The check tells
//! - a **lost** table: its current metadata file is gone, so it cannot be read;
//! - a table that was **committed to after the backup**: a metadata file with a higher number than its row's, where
//!   a row that names no file counts as 0. While the install is held, a check makes it wait: its commits are refused until `accept`, which later checks respect
//!   ([`krishiv_platform_store::restore::files`]);
//! - a volume's files that are gone, or have another size than their row says;
//! - folders of tables and volumes that no row names: made after the backup, or left of something dropped.
//!
//! It deletes and moves nothing, and does not read a table's data files: one whose old files were cleared away after
//! the backup is found when it is read. A metadata file with the *same* number and another id is a refused commit's,
//! which every install has, so it says nothing.
//!
//! Tables under an `s3://` root are read from one listing of the root's `o/`, as volumes are from the bucket's.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::ErrorKind;
use std::ops::Bound;
use std::path::Path;

use jiff::Timestamp;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_ext::storage::{ObjectEntry, Prefix, StorageBackend as _, StorageError};
use krishiv_platform_store::restore::files::{self, Named, TableFiles, Waiting};
use sqlx::ConnectOptions as _;
use sqlx::PgConnection;
use uuid::Uuid;

use super::targets::own_store;
use super::worker::database;
use crate::managed::{STORAGE_ROOT, StorageRoot};
use crate::migrate::OWNER_URL_FILE;
use crate::object_store::ObjectStoreConfig;
use crate::serve::{ServeError, database_url};

/// How many entries of one kind are printed; the rest is a number.
const SHOWN: usize = 50;

/// What the check found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Tables that cannot be read: name, id and why.
    pub lost: Vec<(String, Uuid, &'static str)>,
    /// Tables with newer versions than their row's: name, id, the row's number and the highest one there.
    pub newer: Vec<(String, Uuid, i64, i64)>,
    /// Volumes by name with the number of files that are gone and of those with another size.
    pub volumes: BTreeMap<String, (u64, u64)>,
    /// Folders no row names.
    pub unknown: BTreeSet<String>,
    /// The tables that wait for `accept` after this check.
    pub waiting: Vec<Waiting>,
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        section(
            f,
            "tables cannot be read; restore their folders from your copy of the storage, then run check-files again",
            self.lost
                .iter()
                .map(|(name, id, why)| format!("{name} ({id}): {why}")),
        )?;
        let waits: BTreeSet<Uuid> = self.waiting.iter().map(|table| table.id).collect();
        section(
            f,
            "tables were changed after the backup and go on from the older version",
            self.newer.iter().map(|(name, id, row, highest)| {
                let state = if waits.contains(id) {
                    "waits"
                } else {
                    "takes commits"
                };
                format!("{name} ({id}): version {row}, files up to version {highest}, {state}")
            }),
        )?;
        section(
            f,
            "volumes differ from their files",
            self.volumes.iter().map(|(name, (gone, changed))| {
                format!("{name}: {gone} files are gone, {changed} have another size")
            }),
        )?;
        section(
            f,
            "folders belong to no table or volume; nothing deletes them",
            self.unknown.iter().cloned(),
        )?;
        section(
            f,
            "tables take no commits until you accept the older version",
            self.waiting.iter().map(|table| {
                format!(
                    "krishiv-host restore accept {}   # {}",
                    table.id, table.name
                )
            }),
        )?;
        if self == &Self::default() {
            writeln!(f, "Every table and volume has its files.")?;
        }
        Ok(())
    }
}

/// Writes `<count> <title>:` and up to [`SHOWN`] lines; nothing for no line.
fn section(
    f: &mut fmt::Formatter<'_>,
    title: &str,
    lines: impl ExactSizeIterator<Item = String>,
) -> fmt::Result {
    let count = lines.len();
    if count == 0 {
        return Ok(());
    }
    writeln!(f, "{count} {title}:")?;
    for line in lines.take(SHOWN) {
        writeln!(f, "  {line}")?;
    }
    if count > SHOWN {
        writeln!(f, "  and {} more", count - SHOWN)?;
    }
    Ok(())
}

/// Checks the files of the database and the stores the variables name, and makes the tables that were committed to
/// after the backup wait while the install is held, except those accepted before.
///
/// # Errors
/// A setting is wrong, or the database or a store did not answer: nothing is marked then.
pub async fn check(var: impl Fn(&str) -> Option<String>) -> Result<Found, ServeError> {
    let root = var(STORAGE_ROOT)
        .map(|raw| StorageRoot::parse(&raw))
        .transpose()
        .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
    let bucket = ObjectStoreConfig::from_vars(&var)?;
    let mut conn = connect(var).await?;
    compare(&mut conn, root.as_ref(), bucket.as_ref()).await
}

/// Lets the table `id` take commits again.
///
/// # Errors
/// The database did not answer, or no such table waits.
pub async fn accept(
    var: impl Fn(&str) -> Option<String>,
    id: Uuid,
) -> Result<Vec<Waiting>, ServeError> {
    let mut conn = connect(var).await?;
    if !files::accept(&mut conn, id).await? {
        return Err(ServeError::Config(format!(
            "no table {id} waits to be accepted"
        )));
    }
    Ok(files::waiting(&mut conn).await?)
}

async fn connect(var: impl Fn(&str) -> Option<String>) -> Result<PgConnection, ServeError> {
    database_url(&var, OWNER_URL_FILE)?
        .connect()
        .await
        .map_err(database)
}

/// [`check`] over an open connection of the owner role.
///
/// # Errors
/// As [`check`].
pub async fn compare(
    conn: &mut PgConnection,
    root: Option<&StorageRoot>,
    bucket: Option<&ObjectStoreConfig>,
) -> Result<Found, ServeError> {
    let named = files::named(conn).await?;
    if root.is_none() && !named.tables.is_empty() {
        return Err(ServeError::Config(format!(
            "the database has managed tables, and {STORAGE_ROOT} does not say where they lie"
        )));
    }
    if let Some(root) = root {
        root.check_store(bucket)
            .map_err(|e| ServeError::Config(format!("{STORAGE_ROOT}: {e}")))?;
    }
    let (mut found, mut there) = match root.and_then(StorageRoot::folder) {
        Some(dir) => {
            let (dir, url) = (dir.to_owned(), root.map_or("", StorageRoot::url).to_owned());
            let rows = named.tables.clone();
            tokio::task::spawn_blocking(move || {
                let (mut found, mut there) = (Found::default(), BTreeSet::new());
                tables(&url, &rows, &InFolder(&dir), &mut found)?;
                folders(&dir, &mut Vec::new(), &mut there)?;
                Ok::<_, ServeError>((found, there))
            })
            .await
            .map_err(|e| ServeError::Config(format!("reading the storage folder: {e}")))??
        }
        None => Default::default(),
    };
    let objects = match (bucket, root.and_then(StorageRoot::folder)) {
        (Some(bucket), _) => {
            let store = own_store(bucket)?;
            let all = store.list(&folder("o/")?).await.map_err(storage)?;
            there.extend(all.iter().filter_map(|entry| folder_of(&entry.key)));
            if let Some((root, prefix)) = root.and_then(|root| Some((root, root.bucket_prefix()?)))
            {
                let own = if prefix.is_empty() {
                    None
                } else {
                    let under = folder(&format!("{prefix}o/"))?;
                    Some(store.list(&under).await.map_err(storage)?)
                };
                let keys = Listed(
                    own.as_ref()
                        .unwrap_or(&all)
                        .iter()
                        .filter_map(|entry| entry.key.strip_prefix(prefix))
                        .collect(),
                );
                there.extend(
                    keys.0
                        .iter()
                        .filter_map(|key| Some(format!("{prefix}{}", folder_of(key)?))),
                );
                tables(root.url(), &named.tables, &keys, &mut found)?;
            }
            all
        }
        (None, Some(dir)) => {
            let store = FolderBackend::new(dir);
            let mut all = Vec::new();
            for volume in &named.volumes {
                all.extend(
                    store
                        .list(&folder(&volume.location)?)
                        .await
                        .map_err(storage)?,
                );
            }
            all
        }
        (None, None) => Vec::new(),
    };
    volumes(&named, &objects, &mut found);
    let url = root.map_or("", StorageRoot::url);
    let prefix = root.and_then(StorageRoot::bucket_prefix).unwrap_or("");
    let known: BTreeSet<String> = named
        .tables
        .iter()
        .filter_map(|table| Some(format!("{prefix}{}", table.location.strip_prefix(url)?)))
        .chain(named.volumes.iter().map(|volume| volume.location.clone()))
        .map(|location| location.trim_end_matches('/').to_owned())
        .collect();
    found.unknown = there
        .into_iter()
        .filter(|folder| !known.contains(folder))
        .collect();
    let newer: Vec<(Uuid, i64)> = found
        .newer
        .iter()
        .map(|(_, id, _, highest)| (*id, *highest))
        .collect();
    files::checked(conn, Timestamp::now(), &newer).await?;
    found.waiting = files::waiting(conn).await?;
    Ok(found)
}

/// The files under a storage root, by their keys from the root.
trait Files {
    fn has(&self, key: &str) -> Result<bool, ServeError>;

    /// The names directly in a folder, whose key ends in `/`; none when it is not there.
    fn names(&self, folder: &str) -> Result<Vec<String>, ServeError>;
}

/// The files of a root that is a folder.
struct InFolder<'a>(&'a Path);

impl Files for InFolder<'_> {
    fn has(&self, key: &str) -> Result<bool, ServeError> {
        let file = self.0.join(key);
        file.try_exists().map_err(|e| at(&file, &e))
    }

    fn names(&self, folder: &str) -> Result<Vec<String>, ServeError> {
        names(&self.0.join(folder))
    }
}

/// The listed keys of a root in a bucket.
struct Listed<'a>(BTreeSet<&'a str>);

impl Files for Listed<'_> {
    fn has(&self, key: &str) -> Result<bool, ServeError> {
        Ok(self.0.contains(key))
    }

    fn names(&self, folder: &str) -> Result<Vec<String>, ServeError> {
        let from = (Bound::Included(folder), Bound::Unbounded);
        Ok(self
            .0
            .range::<str, _>(from)
            .map_while(|key| key.strip_prefix(folder))
            .filter(|name| !name.contains('/'))
            .map(str::to_owned)
            .collect())
    }
}

/// Compares each table's row with its metadata folder under the root `url`.
fn tables(
    url: &str,
    rows: &[TableFiles],
    files: &impl Files,
    found: &mut Found,
) -> Result<(), ServeError> {
    for table in rows {
        let version = table.version.unwrap_or(0);
        let mut lost = |why| found.lost.push((table.name.clone(), table.id, why));
        let file = table.metadata.as_deref().map(|file| file.strip_prefix(url));
        let (Some(location), None | Some(Some(_))) = (table.location.strip_prefix(url), file)
        else {
            lost("its files lie outside this installation's storage root");
            continue;
        };
        if let Some(file) = file.flatten()
            && !files.has(file)?
        {
            // Its commits fail without a mark: they read that file first.
            lost("its current metadata file is gone");
            continue;
        }
        let highest = files
            .names(&format!("{}/metadata/", location.trim_end_matches('/')))?
            .iter()
            .filter_map(|name| number(name))
            .max();
        if let Some(highest) = highest.filter(|highest| *highest > version) {
            found
                .newer
                .push((table.name.clone(), table.id, version, highest));
        }
    }
    Ok(())
}

/// Compares the volumes' rows with the objects that are there.
fn volumes(named: &Named, there: &[ObjectEntry], found: &mut Found) {
    let sizes: HashMap<&str, u64> = there
        .iter()
        .map(|entry| (entry.key.as_str(), entry.size))
        .collect();
    let names: HashMap<Uuid, &str> = named
        .volumes
        .iter()
        .map(|volume| (volume.id, volume.name.as_str()))
        .collect();
    for object in &named.objects {
        let size = sizes.get(object.key.as_str());
        if size.is_some_and(|size| u64::try_from(object.size) == Ok(*size)) {
            continue;
        }
        let name = names.get(&object.volume).copied().unwrap_or_default();
        let counts = found.volumes.entry(name.to_owned()).or_default();
        if size.is_none() {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
    }
}

/// The number of a metadata file (`<20 digits>-<id>.metadata.json`).
fn number(name: &str) -> Option<i64> {
    let (number, _) = name.strip_suffix(".metadata.json")?.split_once('-')?;
    number.parse().ok()
}

/// Whether a folder with these names holds a table or a volume, or may lead to one that does.
fn leads(names: &[&str]) -> (bool, bool) {
    let ["o", _, "w", _, rest @ ..] = names else {
        let start = ["o", "", "w", ""];
        let fits = names.len() < start.len()
            && names
                .iter()
                .zip(start)
                .all(|(name, wanted)| wanted.is_empty() || *name == wanted);
        return (false, fits);
    };
    match rest {
        ["v", _] | ["c" | "users", _, "t" | "v", _] => (true, false),
        [] | ["v" | "c" | "users"] | ["c" | "users", _] | ["c" | "users", _, "t" | "v"] => {
            (false, true)
        }
        _ => (false, false),
    }
}

/// The table's or volume's folder an object's key lies in.
fn folder_of(key: &str) -> Option<String> {
    let names: Vec<&str> = key.split('/').collect();
    (1..names.len())
        .find(|end| leads(&names[..*end]).0)
        .map(|end| names[..end].join("/"))
}

/// Adds the folders of tables and volumes under `folder`, which the names `path` lead to from the root.
fn folders(
    folder: &Path,
    path: &mut Vec<String>,
    there: &mut BTreeSet<String>,
) -> Result<(), ServeError> {
    for name in names(folder)? {
        path.push(name);
        let (found, on) = leads(&path.iter().map(String::as_str).collect::<Vec<_>>());
        if found {
            there.insert(path.join("/"));
        } else if on && let Some(name) = path.last() {
            let next = folder.join(name);
            folders(&next, path, there)?;
        }
        path.pop();
    }
    Ok(())
}

/// The names in a folder; none when it is not there or is a file. The platform makes no name that is not UTF-8.
fn names(folder: &Path) -> Result<Vec<String>, ServeError> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        Err(e) => return Err(at(folder, &e)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| at(folder, &e))?;
        names.extend(entry.file_name().into_string().ok());
    }
    Ok(names)
}

fn folder(key: &str) -> Result<Prefix, ServeError> {
    Prefix::folder(key).map_err(storage)
}

fn at(path: &Path, error: &std::io::Error) -> ServeError {
    ServeError::Config(format!("{}: {error}", path.display()))
}

#[expect(clippy::needless_pass_by_value, reason = "used with map_err")]
fn storage(error: StorageError) -> ServeError {
    ServeError::Config(format!("the object store: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_its_tables_or_volumes_folder() {
        for (key, folder) in [
            ("o/1/w/2/c/3/t/4/metadata/x.json", Some("o/1/w/2/c/3/t/4")),
            ("o/1/w/2/users/3/v/4/a", Some("o/1/w/2/users/3/v/4")),
            ("o/1/w/2/v/4/a/b", Some("o/1/w/2/v/4")),
            ("o/1/_x/5", None),
            ("o/1/w/2/c/3/t/4", None),
            ("p/1/w/2/v/4/a", None),
        ] {
            assert_eq!(folder_of(key).as_deref(), folder, "{key}");
        }
    }

    #[test]
    fn a_metadata_files_number_is_read_from_its_name() {
        assert_eq!(number("00000000000000000012-ab-cd.metadata.json"), Some(12));
        assert_eq!(number("snap-12.avro"), None);
        assert_eq!(number("x-1.metadata.json"), None);
    }

    #[test]
    fn a_listing_gives_the_names_directly_in_a_folder() -> Result<(), ServeError> {
        let keys = Listed(BTreeSet::from([
            "t/1/m/a",
            "t/1/m/b/c",
            "t/1/m2",
            "t/10/m/d",
        ]));
        assert_eq!(keys.names("t/1/m/")?, ["a"]);
        assert!(keys.names("t/2/m/")?.is_empty());
        assert!(keys.has("t/1/m2")? && !keys.has("t/1/m")?);
        Ok(())
    }

    #[test]
    fn a_long_list_is_cut_and_counted() {
        let found = Found {
            unknown: (0..60).map(|n| format!("o/1/w/2/v/{n:02}")).collect(),
            ..Found::default()
        };
        let text = found.to_string();
        assert!(text.starts_with("60 folders belong to no table or volume"));
        assert!(text.ends_with("  and 10 more\n"), "{text}");
        assert_eq!(
            Found::default().to_string(),
            "Every table and volume has its files.\n"
        );
    }
}
