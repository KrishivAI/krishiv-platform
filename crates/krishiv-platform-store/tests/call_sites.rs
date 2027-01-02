// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The call-site lists (the note's rule 1.1.3): every use of the two cross-organization entry points, and every
//! unchecked SQL string (`AssertSqlSafe`), outside test code, is a line of a list here. A new one fails this test
//! until it is added, so it is seen in review.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

/// `(file relative to the repository root, what it calls)`. Library and binary code only; tests are not listed.
const ALLOWED: &[(&str, &str)] = &[
    // The secrets' store as the cross-organization role, which may change an organization key's state and move a
    // data key to another version but reads no value: rotation and retirement, the start check of the install's
    // roots, and the housekeeping that finds what is still under an old key. Each write names its organization.
    (
        "crates/krishiv-platform-secrets/src/keys.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-secrets/src/checks.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-secrets/src/rewrap.rs",
        ".cross_organization()",
    ),
    // The daily partition work reads whether the install is held after a restore, a row of no organization, before
    // it drops a day.
    (
        "crates/krishiv-platform-store/src/records/partitions.rs",
        ".cross_organization()",
    ),
    // The backup: the schedule's one fixed query with `FOR UPDATE` after it; the health part's fixed text with the
    // crate's constants in it; and the row count of each table, whose name the server itself quoted.
    ("crates/platformd/src/backup/routes.rs", "AssertSqlSafe"),
    ("crates/platformd/src/backup/health.rs", "AssertSqlSafe"),
    ("crates/platformd/src/backup/dump.rs", "AssertSqlSafe"),
    // `platformd doctor` reads `schema_compat`, the one row that belongs to no organization, in a transaction
    // it rolls back (CLI-n).
    (
        "crates/krishiv-platform-store/src/doctor.rs",
        ".cross_organization()",
    ),
    // The housekeeping loop crosses organizations by design (TN1-4): its claims, fenced steps and
    // registration run as the cross-organization role.
    (
        "crates/krishiv-platform-store/src/queue/housekeeping.rs",
        ".cross_organization()",
    ),
    // The relay takes and renews its one lease as the cross-organization role, and stamps positions as the
    // position role (API1-2); it reads no row's content.
    (
        "crates/krishiv-platform-store/src/outbox/relay.rs",
        ".cross_organization()",
    ),
    // The replication slots whose drop is due, and those whose reading is: three ids a row, no name and no position;
    // each is then locked and worked on in its own workspace's transaction.
    (
        "crates/krishiv-platform-catalog/src/slots/life.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-catalog/src/slots/monitor.rs",
        ".cross_organization()",
    ),
    // At the start, the table loads a stopped process left open are found in every organization; each is then ended in
    // its own workspace.
    (
        "crates/krishiv-platform-catalog/src/table_loads/recover.rs",
        ".cross_organization()",
    ),
    // A data plane that asks for a connection's task names no organization: the oldest waiting tasks, and the task an
    // instance has claimed, are found by id in every organization, and whether there is one organization only is
    // counted. Each task is then read and ended in its own workspace.
    (
        "crates/krishiv-platform-catalog/src/connections/tasks.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-store/src/outbox/relay.rs",
        ".position()",
    ),
    // The query history list builds its statement from fixed fragments per filter; every value the caller gives is
    // a `$n` placeholder bound by `Sql::fetch`, never text in the statement (AU-T3, audit section 12).
    (
        "crates/krishiv-platform-records/src/queries.rs",
        "AssertSqlSafe",
    ),
    // The pipeline reads are built from fixed column lists and fixed fragments per filter; every value the caller
    // gives is a bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/pipelines.rs",
        "AssertSqlSafe",
    ),
    // The check before a pipeline starts again after a restore holds the constant condition `MEMBER_MAY_RUN`; the
    // pipeline's id is a bound `$1`, never statement text.
    (
        "crates/krishiv-platform-store/src/restore/pipelines.rs",
        "AssertSqlSafe",
    ),
    // The deploy of a pipeline and its settling read a version through a constant column list or a constant `SELECT`;
    // the ids are bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/deploy.rs",
        "AssertSqlSafe",
    ),
    (
        "crates/krishiv-platform-pipelines/src/settle.rs",
        "AssertSqlSafe",
    ),
    // The event triggers' reads of the outbox are built from the constant conditions `MATCHING` and `DUE` and the
    // constant batch size; the ids and positions are bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/feed.rs",
        "AssertSqlSafe",
    ),
    (
        "crates/krishiv-platform-pipelines/src/triggers.rs",
        "AssertSqlSafe",
    ),
    // The jobs among a list of ids leave out those that belong to a pipeline: the constant condition `OF_THE_USER`;
    // the ids are bound `$n`, never statement text.
    (
        "crates/krishiv-platform-jobs/src/granted.rs",
        "AssertSqlSafe",
    ),
    // The runs of a pipeline are read through a constant column list and fixed conditions; every id and place in a
    // list is a bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/advance.rs",
        "AssertSqlSafe",
    ),
    (
        "crates/krishiv-platform-pipelines/src/runs.rs",
        "AssertSqlSafe",
    ),
    // The streams of a source's changes are read through a constant `SELECT` and fixed conditions; every id, filter and
    // place in a list is a bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/streams.rs",
        "AssertSqlSafe",
    ),
    (
        "crates/krishiv-platform-pipelines/src/stream_pages.rs",
        "AssertSqlSafe",
    ),
    // The refreshes of a dataset are read through a constant `SELECT` and fixed conditions; every id, time and limit is
    // a bound `$n`, never statement text.
    (
        "crates/krishiv-platform-pipelines/src/dataset_pages.rs",
        "AssertSqlSafe",
    ),
    // What a pipeline run asks about the members of its compute: a constant expression for the time a member was
    // made; the ids are bound `$n`, never statement text.
    ("crates/platformd/src/pipeline_runs.rs", "AssertSqlSafe"),
    // The job and run routes build their reads from fixed column lists and fixed fragments per filter (a
    // lock suffix, an owner condition, a cursor); every value the caller gives is a bound `$n`, never statement text.
    ("crates/krishiv-platform-jobs/src/jobs.rs", "AssertSqlSafe"),
    ("crates/krishiv-platform-jobs/src/runs.rs", "AssertSqlSafe"),
    // The tasks of many runs: its texts join the fixed owner condition and the fixed attempt columns; the run ids,
    // the caller and the granted jobs are bound.
    (
        "crates/krishiv-platform-jobs/src/run_tasks.rs",
        "AssertSqlSafe",
    ),
    // `repair.rs`: the states of an active run, a constant of the crate.
    (
        "crates/krishiv-platform-jobs/src/repair.rs",
        "AssertSqlSafe",
    ),
    // The jobs Trigger loop fires the due triggers of every organization: it reads
    // them with no holder set and writes each fire under its holder's settings. Its unchecked texts differ only by
    // the fixed list of active states.
    (
        "crates/krishiv-platform-jobs/src/trigger.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-jobs/src/trigger.rs",
        "AssertSqlSafe",
    ),
    // Who may read a watched volume: the dynamic texts join a constant and a constant.
    ("crates/platformd/src/job_volumes.rs", "AssertSqlSafe"),
    // The advice on compute sizes reads `query_history` in its caller's workspace transaction: the text holds the two
    // constant conditions `USAGE` and `MEASURED`, and every value is bound.
    (
        "crates/krishiv-platform-cost/src/size_advice.rs",
        "AssertSqlSafe",
    ),
    // The jobs event triggers: the search for triggers with an event to read, over every organization. The
    // dynamic texts join constants only.
    (
        "crates/krishiv-platform-jobs/src/feed.rs",
        ".cross_organization()",
    ),
    ("crates/krishiv-platform-jobs/src/feed.rs", "AssertSqlSafe"),
    // The jobs backfill pass finds the unfinished backfills of every organization and advances each under its
    // tenant's settings.
    (
        "crates/krishiv-platform-jobs/src/backfill/advance.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-jobs/src/backfill/advance.rs",
        "AssertSqlSafe",
    ),
    (
        "crates/krishiv-platform-jobs/src/backfill.rs",
        "AssertSqlSafe",
    ),
    // The jobs Dispatch loop finds the ready attempts of every organization with no
    // holder set and claims them under their holder's settings. Its unchecked texts share one fixed fragment.
    (
        "crates/krishiv-platform-jobs/src/dispatch.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-jobs/src/dispatch.rs",
        "AssertSqlSafe",
    ),
    // The statement token exchange (C-6) is called by a member with no organization in hand: the verified assertion
    // names the statement, whose row tells the organization, so the row is read and the record written in it as the
    // cross-organization role.
    (
        "crates/platformd/src/statement_exchange.rs",
        ".cross_organization()",
    ),
    // Which program certificates a member's engine takes, read by the member's id before a call to it, and the start's
    // list of the live members without a record: both span every organization and only read.
    (
        "crates/platformd/src/admin_trust.rs",
        ".cross_organization()",
    ),
    // The jobs Reaper finds the lapsed leases of every organization with no holder set and takes them over under their
    // holder's settings.
    (
        "crates/krishiv-platform-jobs/src/reaper.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-jobs/src/scheduler.rs",
        ".cross_organization()",
    ),
    // The jobs Sweeper finds the runs past their timeout and the session closes still owed of every organization with no
    // holder set, and writes each under its holder's settings (the jobs specification, section 3).
    (
        "crates/krishiv-platform-jobs/src/sweeper.rs",
        ".cross_organization()",
    ),
    // The jobs metric of waiting runs: one number per wait reason over every organization, no tenant's row or id
    // (the jobs specification, section 14). It writes nothing.
    (
        "crates/krishiv-platform-jobs/src/metrics.rs",
        ".cross_organization()",
    ),
    // The sandbox manager's loop, admission and orphan sweep (NB1-2): they find the rows of every organization, set a
    // row's holder before they write it, and hand no row to a caller.
    (
        "crates/krishiv-platform-sandboxes/src/store.rs",
        ".cross_organization()",
    ),
    // The sandbox manager's reader of the outbox: the events that take a right away and the sandboxes of a principal
    // that is gone, in every organization, with no holder set. It writes nothing (NB1-4).
    (
        "crates/krishiv-platform-sandboxes/src/events.rs",
        ".cross_organization()",
    ),
    // The records ingest (AU-T2, audit section 3 and section 4 row `query_live`): one batch per cross-organization
    // transaction with the member's holder set first; its statements are built from fixed column names (the
    // `Columns` lists in the file, never a caller's text), every value is a bound `$n` or the `$1`/`$6` record.
    (
        "crates/krishiv-platform-records/src/write.rs",
        ".cross_organization()",
    ),
    (
        "crates/krishiv-platform-records/src/write.rs",
        "AssertSqlSafe",
    ),
    // A compute's report: the token names the organization, so no caller's scope exists yet. The write is bound to
    // the token's own organization, workspace and compute, and both the compute and the token are read again under
    // their locks before a row is written; a refusal rolls back.
    (
        "crates/krishiv-platform-records/src/report.rs",
        ".cross_organization()",
    ),
    // The day's audit records of one organization: `DECLARE CURSOR` takes no bound value, so the text holds fixed
    // table and column names, the ids as `Uuid` and the days as `Date`, never a caller's text.
    (
        "crates/krishiv-platform-records/src/digests.rs",
        "AssertSqlSafe",
    ),
    // A quota row's read: a constant, with ` FOR UPDATE` or nothing at its end; the values are bound `$n`.
    (
        "crates/krishiv-platform-tenancy/src/workspace_quotas.rs",
        "AssertSqlSafe",
    ),
    // The ingest window's oldest `query_history` partition (AU-T2): one read of the catalog (`pg_inherits`), no
    // row of any organization, rolled back.
    (
        "crates/krishiv-platform-records/src/serve.rs",
        ".cross_organization()",
    ),
    // The installation's audit records: of no organization, and readable by the cross-organization role alone.
    // One `SELECT` of `install_audit_records`, after one of the install's organization id: only that organization's
    // admins get an answer. Only a self-hosted `serve` mounts the route.
    (
        "crates/krishiv-platform-records/src/audit.rs",
        ".cross_organization()",
    ),
    // The view lineage loop's list of the due views of every organization (LI-1e): ids only, limited; each claim and
    // write opens the view's own workspace. Its start registers the loop as a writer of lineage, an install-wide row.
    (
        "crates/krishiv-platform-records/src/view_lineage.rs",
        ".cross_organization()",
    ),
    // The webhook sender reads every `active` endpoint and its workspace's events; each of its writes sets that
    // endpoint's workspace as the holder first (`webhooks.rs`, `api.md` section 8a).
    (
        "crates/platformd/src/webhook_sender.rs",
        ".cross_organization()",
    ),
    // Test code only: the unit tests of the run-log retention step open the transaction the housekeeping loop hands the
    // step in production. The step itself (`retention.rs`) opens none.
    (
        "crates/platformd/src/task_logs/tests.rs",
        ".cross_organization()",
    ),
    // The owned-kinds reads and moves (ID1-5) build their statements from an `OwnedKind`'s table, kind, owner,
    // touch and live text, `&'static str` constants the modules register at compile time (catalog's and computes'
    // `OWNED_KINDS`); every value is a `$n` placeholder, never text in the statement.
    (
        "crates/krishiv-platform-store/src/owned.rs",
        "AssertSqlSafe",
    ),
    // The access requests' routes build their statements from the file's column list and fixed fragments (a lock
    // suffix, a cursor's condition); every value the caller gives is a bound `$n`, never statement text.
    (
        "crates/krishiv-platform-access/src/access_request_routes.rs",
        "AssertSqlSafe",
    ),
    // `platformd serve`'s `/readyz` reads the install-wide schema compatibility row on each probe, a row granted
    // to the cross-organization role; it reads no tenant row and writes nothing.
    (
        "crates/platformd/src/serve/probe.rs",
        ".cross_organization()",
    ),
    // `platformd serve` reads or makes the install-wide actor key of product events once, at start: one secret
    // that belongs to no organization, read in a transaction of the cross-organization role; no tenant row.
    (
        "crates/platformd/src/serve/events.rs",
        ".cross_organization()",
    ),
    // `platformd purge held | release` counts the dropped tables and volumes of the whole install that the safety stop
    // holds, and writes the install-wide setting that releases them; it changes no tenant row.
    (
        "crates/platformd/src/purge_release.rs",
        ".cross_organization()",
    ),
    // `platformd init` writes the install identity and the one setup or recover link (TN0-2, ID1-1): install-wide
    // rows, before any organization holds a session. It reads `organizations` with no holder set and writes no
    // tenant row.
    ("crates/platformd/src/init.rs", ".cross_organization()"),
    // `platformd admin program-secret list|remove` (KB1-d3): a program's bootstrap secret belongs to the install, kept
    // as a hash in `install_settings`; no organization owns it and only the operator's command line reaches it.
    (
        "crates/platformd/src/program_secret.rs",
        ".cross_organization()",
    ),
    // `platformd serve` puts the `platform` signer's set of public keys through the definer function
    // `signing_keys_put_set` (J6-A2, ID1-g); install-wide, it reads no tenant row.
    (
        "crates/platformd/src/signer_keys.rs",
        ".cross_organization()",
    ),
    // `platformd serve`'s compute loop gives the install's admission row the settings file's bounds on start
    // (`start_limits`); install-wide, it reads no tenant row.
    (
        "crates/platformd/src/compute_loop.rs",
        ".cross_organization()",
    ),
    // The day partitions' calls run as the housekeeping role, which may execute the three partition functions
    // only (AU-T8).
    (
        "crates/krishiv-platform-store/src/records/partitions.rs",
        ".partition_housekeeping()",
    ),
    // The computes' reconcile loop crosses organizations by design (computes.md section 6.1, CM-T4): it scans the
    // due claims with no holder set and claims and writes each compute under that compute's settings.
    (
        "crates/krishiv-platform-computes/src/claims.rs",
        ".cross_organization()",
    ),
    // The sweep of pipeline deploys lists the pipelines with a live version or a deploy that stopped, in every
    // organization: three ids a row, no content; each is then settled in its own workspace's transaction.
    (
        "crates/krishiv-platform-pipelines/src/sweeper.rs",
        ".cross_organization()",
    ),
    // The supervisor of continuous pipelines lists those that nobody carries on, in every organization: three ids a
    // row, no content; each is then claimed and carried on in its own workspace's transactions.
    (
        "crates/krishiv-platform-pipelines/src/supervisor.rs",
        ".cross_organization()",
    ),
    // The trim of pipeline runs and their events finds the workspaces with any over 30 days old, in every organization:
    // two ids a row, no content; they are removed in each workspace's own transaction.
    (
        "crates/krishiv-platform-pipelines/src/events.rs",
        ".cross_organization()",
    ),
    // The pass over the pipeline triggers lists those that are due in every organization: four ids a row, no content;
    // each is then fired in its own workspace's transaction.
    (
        "crates/krishiv-platform-pipelines/src/triggers.rs",
        ".cross_organization()",
    ),
    // The sweep of pipeline runs whose job run is over lists the open runs of every organization: three ids a row, no
    // content; each is then ended in its own workspace's transaction.
    (
        "crates/krishiv-platform-pipelines/src/left.rs",
        ".cross_organization()",
    ),
    // The daily count of dataset use lists the workspaces that have datasets, in every organization: two ids a row, no
    // content; each is then counted in its own workspace's transaction.
    (
        "crates/krishiv-platform-pipelines/src/dataset_use.rs",
        ".cross_organization()",
    ),
    // The orphan sweep (computes.md section 6.7) finds the member rows of the objects a backend lists, in every
    // organization, with no holder set: ids, states and the compute's name. It frees a member's user and writes the
    // event under that compute's settings.
    (
        "crates/krishiv-platform-computes/src/orphans.rs",
        ".cross_organization()",
    ),
    // The sample sweep at start (AO1-5) lists the installs a stopped `platformd` left `installing` in every
    // organization: three ids a row, no content; each is then ended in its own workspace's transaction.
    (
        "crates/krishiv-platform-catalog/src/samples/sweep.rs",
        ".cross_organization()",
    ),
    // The default-catalog backfill lists, in every organization, the workspaces that lack a default catalog or a
    // hidden volume: two ids, the workspace's name and an owner's id a row, no content; each is then filled in its
    // own workspace's transaction.
    (
        "crates/krishiv-platform-catalog/src/defaults.rs",
        ".cross_organization()",
    ),
    // The copy loop (catalog.md section 5.4.2 step 3) claims its one queue row and lists the files with a pending
    // version in every organization: three ids a row, no content; each version is then run in its own workspace's
    // transactions.
    (
        "crates/krishiv-platform-catalog/src/volumes/copy_loop.rs",
        ".cross_organization()",
    ),
    // The personal-schema backfill (catalog.md section 4.2) lists the people of every organization who lack their
    // schema: three ids a row, no content; each is then made in its own workspace's
    // transaction.
    (
        "crates/krishiv-platform-catalog/src/personal.rs",
        ".cross_organization()",
    ),
    // The volumes' three sweeps claim their queue rows here. In the claim's transaction the upload sweep (catalog.md
    // section 5.4.3) lists the workspaces with an upload open past its handle, two ids a row, and the staging sweep
    // the live volumes, three ids a row: no content; each is then swept in its own transactions. The sweep of shared
    // results closes those whose copy stopped or whose time is over, deletes rows long ended, and lists the volumes
    // that hold shares, three ids a row: no title, no column.
    (
        "crates/krishiv-platform-catalog/src/volumes/sweep_lease.rs",
        ".cross_organization()",
    ),
    // `serve` reads or draws the install's key for the copy loop's marks (`install_settings`, one row of the install)
    // once, at start; no organization's data.
    (
        "crates/platformd/src/volume_files.rs",
        ".cross_organization()",
    ),
    // The router table's stream (router.md section 4.1): one table for the install, read with no holder set, so it
    // writes nothing.
    (
        "crates/krishiv-platform-computes/src/router_stream.rs",
        ".cross_organization()",
    ),
    // `platformd upgrade-check` lists, for the install's operator, the computes of every organization whose stored
    // limits wait for confirmation (T8 K2.1): ids, the name and the limits, read with no holder set and rolled back.
    (
        "crates/krishiv-platform-computes/src/stored_limits.rs",
        ".cross_organization()",
    ),
    // The same command's list of the computes set to an engine version the release does not have: ids, the name and
    // the setting, read with no holder set and rolled back.
    (
        "crates/krishiv-platform-computes/src/stored_engines.rs",
        ".cross_organization()",
    ),
    // The job computes not removed yet, of every organization: ids only, no content; each is then removed in its
    // own workspace's transaction (computes.md section 6.4).
    (
        "crates/krishiv-platform-computes/src/compute_api/job.rs",
        ".cross_organization()",
    ),
    // The query event collectors find a local member's organization and workspace from its id, install-wide, before
    // they write its events under that holder (OP1-e).
    (
        "crates/platformd/src/event_collectors.rs",
        ".cross_organization()",
    ),
    // The router's refusals and byte counts (router.md sections 6.2 and 7) name workspaces only: their organizations
    // are read with no holder set, two ids a row, and each record is written in its own workspace's transaction.
    (
        "crates/krishiv-platform-computes/src/router_records.rs",
        ".cross_organization()",
    ),
    // A module of tests only: it fills a test database's rows, in the workspace's own transaction, from literals and
    // ids that the test draws.
    (
        "crates/platformd/src/view_lineage/tests.rs",
        "AssertSqlSafe",
    ),
];

// The three entry points take no argument, so the empty parentheses of the method form tell `store.position()` from
// `iter.position(|x| ...)`, which would otherwise be listed as a call. The path forms are watched too.
const WATCHED: [(&str, &str); 7] = [
    (".cross_organization()", ".cross_organization()"),
    ("Store::cross_organization(", ".cross_organization()"),
    (".position()", ".position()"),
    ("Store::position(", ".position()"),
    (".partition_housekeeping()", ".partition_housekeeping()"),
    (
        "Store::partition_housekeeping(",
        ".partition_housekeeping()",
    ),
    ("AssertSqlSafe", "AssertSqlSafe"),
];

/// Library code of one file: the text before its `#[cfg(test)] mod tests` (inline, or `mod tests;` with its body in
/// `<name>/tests.rs`), which by convention is the file's tail.
/// A `#[cfg(test)]` on anything else would hide what follows it, so the file is refused instead.
fn library_code(relative: &str, text: &str) -> Result<String, String> {
    let Some(at) = text.find("#[cfg(test)]") else {
        return Ok(text.to_owned());
    };
    let refused = || {
        format!(
            "{relative}: a #[cfg(test)] other than the file's tail `mod tests`; move test code into it"
        )
    };
    let after = text[at + "#[cfg(test)]".len()..].trim_start();
    // An out-of-line `mod tests;` as the file's last item: its file is under `<name>/tests.rs` and scanned on its own.
    if after
        .strip_prefix("mod tests")
        .map(str::trim_start)
        .and_then(|b| b.strip_prefix(';'))
        .is_some_and(|rest| rest.trim().is_empty())
    {
        return Ok(text[..at].to_owned());
    }
    let Some(body) = after
        .strip_prefix("mod tests")
        .map(str::trim_start)
        .and_then(|b| b.strip_prefix('{'))
    else {
        return Err(refused());
    };
    // The module's closing brace, by depth: nothing but whitespace may follow it, or a production item after the
    // module would be dropped from the scan. A brace inside a string or comment of the module can only make the
    // end come early (refused) or never (refused), never hide code.
    let mut depth = 1_usize;
    let mut end = None;
    for (i, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    match end {
        Some(i) if body[i + 1..].trim().is_empty() => Ok(text[..at].to_owned()),
        _ => Err(refused()),
    }
}

/// Library and binary files of the workspace with their text, relative to the repository root; tests, benchmarks
/// and the test harness crate are left out.
fn library_files() -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files)?;
    let mut out = Vec::new();
    let mut refused = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file)?;
        let relative = file
            .strip_prefix(&root)?
            .to_string_lossy()
            .replace('\\', "/");
        match library_code(&relative, &text) {
            Ok(library) => out.push((relative, library)),
            Err(e) => refused.push(e),
        }
    }
    if !refused.is_empty() {
        return Err(refused.join("\n").into());
    }
    Ok(out)
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // Test code, benchmarks and the test harness crate are not shipped: they may use the entry points freely.
            if !matches!(
                name,
                "tests" | "benches" | "target" | "krishiv-platform-testkit"
            ) {
                rust_files(&path, out)?;
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[test]
fn library_code_ends_at_the_tail_test_module() {
    let tail = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\n";
    assert_eq!(library_code("f.rs", tail).as_deref(), Ok("fn a() {}\n"));
    assert_eq!(
        library_code("f.rs", "fn a() {}\n").as_deref(),
        Ok("fn a() {}\n")
    );
    assert_eq!(
        library_code("f.rs", "fn a() {}\n#[cfg(test)]\nmod tests;\n").as_deref(),
        Ok("fn a() {}\n")
    );
    for hidden in [
        "#[cfg(test)]\nuse x::y;\nfn a() { s.cross_organization() }\n",
        "fn a() {}\n#[cfg(test)]\nfn helper() {}\nfn b() {}\n",
        "fn a() {}\n#[cfg(test)]\nmod tests {}\nfn b() { s.cross_organization() }\n",
        "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\npub fn c() {}\n",
        "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {\n}\n",
        "fn a() {}\n#[cfg(test)]\nmod tests;\nfn b() {}\n",
        "#[cfg(test)]\nmod tests {}\n#[cfg(test)]\nmod more {}\n",
    ] {
        assert!(library_code("f.rs", hidden).is_err(), "{hidden:?} passed");
    }
}

#[test]
fn cross_organization_entry_points_and_unchecked_sql_are_listed() -> Result<(), Box<dyn Error>> {
    let mut found = Vec::new();
    for (relative, library) in library_files()? {
        for (pattern, what) in WATCHED {
            // The store's own definitions are not calls.
            if relative.ends_with("krishiv-platform-store/src/store.rs") && what != "AssertSqlSafe"
            {
                continue;
            }
            if library.contains(pattern) {
                found.push((relative.clone(), what));
            }
        }
    }
    found.dedup();
    let unlisted: Vec<_> = found
        .iter()
        .filter(|(file, what)| !ALLOWED.iter().any(|(f, w)| f == file && w == what))
        .collect();
    assert!(
        unlisted.is_empty(),
        "add these to ALLOWED, with a reason in review: {unlisted:?}"
    );
    Ok(())
}

/// An alert's statement runs as the alert's run-as principal, so only the evaluator, which asks first whether that
/// principal may still run, builds one (T12 DB1-c).
#[test]
fn only_the_evaluator_builds_an_alert_statement() -> Result<(), Box<dyn Error>> {
    let mut found: Vec<_> = library_files()?
        .into_iter()
        .filter(|(_, library)| library.contains("AlertStatement {"))
        .map(|(relative, _)| relative)
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            "crates/krishiv-platform-api/src/alert_statement.rs",
            "crates/krishiv-platform-dashboards/src/evaluator.rs",
        ]
    );
    Ok(())
}

/// The files outside the store crate that may build connection options, each with the one pattern it may use, as
/// [`ALLOWED`] lists them: `::connect(` also matches a `TcpStream::connect(`.
const ALLOWED_CONNECT: &[(&str, &str)] = &[
    // The backup worker is a program of its own beside `platformd serve`: it holds one connection as the
    // cross-organization role (`db.rs`), and `dump.rs` one as the backup role for the snapshot `pg_dump` reads.
    // `init.rs` and `worker.rs` call `Ledger::connect` of `db.rs`.
    ("crates/platformd/src/backup/db.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/dump.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/init.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/init.rs", "::connect("),
    ("crates/platformd/src/backup/worker.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/worker.rs", "::connect("),
    // `platformd restore`, a command run while `serve` is stopped: `load.rs` hands the owner's options to
    // `pg_restore` and opens one connection as the owner, and `restore.rs` opens the ledger through `db.rs`.
    ("crates/platformd/src/backup/load.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/restore.rs", "PgConnectOptions"),
    ("crates/platformd/src/backup/restore.rs", "::connect("),
    // `platformd serve`'s composition root parses the four database URL files into the `StoreConfig` it hands the
    // store (API1-5); it opens no connection and holds no pool.
    ("crates/platformd/src/serve/config.rs", "PgConnectOptions"),
    // The binary's composition root parses the database URL file into the `StoreConfig` it hands the store
    // (`platformd init`, ID1-1); it opens no connection and holds no pool.
    ("crates/platformd/src/config.rs", "PgConnectOptions"),
    // A Unix socket probe, no database: `bind_unix` refuses to take over a program socket that a running
    // `platformd` still answers (API1-5).
    ("crates/krishiv-platform-api/src/serve.rs", "::connect("),
    // The notebook relay asks `platformd` over its program Unix socket; no database.
    ("crates/krishiv-dataplane/src/files.rs", "::connect("),
    // The router's wake call: one HTTP request to `platformd` over its program Unix socket (router.md 5.3); no
    // database.
    ("crates/krishiv-router/src/wake_call.rs", "::connect("),
    // The data plane's load of the notebook ticket keys: one HTTP request to `platformd` over its program Unix
    // socket; no database.
    ("crates/krishiv-dataplane/src/keys.rs", "::connect("),
    // `platformd migrate` reads the owner's URL file into connection options and hands them to the store's
    // `migrate`, which opens the connection; it opens none itself (AO1-1 CLI).
    ("crates/platformd/src/migrate.rs", "PgConnectOptions"),
    // `probe --ready` and `status`: one `TcpStream::connect` to the ops listener, no database (AO1-1).
    ("crates/platformd/src/probe.rs", "::connect("),
    // The router's sockets, no database: the follower's Unix socket to `platformd`, and the TCP connection to a
    // compute member (RT-T1).
    ("crates/krishiv-router/src/stream.rs", "::connect("),
    ("crates/krishiv-router/src/conn.rs", "::connect("),
    // The router's TLS client to `platformd`'s program listener (`TcpStream::connect`), and that listener's test
    // clients; no database (KB1-d3).
    ("crates/krishiv-router/src/tls.rs", "::connect("),
    ("crates/platformd/src/programs_tls/tests.rs", "::connect("),
    // The sandbox agent's `dial` sees which TCP ports answer, no database: the check that the machine's firewall
    // closes them to sandboxes (NB1-4).
    ("crates/krishiv-sandboxd/src/dial.rs", "::connect("),
    // The S3 test transport opens a TCP socket to the object store (`TcpStream::connect`), not a database
    // connection; it is test infrastructure (krishiv-platform-ext-tests, `publish = false`).
    (
        "crates/krishiv-platform-ext-tests/src/http.rs",
        "::connect(",
    ),
    // The volumes' object store client opens a TCP socket to the address the operator configured
    // (`TcpStream::connect`), not a database connection.
    ("crates/platformd/src/s3_transport.rs", "::connect("),
    // The outbound HTTPS client opens a TCP socket to an identity provider (`TcpStream::connect` to an address its
    // checked resolver gave, ID1-4 part 1b), not a database connection.
    (
        "crates/krishiv-platform-outbound/src/client.rs",
        "::connect(",
    ),
    // The sandbox agent's channel, no database: `local-process` probes whether an agent listens on its sandbox's
    // Unix socket, and the conformance suite opens its client's side of the channel (NB1-4).
    (
        "crates/krishiv-platform-sandbox-local/src/lib.rs",
        "::connect(",
    ),
    (
        "crates/krishiv-platform-sandbox-conformance/src/client.rs",
        "::connect(",
    ),
    // `docker` asks whether the agent in a sandbox's container accepts a TCP connection yet; no database (NB1-4).
    (
        "crates/krishiv-platform-sandbox-docker/src/lib.rs",
        "::connect(",
    ),
    // The sandbox manager's control channel to an agent: a Unix socket or TCP with TLS; no database (NB1-4).
    (
        "crates/krishiv-platform-sandboxes/src/agents.rs",
        "::connect(",
    ),
    // The socket to a workspace's external PostgreSQL server (`TcpStream::connect` to an address `egress` checked),
    // not the platform's database (CR2-2).
    (
        "crates/krishiv-platform-external-postgres/src/egress.rs",
        "::connect(",
    ),
];

/// Rule 1.1.1: module code never sees a pool or opens a connection of its own. Module crates depend on `sqlx` for
/// their checked queries, so a dependency rule cannot keep these out; this test fails one named in any library
/// code outside the store crate.
#[test]
fn no_pool_type_or_connection_outside_the_store() -> Result<(), Box<dyn Error>> {
    let mut found = Vec::new();
    for (relative, library) in library_files()? {
        if relative.starts_with("crates/krishiv-platform-store/") {
            continue;
        }
        for pool in [
            "PgPool",
            "sqlx::Pool",
            "Pool<",
            "PoolOptions",
            "PoolConnection",
        ] {
            if library.contains(pool) {
                found.push((relative.clone(), pool));
            }
        }
        for connect in [
            "PgConnectOptions",
            "::connect(",
            "::connect_with(",
            "PgConnection::",
        ] {
            if library.contains(connect) && !ALLOWED_CONNECT.contains(&(relative.as_str(), connect))
            {
                found.push((relative.clone(), connect));
            }
        }
    }
    assert!(
        found.is_empty(),
        "a pool type or a connection outside the store crate: {found:?}"
    );
    Ok(())
}

/// Every way into an engine's session, each with the files that may use it. A session outside this list could be a plain
/// one, or one that writes for a person whose statements only read: `EngineClient` asks for a mode on every call, so
/// nothing else may name the engine's service or its act-as headers, and whoever names `SessionMode::Write` decides who writes.
const ENGINE_SESSIONS: &[(&str, &[&str])] = &[
    (
        "EngineClient::connect",
        &[
            "crates/krishiv-platform-computes/src/statement_api/connect.rs",
            // Its test of the cached clients: a lazy client that dials nothing.
            "crates/krishiv-platform-computes/src/statement_api/connect/tests.rs",
        ],
    ),
    (
        // An agent's one read-only query. The client asks for that mode itself.
        "QueryClient::connect_lazy",
        &["crates/krishiv-platform-computes/src/statement_api/connect.rs"],
    ),
    (
        "SessionMode::Write",
        &[
            // The question to the member, whether it takes such sessions: it carries no statement.
            "crates/krishiv-platform-computes/src/statement_api/connect/submit.rs",
            // The decision: the owner may write, and the member takes it.
            "crates/krishiv-platform-computes/src/statement_api/run.rs",
            // The groups that go with the mode.
            "crates/krishiv-platform-computes/src/statement_api/session_mode.rs",
            // A job's SQL task: the grants of its run-as principal decide what it writes.
            "crates/krishiv-platform-computes/src/statement_api/task_sessions.rs",
            // The mode of a stored row.
            "crates/krishiv-platform-computes/src/statements.rs",
        ],
    ),
    (
        // It may read any path its member may, so nobody but the load itself may ask for one.
        "SessionMode::Load",
        &[
            "crates/krishiv-platform-computes/src/statement_api/load.rs",
            // The rows of a preview, read back by the person who asked for it.
            "crates/krishiv-platform-computes/src/statement_api/read.rs",
            "crates/krishiv-platform-computes/src/statement_api/session_mode.rs",
            // The mode of a load's row, which never takes a statement's session, nor a statement's row a load's.
            "crates/krishiv-platform-computes/src/statements.rs",
            "crates/krishiv-platform-engine-client/src/client.rs",
        ],
    ),
    (
        // The one way from a load route to the statements that run a load.
        "run_load(",
        &[
            "crates/krishiv-platform-computes/src/statement_api/load.rs",
            "crates/platformd/src/table_loads.rs",
        ],
    ),
    // A mode named without its type would pass the lines above.
    ("SessionMode::{", &[]),
    ("SessionMode::*", &[]),
    (
        "SparkConnectService/",
        &["crates/krishiv-platform-engine-client/src/client.rs"],
    ),
    (
        "\"x-krishiv-act-as-",
        &[
            "crates/krishiv-platform-engine-client/src/client.rs",
            // The agent of a Flight query, which always asks for a read-only session.
            "crates/krishiv-platform-engine-client/src/flight.rs",
            // The other direction: what a compute sends to the platform's catalog.
            "crates/platformd/src/act_as.rs",
        ],
    ),
    (
        "\"x-krishiv-no-paths\"",
        &["crates/krishiv-platform-engine-client/src/client.rs"],
    ),
];

#[test]
fn engine_sessions_open_in_their_listed_files_only() -> Result<(), Box<dyn Error>> {
    let mut found = Vec::new();
    for (relative, library) in library_files()? {
        // The scripted engine of the tests is the other side of the wire.
        if relative.ends_with("krishiv-platform-engine-client/src/fake.rs") {
            continue;
        }
        let code: Vec<_> = library
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        for (pattern, _) in ENGINE_SESSIONS {
            if code.iter().any(|line| line.contains(pattern)) {
                found.push((*pattern, relative.clone()));
            }
        }
    }
    let mut listed: Vec<_> = ENGINE_SESSIONS
        .iter()
        .flat_map(|(pattern, files)| files.iter().map(|f| (*pattern, (*f).to_owned())))
        .collect();
    found.sort();
    listed.sort();
    // Equal, not a subset: an entry nobody uses is a hole the next change could fill unseen.
    assert_eq!(found, listed, "ENGINE_SESSIONS does not match the code");
    Ok(())
}

/// The tables of the access decision that have one writer ("One writer"; the permission version), each with the
/// files that may write it. A new writer fails [`access_tables_have_their_listed_writers_only`] until it is added
/// here, so it is seen in review. The purge (`access/src/purge.rs`) deletes a purged securable's grants and their
/// version. A principal's removal is a team's delete (`identity/src/team.rs`): a grant whose grantee is removed
/// goes with the principal's rows, and nothing is read before a removal deletes the principal's rows, so it deletes
/// the team's `grants`, `role_bindings` and `org_grants` rows in its own transaction, no `grant_write`, raises the
/// `grant_versions` row of each object a deleted grant was on (a share dialog's `If-Match` read before goes stale)
/// and every workspace's version through `principal_state::announce`. Both run `principal_state::GRANTS_DELETE`,
/// the one statement that deletes the `grants` a principal holds and raises those versions. A service principal's
/// delete refuses while it holds any grant or binding in a workspace that is not deleted. It deletes the
/// `org_grants` whose object it is (`MANAGE` on the service principal, as a team's delete does for the team): a
/// grant on a removed object goes with it. What it holds in a deleted workspace, which no route reaches, it
/// deletes too: the `grants` through `GRANTS_DELETE` and the `role_bindings` itself.
/// An agent's admission to a workspace is its `viewer` binding (`identity/src/agent.rs`): admitting writes it and
/// leaving deletes it, both under that workspace's version row, which they raise. An agent's delete leaves every
/// workspace and deletes the `org_grants` it holds.
const ACCESS_WRITERS: &[(&str, &[&str])] = &[
    // A request is made and decided by its routes; `purge_grants` deletes those of a purged object.
    (
        "access_requests",
        &[
            "crates/krishiv-platform-access/src/access_request_routes.rs",
            "crates/krishiv-platform-access/src/purge.rs",
        ],
    ),
    // `grant_write`, run in the caller's transaction, is the one writer of a grant and of its object's version;
    // `purge_grants` deletes both with a purged securable's row.
    (
        "grants",
        &[
            "crates/krishiv-platform-access/src/purge.rs",
            "crates/krishiv-platform-access/src/write.rs",
            "crates/krishiv-platform-identity/src/principal_state.rs",
        ],
    ),
    (
        "grant_versions",
        &[
            "crates/krishiv-platform-access/src/purge.rs",
            "crates/krishiv-platform-access/src/write.rs",
            "crates/krishiv-platform-identity/src/principal_state.rs",
        ],
    ),
    // The role-binding routes, setup's first organization admin (ID1-1: the install's one admin binding), and
    // the `workspace.create` runner's creator binding (`admin`, only while the workspace is `creating`).
    (
        "role_bindings",
        &[
            "crates/krishiv-platform-access/src/role_routes.rs",
            "crates/krishiv-platform-identity/src/setup.rs",
            "crates/krishiv-platform-tenancy/src/runner.rs",
            "crates/krishiv-platform-identity/src/team.rs",
            "crates/krishiv-platform-identity/src/service_principal.rs",
            "crates/krishiv-platform-identity/src/agent.rs",
            "crates/krishiv-platform-identity/src/workspace_member.rs",
        ],
    ),
    // Raised by a changed grant and by a changed workspace role binding; `read::lock_permissions` takes the row
    // (an upsert that leaves the version as it is) before a decide-then-write. A principal's state change
    // (deactivate, reactivate, remove) raises every workspace's version by one
    // in its transaction (`principal_state::raise_versions`); it writes no grant or binding.
    (
        "workspace_permission_versions",
        &[
            "crates/krishiv-platform-access/src/write.rs",
            "crates/krishiv-platform-access/src/role_routes.rs",
            "crates/krishiv-platform-access/src/read.rs",
            "crates/krishiv-platform-identity/src/principal_state.rs",
            "crates/krishiv-platform-identity/src/agent.rs",
            "crates/krishiv-platform-identity/src/workspace_member.rs",
        ],
    ),
    // `org_grant_write`, the `/org/grants` routes' one writer.
    (
        "org_grants",
        &[
            "crates/krishiv-platform-access/src/org_grant_routes.rs",
            "crates/krishiv-platform-identity/src/team.rs",
            "crates/krishiv-platform-identity/src/service_principal.rs",
            "crates/krishiv-platform-identity/src/agent.rs",
        ],
    ),
];

/// The tables of `ACCESS_WRITERS` that a library text writes: lower case with whitespace and quotes folded, so a
/// statement split over lines, a quoted name or a `public.` schema is still seen, and `grants` never matches
/// `grants_x`.
fn written_tables(library: &str) -> Vec<&'static str> {
    let folded = library
        .to_lowercase()
        .replace(['"', '\\'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("public.", "");
    let mut out = Vec::new();
    for (table, _) in ACCESS_WRITERS {
        let written = [
            "insert into ",
            "update ",
            "delete from ",
            "merge into ",
            "truncate ",
        ]
        .iter()
        .any(|verb| {
            let needle = format!("{verb}{table}");
            folded.match_indices(&needle).any(|(at, _)| {
                folded[at + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            })
        });
        if written {
            out.push(*table);
        }
    }
    out
}

#[test]
fn written_tables_sees_split_and_quoted_statements_only() {
    assert_eq!(
        written_tables("\"INSERT INTO grants (org_id) \\\n VALUES ($1)\""),
        ["grants"]
    );
    assert_eq!(
        written_tables("sqlx::query!(\"UPDATE\n   \\\"grant_versions\\\" SET\")"),
        ["grant_versions"]
    );
    assert_eq!(
        written_tables("DELETE FROM public.role_bindings WHERE"),
        ["role_bindings"]
    );
    for read_only in [
        "SELECT verb FROM grants WHERE",
        "INSERT INTO grants_archive (id)",
        "UPDATE role_bindings_x SET",
        "-- grants are updated by grant_write",
    ] {
        assert!(written_tables(read_only).is_empty(), "{read_only:?}");
    }
}

#[test]
fn access_tables_have_their_listed_writers_only() -> Result<(), Box<dyn Error>> {
    let mut unlisted = Vec::new();
    for (relative, library) in library_files()? {
        for table in written_tables(&library) {
            let allowed = ACCESS_WRITERS
                .iter()
                .any(|(t, files)| *t == table && files.contains(&relative.as_str()));
            if !allowed {
                unlisted.push((relative.clone(), table));
            }
        }
    }
    assert!(
        unlisted.is_empty(),
        "a writer of an access table outside ACCESS_WRITERS (one writer): {unlisted:?}"
    );
    Ok(())
}

/// The functions of the platform's signer that make a token.
const MINTS: [&str; 6] = [
    "compute_internal_token",
    "compute_token",
    "git_sandbox_token",
    "notebook_ticket",
    "sandbox_token",
    "statement_token",
];

/// The library code that asks the signer for a token, as `(file, mint, uses)`. A token cannot be recalled,
/// so each entry must decide that its subject may have one before it mints: the compute loop for its own member, the
/// route after `RUN` on the compute, the statement token route after `RUN` and the compute's surface, the notebook ticket route (through `TicketMint`) after reading the file, with
/// write access for an edit ticket and the caller's own kernel for a run ticket. The sandbox identity files decide at each
/// renewal too that the owner is active and still in the workspace, and for a session that it still holds `USE` on the
/// compute (a job attempt's sandbox is checked for membership only).
const MINT_CALLERS: &[(&str, &str, usize)] = &[
    (
        "crates/krishiv-platform-identity/src/compute_token.rs",
        "compute_token",
        1,
    ),
    (
        "crates/krishiv-platform-identity/src/statement_token.rs",
        "statement_token",
        1,
    ),
    (
        "crates/platformd/src/compute_loop.rs",
        "compute_internal_token",
        1,
    ),
    (
        "crates/platformd/src/notebooks_mount.rs",
        "notebook_ticket",
        1,
    ),
    ("crates/platformd/src/sandbox_seams.rs", "sandbox_token", 1),
];

/// How often `library` uses the method `mint`: called on a value (`.mint(`) or named by its path (`Signer::mint`, also
/// as a function value). Comment lines, the definition and a free function of the same name do not count; `::mint::`
/// is a module.
fn mint_uses(library: &str, mint: &str) -> usize {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    library
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .map(|line| {
            line.match_indices(mint)
                .filter(|(at, _)| {
                    let before = line[..*at].trim_end();
                    let after = line[at + mint.len()..].trim_start();
                    let path = before
                        .strip_suffix("::")
                        .and_then(|b| b.rsplit(|c| !word(c)).next())
                        .is_some_and(|ty| {
                            ty.starts_with(char::is_uppercase) || before.ends_with(">::")
                        });
                    !after.starts_with(word) && (before.ends_with('.') || path)
                })
                .count()
        })
        .sum()
}

#[test]
fn mint_uses_sees_calls_and_function_values_only() {
    for (line, uses) in [
        ("    .compute_token(subject, now)", 1),
        ("let t = signer.compute_token(subject, now)?;", 1),
        ("        Signer::compute_token,", 1),
        ("let f = <Signer>::compute_token;", 1),
        ("a.compute_token(x); b.compute_token(y);", 2),
        ("signer.git_compute_token(org)", 0),
        ("pub fn compute_token(", 0),
        ("    .mount(&workspace::COMPUTE_TOKEN, compute_token)?", 0),
        ("use crate::compute_token::{ComputeRun, SignerSlot};", 0),
        ("krishiv_platform_identity::compute_token::mount(router)", 0),
        ("api.compute_tokens()", 0),
        ("/// [`Signer::compute_token`]", 0),
    ] {
        assert_eq!(mint_uses(line, "compute_token"), uses, "{line}");
    }
}

#[test]
fn tokens_are_minted_by_the_listed_callers_only() -> Result<(), Box<dyn Error>> {
    let mut found = Vec::new();
    for (relative, library) in library_files()? {
        for mint in MINTS {
            let uses = mint_uses(&library, mint);
            if uses > 0 {
                found.push((relative.clone(), mint, uses));
            }
        }
    }
    found.sort();
    let listed: Vec<(String, &str, usize)> = MINT_CALLERS
        .iter()
        .map(|(file, mint, uses)| ((*file).to_owned(), *mint, *uses))
        .collect();
    assert_eq!(
        found, listed,
        "a new caller of a mint is a review question: list it in MINT_CALLERS with the decision it takes first"
    );
    Ok(())
}

/// Where a row of `query_history` is inserted (OP-1 piece 6): each place also queues the diagnosis of a failed or
/// cancelled end, so a new place would leave its failures undiagnosed. The ingest's two definer functions (their
/// first versions, the diagnoses migration that makes both again with the queue, the one that adds
/// `reported_by`, and the one that keeps a budget's reason) and the platform's end of a statement (`record_ends`).
const HISTORY_INSERTS: &[&str] = &[
    "crates/krishiv-platform-computes/src/statement_history.rs",
    "crates/krishiv-platform-store/migrations/20261208174000_records_ingest.sql",
    "crates/krishiv-platform-store/migrations/20261208174100_records_ingest_end.sql",
    "crates/krishiv-platform-store/migrations/20261220100000_records_diagnoses.sql",
    "crates/krishiv-platform-store/migrations/20261227211400_records_reported_by.sql",
    "crates/krishiv-platform-store/migrations/20261227212400_budget_stops.sql",
];

/// Whether `text` inserts into `table`: lower case with whitespace and quotes folded, as [`written_tables`].
fn inserts_into(text: &str, table: &str) -> bool {
    let folded = text
        .to_lowercase()
        .replace(['"', '\\'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("public.", "");
    let needle = format!("insert into {table}");
    folded.match_indices(&needle).any(|(at, _)| {
        folded[at + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

#[test]
fn inserts_into_sees_the_table_only() {
    assert!(inserts_into(
        "\"INSERT INTO\n query_history (org_id)",
        "query_history"
    ));
    assert!(inserts_into(
        "INSERT INTO public.query_history(",
        "query_history"
    ));
    assert!(!inserts_into(
        "INSERT INTO query_history_x (",
        "query_history"
    ));
    assert!(!inserts_into("DELETE FROM query_history", "query_history"));
}

#[test]
fn query_history_is_inserted_only_where_the_diagnosis_is_queued() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found: Vec<String> = library_files()?
        .into_iter()
        .filter(|(_, library)| inserts_into(library, "query_history"))
        .map(|(relative, _)| relative)
        .collect();
    let migrations = root.join("crates/krishiv-platform-store/migrations");
    for entry in fs::read_dir(&migrations)? {
        let path = entry?.path();
        if inserts_into(&fs::read_to_string(&path)?, "query_history") {
            found.push(
                path.strip_prefix(&root)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    found.sort();
    assert_eq!(
        found, HISTORY_INSERTS,
        "an insert into query_history outside HISTORY_INSERTS: it must queue the diagnosis of a failed end"
    );
    Ok(())
}
