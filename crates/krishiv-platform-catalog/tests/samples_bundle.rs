// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `DirBundle` over a folder: rows from each file's Parquet footer, the start refusals, and a copy that reads only
//! a listed file and hands it whole to the store's create-only write.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use krishiv_platform_catalog::iceberg::commit::route::{WriteError, WriteFuture};
use krishiv_platform_catalog::samples::bundle::{DirBundle, ObjectWrites};
use krishiv_platform_catalog::samples::install::{BundleFile, SampleData};
use krishiv_platform_catalog::samples::tpch;
use uuid::Uuid;

/// A folder under the system's temporary one, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self, Box<dyn Error>> {
        let path = std::env::temp_dir().join(format!("krishiv-samples-{}", Uuid::new_v4()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Store(Mutex<BTreeMap<String, Vec<u8>>>);

impl ObjectWrites for Store {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            let mut objects = self
                .0
                .lock()
                .map_err(|e| WriteError::NotWritten(e.to_string()))?;
            if objects.contains_key(path) {
                return Err(WriteError::MayExist(format!("`{path}` exists")));
            }
            objects.insert(path.to_owned(), bytes);
            Ok(())
        })
    }
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(u8::try_from(v & 0x7f).unwrap_or(0) | 0x80);
        v >>= 7;
    }
    out.push(u8::try_from(v).unwrap_or(0));
}

/// A Parquet-shaped file: magic, `body`, a `FileMetaData` footer (version 1, `num_rows` `rows`), its length,
/// magic.
fn parquet(rows: u64, body: &[u8]) -> Vec<u8> {
    let mut footer = vec![0x15, 0x02, 0x26]; // field 1 i32 = 1; field 3 i64
    varint(rows << 1, &mut footer);
    footer.push(0x00);
    let mut out = b"PAR1".to_vec();
    out.extend_from_slice(body);
    out.extend_from_slice(&footer);
    out.extend_from_slice(&u32::try_from(footer.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(b"PAR1");
    out
}

/// One file per table (`part-0.parquet`, rows = 10 × its position + 1), lineitem with a second file.
fn full(dir: &Path) -> Result<(), Box<dyn Error>> {
    for (i, table) in tpch::TABLES.iter().enumerate() {
        let folder = dir.join(table.name);
        fs::create_dir_all(&folder)?;
        let rows = 10 * u64::try_from(i)? + 1;
        fs::write(
            folder.join("part-0.parquet"),
            parquet(rows, table.name.as_bytes()),
        )?;
    }
    fs::write(dir.join("lineitem/part-1.parquet"), parquet(600_000, b"x"))?;
    fs::write(dir.join("lineitem/notes.txt"), b"not data")?;
    fs::write(dir.join("lineitem/.hidden.parquet"), b"not data")?;
    Ok(())
}

#[tokio::test]
async fn open_reads_each_files_rows_from_its_footer() -> Result<(), Box<dyn Error>> {
    let dir = Folder::new()?;
    full(&dir.0)?;
    let bundle = DirBundle::open(&dir.0, Arc::new(Store::default())).map_err(|e| e.clone())?;
    let position = tpch::TABLES
        .iter()
        .position(|t| t.name == "lineitem")
        .ok_or("no lineitem")?;
    let rows = 10 * u64::try_from(position)? + 1;
    assert_eq!(
        bundle.files("lineitem"),
        vec![
            BundleFile {
                name: "part-0.parquet".to_owned(),
                size: u64::try_from(parquet(rows, b"lineitem").len())?,
                rows,
            },
            BundleFile {
                name: "part-1.parquet".to_owned(),
                size: u64::try_from(parquet(600_000, b"x").len())?,
                rows: 600_000,
            },
        ]
    );
    assert_eq!(bundle.files("region")[0].rows, 1);
    assert!(bundle.files("nope").is_empty());
    Ok(())
}

#[tokio::test]
async fn open_refuses_a_missing_table_or_a_file_that_is_not_parquet() -> Result<(), Box<dyn Error>>
{
    let store: Arc<dyn ObjectWrites> = Arc::new(Store::default());

    let dir = Folder::new()?;
    full(&dir.0)?;
    fs::remove_dir_all(dir.0.join("nation"))?;
    let err = DirBundle::open(&dir.0, Arc::clone(&store))
        .err()
        .ok_or("opened")?;
    assert!(err.contains("nation"), "{err}");

    let dir = Folder::new()?;
    full(&dir.0)?;
    for file in fs::read_dir(dir.0.join("orders"))? {
        fs::remove_file(file?.path())?;
    }
    let err = DirBundle::open(&dir.0, Arc::clone(&store))
        .err()
        .ok_or("opened")?;
    assert!(err.contains("no .parquet file"), "{err}");

    let dir = Folder::new()?;
    full(&dir.0)?;
    fs::write(dir.0.join("part/part-0.parquet"), b"PAR1 truncated")?;
    let err = DirBundle::open(&dir.0, Arc::clone(&store))
        .err()
        .ok_or("opened")?;
    assert!(err.contains("magic"), "{err}");

    let dir = Folder::new()?;
    full(&dir.0)?;
    let mut headless = parquet(1, b"");
    headless[..4].copy_from_slice(b"PARX");
    fs::write(dir.0.join("part/part-0.parquet"), headless)?;
    let err = DirBundle::open(&dir.0, Arc::clone(&store))
        .err()
        .ok_or("opened")?;
    assert!(err.contains("start with Parquet's magic"), "{err}");

    let dir = Folder::new()?;
    full(&dir.0)?;
    let mut long = parquet(1, b"");
    let at = long.len() - 8;
    long[at..at + 4].copy_from_slice(&999_u32.to_le_bytes());
    fs::write(dir.0.join("part/part-0.parquet"), long)?;
    let err = DirBundle::open(&dir.0, store).err().ok_or("opened")?;
    assert!(err.contains("footer of 999 bytes"), "{err}");
    Ok(())
}

#[tokio::test]
async fn copy_writes_a_listed_file_once_and_reads_nothing_else() -> Result<(), Box<dyn Error>> {
    let dir = Folder::new()?;
    full(&dir.0)?;
    let store = Arc::new(Store::default());
    let writes: Arc<dyn ObjectWrites> = Arc::clone(&store) as Arc<dyn ObjectWrites>;
    let bundle = DirBundle::open(&dir.0, writes).map_err(|e| e.clone())?;
    let to = "s3://bucket/ws/t/data/part-0.parquet";

    bundle.copy("region", "part-0.parquet", to).await?;
    let written = store.0.lock().map_err(|e| e.to_string())?.get(to).cloned();
    assert_eq!(written, Some(parquet(1, b"region")));

    let again = bundle.copy("region", "part-0.parquet", to).await;
    assert!(again.is_err_and(|e| e.contains("exists")));

    for (table, name) in [
        ("region", "../nation/part-0.parquet"),
        ("lineitem", "notes.txt"),
        ("lineitem", ".hidden.parquet"),
        ("nope", "part-0.parquet"),
    ] {
        let err = bundle.copy(table, name, "s3://bucket/other").await;
        assert!(err.is_err_and(|e| e.contains("has no")), "{table}/{name}");
    }
    assert_eq!(store.0.lock().map_err(|e| e.to_string())?.len(), 1);

    // A file that changed after open is refused: the manifest would state the size listed then.
    fs::write(
        dir.0.join("nation/part-0.parquet"),
        parquet(1, b"a longer nation"),
    )?;
    let err = bundle
        .copy(
            "nation",
            "part-0.parquet",
            "s3://bucket/ws/t/data/n.parquet",
        )
        .await;
    assert!(err.is_err_and(|e| e.contains("listed at open")));
    Ok(())
}
