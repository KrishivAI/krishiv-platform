// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! J17 Recover and branch: a person drops a table and gets it back, then branches a large table for an experiment
//! without copying it. Steps 1, 3 and 4 run over the public API. Step 2 needs an engine, step 5 the purge of
//! a managed table's folder, steps 6 to 11 zero-copy branches (CR-2), the CLI and the catalog UI. Checkpoint: Sat 01-16.

use axum::http::{Method, StatusCode};
use krishiv_platform_catalog::iceberg::store::{Writer, create_managed_catalog};
use serde_json::{Value, json};
use uuid::Uuid;

use super::common::{Install, Step, pending};

/// A table's row in the catalog of an install, and the schema it is in.
struct Table<'a> {
    install: &'a Install,
    schema: Uuid,
    id: Uuid,
}

impl<'a> Table<'a> {
    /// `main.s.orders` of `install`: the catalog's row, with no data behind it.
    async fn orders(install: &'a Install) -> Result<Self, Box<dyn std::error::Error>> {
        let writer = Writer {
            org_id: install.org,
            workspace_id: install.workspace,
            principal: install.person,
        };
        let schema = Uuid::new_v4();
        let mut tx = install
            .db
            .store
            .workspace(install.org, install.workspace)
            .await?;
        let catalog = create_managed_catalog(&mut tx, writer, "main").await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
        )
        .bind(install.org)
        .bind(install.workspace)
        .bind(schema)
        .bind(catalog.id)
        .bind(install.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut table = Self {
            install,
            schema,
            id: Uuid::nil(),
        };
        table.id = table.add_orders().await?;
        Ok(table)
    }

    /// A new table named `orders` in the schema, and its id.
    async fn add_orders(&self) -> Result<Uuid, Box<dyn std::error::Error>> {
        let install = self.install;
        let id = Uuid::new_v4();
        let mut tx = install
            .db
            .store
            .workspace(install.org, install.workspace)
            .await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'table', 'relation', 'orders', 'orders', $5, $5)",
        )
        .bind(install.org)
        .bind(install.workspace)
        .bind(id)
        .bind(self.schema)
        .bind(install.person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// `method` on `…/{what}` of the workspace, and the answer once it is `status`.
    async fn ask(
        &self,
        method: Method,
        what: &str,
        body: Option<&Value>,
        status: StatusCode,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let path = format!("/api/v1/w/{}/{what}", self.install.ws);
        self.install
            .console(method, &path, body, None)
            .await?
            .expect(status)
    }

    /// Drops the table.
    async fn drop_it(&self) -> Step {
        let what = format!("objects/{}", self.id);
        let dropped = self
            .ask(Method::DELETE, &what, None, StatusCode::OK)
            .await?;
        assert_eq!(dropped["full_name"], "main.s.orders", "{dropped}");
        assert_eq!(dropped["in_trash"], true, "{dropped}");
        Ok(())
    }

    /// `:undrop` or `:purge` of the table.
    async fn act(
        &self,
        action: &str,
        body: &Value,
        status: StatusCode,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let what = format!("objects/{}:{action}", self.id);
        self.ask(Method::POST, &what, Some(body), status).await
    }

    /// The dropped tables the workspace lists.
    async fn dropped(&self) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let page = self
            .ask(Method::GET, "dropped?kind=table", None, StatusCode::OK)
            .await?;
        Ok(page["items"]
            .as_array()
            .ok_or("a page has its items")?
            .clone())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s01_a_dropped_table_is_listed_as_dropped_with_its_id() -> Step {
    let install = Install::start().await?;
    let table = Table::orders(&install).await?;
    assert!(table.dropped().await?.is_empty());

    table.drop_it().await?;
    let listed = table.dropped().await?;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let id = listed[0]["id"]
        .as_str()
        .ok_or("a dropped table has its id")?;
    assert!(!id.is_empty());
    assert_eq!(listed[0]["name"], "main.s.orders", "{listed:?}");
    assert_eq!(listed[0]["dropped_by_name"], "Asha Rao", "{listed:?}");
    assert_eq!(listed[0]["name_taken"], false, "{listed:?}");
    install.stop().await
}

// Bringing back the grants is checked in step 3. Reading the rows back needs an engine.
#[test]
#[ignore = "needs a running engine in the journey stack: the rows are read back after UNDROP"]
fn s02_undrop_with_the_id_brings_back_data_and_grants() -> Step {
    pending(
        "the engine in the journey stack",
        "a table with rows and a grant is dropped; UNDROP ... WITH ID; the rows and the grant are back",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s03_undrop_onto_a_name_that_was_reused_is_refused_naming_the_conflict() -> Step {
    let install = Install::start().await?;
    let table = Table::orders(&install).await?;
    let (reader, _) = install.service_principal("nightly-reader").await?;
    let grant = json!({
        "grantee": reader, "object": format!("table/{}", table.id), "verbs": ["READ"],
    });
    table
        .ask(Method::POST, "grants", Some(&grant), StatusCode::OK)
        .await?;
    table.drop_it().await?;
    table.add_orders().await?;

    let refused = table
        .act("undrop", &json!({}), StatusCode::CONFLICT)
        .await?;
    assert_eq!(refused["error"]["code"], "conflict", "{refused}");
    assert_eq!(
        refused["error"]["message"], "A live securable has this name.",
        "{refused}"
    );
    assert!(
        refused["error"]["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("as_name")),
        "the refusal says how to go on: {refused}"
    );
    // Nothing changed: it is still in the trash, and its name is shown as taken.
    let listed = table.dropped().await?;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["name_taken"], true, "{listed:?}");

    // Under another name it comes back with its grant.
    let back = table
        .act(
            "undrop",
            &json!({ "as_name": "orders_old" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(back["full_name"], "main.s.orders_old", "{back}");
    assert_eq!(back["grants"], 1, "{back}");
    assert!(table.dropped().await?.is_empty());
    install.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s04_purge_removes_the_table_for_good_and_the_audit_says_who() -> Step {
    let install = Install::start().await?;
    let table = Table::orders(&install).await?;
    table.drop_it().await?;
    table.act("purge", &json!({}), StatusCode::ACCEPTED).await?;
    assert!(table.dropped().await?.is_empty());
    let gone = table
        .act("undrop", &json!({}), StatusCode::NOT_FOUND)
        .await?;
    assert_eq!(gone["error"]["code"], "not_found", "{gone}");

    let purges = table
        .ask(
            Method::GET,
            "audit?action=object.purge",
            None,
            StatusCode::OK,
        )
        .await?;
    let purges = purges["items"].as_array().ok_or("a page has its items")?;
    assert_eq!(purges.len(), 1, "{purges:?}");
    assert_eq!(purges[0]["outcome"], "allowed", "{purges:?}");
    assert!(
        purges[0]["principal"].to_string().contains("Asha Rao"),
        "the record names who purged it: {purges:?}"
    );
    install.stop().await
}

#[test]
#[ignore = "the sweeper of `platformd serve` does not purge a managed table's folder yet (#309 adds it)"]
fn s05_the_sweeper_purges_a_dropped_table_after_its_retention() -> Step {
    pending(
        "the folder purge in the trash sweeper",
        "with the retention at 1 s the sweeper purges the table and its objects leave the bucket",
    )
}

#[test]
#[ignore = "CR-2: zero-copy table branches"]
fn s06_a_branch_of_a_large_table_is_created_in_under_five_seconds() -> Step {
    pending(
        "CR-2",
        "branch a table (size from KRISHIV_JOURNEY_BRANCH_TABLE_BYTES, small by default); the call returns in under 5 s; storage in the bucket grows by metadata only",
    )
}

#[test]
#[ignore = "CR-2: writes on a branch"]
fn s07_a_write_on_the_branch_leaves_the_main_table_untouched() -> Step {
    pending(
        "CR-2",
        "INSERT into the branch; main reads the old rows; storage grew by the written bytes only",
    )
}

#[test]
#[ignore = "cli branches: branch-backed dev and test"]
fn s08_dev_and_test_run_on_a_branch_the_catalog_shows() -> Step {
    pending(
        "cli branches",
        "krishiv dev and krishiv test on a project work on a branch; the catalog lists it with its base and main is unchanged",
    )
}

#[test]
#[ignore = "PG-1: Recently deleted (UNDROP)"]
fn s09_the_catalog_page_lists_a_dropped_table_and_restores_it() -> Step {
    pending(
        "PG-1",
        "Recently deleted lists the dropped table with Restore; Restore brings it back",
    )
}

#[test]
#[ignore = "ui-catalog: the branch pages (T13, after CR-2)"]
fn s10_the_catalog_page_shows_a_branch_and_its_base() -> Step {
    pending(
        "T13 branch pages",
        "the catalog page lists a branch with its base",
    )
}

#[test]
#[ignore = "CR-2: deleting a branch"]
fn s11_deleting_a_branch_frees_what_only_it_wrote() -> Step {
    pending(
        "CR-2",
        "delete the branch; its own objects leave the bucket, the shared ones stay, main reads the same",
    )
}
