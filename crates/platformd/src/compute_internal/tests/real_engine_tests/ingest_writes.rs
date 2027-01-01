// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An ingest task's writes on a real engine: the rows of a file take the place of the table's, once for each key.

use std::error::Error;
use std::sync::Arc;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_catalog::table_loads::ingest::{
    File, Ingest, Place, Target, Who, Write, fresh, onto, preview,
};
use krishiv_platform_catalog::table_loads::request::{FileFormat, LoadEncoding};
use krishiv_platform_catalog::table_loads::runner::EngineSource;
use krishiv_platform_computes::statement_api::{load_page, load_place_by_id};
use serde_json::json;
use uuid::Uuid;

use super::load_route::{OneFile, member_runs, statements};
use super::writes::succeeds;
use super::{Lab, TestResult};
use crate::managed::{ManagedCommits, StorageRoot};
use crate::mounts::iceberg_state;
use crate::table_loads::Seat;

const CSV: FileFormat = FileFormat::Csv {
    header: true,
    separator: ',',
    encoding: LoadEncoding::Utf8,
    multi_line: false,
};

/// Writes `text` over the rows of `lab.n.people` under `key`, making the table when there is none; answers the table
/// after it.
async fn write(lab: &Lab, text: &'static str, key: &str) -> Result<Target, Box<dyn Error>> {
    let store = lab.db.store.clone();
    let root = StorageRoot::parse(&format!("file://{}", lab.lake.display()))?;
    let state = iceberg_state(store.clone(), Arc::new(ManagedCommits::in_folder(&root)?));
    let ingest = Ingest::new(state, Some(Arc::new(OneFile(lab.lake.clone(), text))));
    let api = statements(lab)?;
    let who = Who {
        caller: Caller {
            org_id: lab.org,
            principal_id: lab.asha,
        },
        workspace_id: lab.ws,
        support_id: "test".to_owned(),
    };
    let place = Place {
        catalog: "lab".to_owned(),
        schema: "n".to_owned(),
        table: "people".to_owned(),
    };
    let mut tx = store.workspace(lab.org, lab.ws).await?;
    let compute: Uuid = sqlx::query_scalar("SELECT id FROM computes WHERE name_key = 'c1'")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    let seat = || async {
        load_place_by_id(&api, &who.caller, &Recorder::default(), lab.ws, compute)
            .await
            .map_err(|HttpError(e)| e)
    };

    let id = Uuid::now_v7();
    let file = File {
        volume: Uuid::now_v7(),
        path: "people.csv",
        version: "s1",
        format: &CSV,
    };
    let source = EngineSource::File {
        path: ingest.bring(&who, id, &file).await?,
        format: CSV,
    };
    let at = seat().await?;
    let (owner, read) = (at.owner.clone(), Uuid::now_v7());
    let boxed = Box::new(Seat {
        api: api.clone(),
        place: at,
    });
    preview(boxed, read, source.clone()).await?;
    let page = load_page(&api, &owner, read, None)
        .await
        .map_err(|HttpError(e)| e)?;
    let columns: Vec<(String, String)> = page
        .columns
        .into_iter()
        .map(|column| (column.name, column.type_name))
        .collect();
    if ingest.target(&who, &place).await?.is_none() {
        ingest.create(&who, &place, fresh(&columns)?).await?;
    }
    let target = ingest.target(&who, &place).await?.ok_or("no table")?;
    let to = onto(&target, &columns)?;
    let order = Write {
        id,
        source: &source,
        target: &target,
        columns: &to,
        key,
        replace: true,
    };
    let boxed = Box::new(Seat {
        api: api.clone(),
        place: seat().await?,
    });
    ingest
        .write(&who, boxed, &order)
        .await
        .map_err(|e| format!("{e:?}\n{}", lab.log()))?;
    Ok(ingest.target(&who, &place).await?.ok_or("no table")?)
}

fn commits(table: &Target, key: &str) -> usize {
    let keys = table.snapshots.iter().filter_map(|s| s.key.as_deref());
    keys.filter(|k| *k == key).count()
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.3.2 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_file_takes_the_place_of_the_rows_once_for_each_key() -> TestResult {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &json!({"namespace": ["n"]}))
        .await?;
    member_runs(&lab).await?;

    let table = write(&lab, "a,b\n1,x\n2,y\n", "load-1").await?;
    assert_eq!(commits(&table, "load-1"), 1, "{table:?}");
    let text = "SELECT assert_true(count(*) = 2 AND min(b) = 'x') FROM lab.n.people";
    succeeds(&lab, lab.asha, text).await?;

    let table = write(&lab, "a,b\n3,z\n", "load-2").await?;
    assert_eq!(commits(&table, "load-2"), 1, "{table:?}");
    let text = "SELECT assert_true(count(*) = 1 AND min(b) = 'z') FROM lab.n.people";
    succeeds(&lab, lab.asha, text).await?;

    // The same key again, as after a lost answer: the table takes it once.
    let table = write(&lab, "a,b\n3,z\n", "load-2").await?;
    assert_eq!(commits(&table, "load-2"), 1, "{table:?}");
    succeeds(&lab, lab.asha, text).await
}
