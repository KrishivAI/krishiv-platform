// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A table's health: `GET /tables/{id}/health` (the access rules are in [`super::super::routes`]).
//!
//! The file counts and bytes are those of the table's last `table_commit_stats` row, taken only when that row is of
//! the snapshot `main` points at. The snapshots come from the metadata file and the manifests from the head's
//! manifest list, both read after the transaction. No data file is read and nothing is listed.
//!
//! The figures are of every row, so a table that a row filter or a column mask applies to for the caller is `403`, as
//! its statistics are.
//!
//! **A number that is not known is said to be so**, never taken for a healthy one: when one is not known, there is no
//! score. Only a check that nothing makes yet (`not_measured`) takes nothing off. The score informs; no limit reads it.
//!
//! Not here yet: the orphan files, `not_measured` until there is a dry run to take them from, and the stream that
//! holds a table's snapshots.

use krishiv_platform_api::{Caller, time_text};
use krishiv_platform_types::ApiError;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use super::super::trash_gate::Need;
use super::super::wire::{
    HealthCheck, HealthCheckKind, HealthGrade, HealthLevel, HealthUnknown, SecurableKind,
    TableHealth,
};
use super::{BrowseRoutes, Level, METADATA_WITHIN, Stop, seen};
use crate::iceberg::commit::check::{CheckError, manifest_count};
use crate::iceberg::commit::location::TableLocation;
use crate::iceberg::commit::metadata::TableMetadata;
use crate::iceberg::commit::swap::Committer;
use crate::iceberg::store::{TableRow, table_by_id};

/// Files under this size on average are small.
const SMALL_FILE: i128 = 16 << 20;

/// A number, or why there is none.
type Known = Result<i64, HealthUnknown>;

/// The numbers the score is made of.
#[derive(Debug, Clone, Copy)]
struct Figures {
    data_files: Known,
    delete_files: Known,
    bytes: Known,
    snapshots: Known,
    manifests: Known,
}

/// The last `table_commit_stats` row, its time in microseconds.
#[derive(Debug, Clone, sqlx::FromRow)]
struct LastCommit {
    at: i64,
    snapshot_id: i64,
    total_bytes: Option<i64>,
    total_records: Option<i64>,
    total_data_files: Option<i64>,
    total_delete_files: Option<i64>,
    inconsistent: bool,
}

impl LastCommit {
    /// Whether the totals cannot all be true: rows without a data file, or bytes without any file. The bytes are of
    /// the delete files too, so bytes beside delete files alone are no contradiction.
    fn contradicts(&self) -> bool {
        let some = |n: Option<i64>| n.is_some_and(|n| n > 0);
        self.inconsistent
            || self.total_data_files == Some(0)
                && (some(self.total_records)
                    || self.total_delete_files == Some(0) && some(self.total_bytes))
    }
}

/// What the metadata file says.
#[derive(Debug, Clone, Copy)]
struct Stored {
    /// The head of `main`.
    head: Option<i64>,
    snapshots: Known,
}

impl BrowseRoutes {
    /// `GET /tables/{id}/health`.
    pub(super) async fn health(
        &self,
        caller: &Caller,
        workspace: Uuid,
        id: Uuid,
    ) -> Result<TableHealth, Stop> {
        let (mut tx, rights) = self.open(caller, workspace).await?;
        let row = seen(&mut tx, rights.as_ref(), Level::Object, id).await?;
        let kind = row.kind()?;
        if kind != SecurableKind::Table {
            return Err(ApiError::not_found().into());
        }
        if !row.may(rights.as_ref(), Need::Read)? {
            return Err(Stop::denied(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                "You may not read this table, so not its health either.",
            ));
        }
        let policies = row
            .policed(self.gate.as_ref(), &mut tx, caller, workspace)
            .await?;
        if !policies.is_empty() {
            return Err(Stop::policed(
                rights.as_ref(),
                kind,
                "table.read",
                "READ",
                policies,
            ));
        }
        let last: Option<LastCommit> = sqlx::query_as(
            "SELECT (extract(epoch FROM at) * 1000000)::bigint AS at, snapshot_id, total_bytes, total_records, \
             total_data_files, total_delete_files, inconsistent FROM table_commit_stats \
             WHERE org_id = $1 AND workspace_id = $2 AND table_id = $3 ORDER BY seq DESC LIMIT 1",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let table = table_by_id(&mut tx, id).await?;
        tx.commit().await?;

        let mut metadata = None;
        if let Some(table) = &table {
            metadata = self.metadata(caller, table).await;
        }
        let stored = metadata.as_ref().map(stored_of);
        let manifests = match (&table, &metadata, stored.and_then(|s| s.head)) {
            (Some(table), Some(metadata), Some(head)) => {
                self.manifests(caller, table, metadata, head).await
            }
            (_, Some(_), None) => Ok(0),
            _ => Err(HealthUnknown::Unreadable),
        };
        Ok(answer(last.as_ref(), stored, manifests)?)
    }

    /// The manifests of the snapshot `head`; not known, logged, when its list cannot be read.
    async fn manifests(
        &self,
        caller: &Caller,
        table: &TableRow,
        metadata: &TableMetadata,
        head: i64,
    ) -> Known {
        let files = self
            .files
            .files(caller.org_id, &Committer::caller(caller, None), table);
        let read = async {
            let Some(location) = TableLocation::parse(&table.location) else {
                return Err("the table's location does not read");
            };
            manifest_count(caller.org_id, &*files, &location, metadata, head)
                .await
                .map_err(|e| match e {
                    CheckError::Outside(_) => "it lies outside the table",
                    CheckError::Read { .. } => "the read failed",
                    CheckError::Stopped(_) => "the decoding stopped",
                    _ => "it is malformed",
                })
        };
        let why = match tokio::time::timeout(METADATA_WITHIN, read).await {
            Ok(Ok(count)) => return Ok(i64::try_from(count).unwrap_or(i64::MAX)),
            Ok(Err(why)) => why,
            Err(_) => "the read took too long",
        };
        tracing::warn!(
            cause = %Cause::new("table ").plain(&table.id.to_string()).words(": ").words(why),
            "a table's manifest list was not read"
        );
        Err(HealthUnknown::Unreadable)
    }
}

fn stored_of(metadata: &TableMetadata) -> Stored {
    let snapshots = match metadata.as_map().get("snapshots") {
        None | Some(serde_json::Value::Null) => Ok(0),
        Some(serde_json::Value::Array(all)) => Ok(i64::try_from(all.len()).unwrap_or(i64::MAX)),
        Some(_) => Err(HealthUnknown::Unreadable),
    };
    Stored {
        head: metadata.ref_snapshot_id("main"),
        snapshots,
    }
}

/// The answer from what was read; `stored` is `None` when the metadata file was not.
fn answer(
    last: Option<&LastCommit>,
    stored: Option<Stored>,
    manifests: Known,
) -> Result<TableHealth, ApiError> {
    // A row of another snapshot says nothing about this head.
    let of_head = last.filter(|l| stored.is_none_or(|s| s.head == Some(l.snapshot_id)));
    // Snapshots without a head may hold files that no row is of.
    let empty = stored.is_some_and(|s| s.head.is_none() && s.snapshots == Ok(0));
    let recorded = |number: fn(&LastCommit) -> Option<i64>| match of_head {
        _ if empty => Ok(0),
        Some(row) if row.contradicts() => Err(HealthUnknown::Inconsistent),
        Some(row) => number(row).ok_or(HealthUnknown::NotRecorded),
        None => Err(HealthUnknown::NotRecorded),
    };
    let figures = Figures {
        data_files: recorded(|l| l.total_data_files),
        delete_files: recorded(|l| l.total_delete_files),
        bytes: recorded(|l| l.total_bytes),
        snapshots: stored.map_or(Err(HealthUnknown::Unreadable), |s| s.snapshots),
        manifests,
    };
    let checks = checks(&figures);
    let score = score(&checks);
    Ok(TableHealth {
        score,
        grade: score.map(grade),
        snapshot_id: match stored {
            Some(stored) => stored.head,
            None => of_head.map(|l| l.snapshot_id),
        }
        .map(|id| id.to_string()),
        committed_at: of_head.map(|l| time_text(l.at)).transpose()?,
        data_files: figures.data_files.ok(),
        delete_files: figures.delete_files.ok(),
        total_bytes: figures.bytes.ok(),
        snapshots: figures.snapshots.ok(),
        manifests: figures.manifests.ok(),
        checks,
    })
}

/// Every check, in the order of the answer.
fn checks(figures: &Figures) -> Vec<HealthCheck> {
    use HealthCheckKind as Kind;
    [
        (Kind::SmallFiles, small_files(figures)),
        (
            Kind::ManyFiles,
            figures.data_files.map(|n| over(n, 500_000, 1_000_000)),
        ),
        (Kind::DeleteFiles, delete_files(figures)),
        (
            Kind::Snapshots,
            figures.snapshots.map(|n| over(n, 1_000, 10_000)),
        ),
        (
            Kind::Manifests,
            figures.manifests.map(|n| over(n, 1_000, 10_000)),
        ),
        (Kind::OrphanFiles, Err(HealthUnknown::NotMeasured)),
    ]
    .into_iter()
    .map(|(check, level)| HealthCheck {
        check,
        level: level.unwrap_or(HealthLevel::Unknown),
        cause: level.err(),
    })
    .collect()
}

fn over(n: i64, warning: i64, critical: i64) -> HealthLevel {
    if n > critical {
        HealthLevel::Critical
    } else if n > warning {
        HealthLevel::Warning
    } else {
        HealthLevel::Ok
    }
}

/// The bytes are of the data and the delete files, so the average is over both. They are asked for only when there
/// are enough files for the average to matter.
fn small_files(figures: &Figures) -> Result<HealthLevel, HealthUnknown> {
    let files = figures.data_files?.saturating_add(figures.delete_files?);
    let level = over(files, 1_000, 10_000);
    if level == HealthLevel::Ok || i128::from(figures.bytes?) >= i128::from(files) * SMALL_FILE {
        return Ok(HealthLevel::Ok);
    }
    Ok(level)
}

/// In whole numbers: over 10% is `deletes * 10 > data`. Deletes without data are over any share.
fn delete_files(figures: &Figures) -> Result<HealthLevel, HealthUnknown> {
    let deletes = i128::from(figures.delete_files?) * 10;
    let data = i128::from(figures.data_files?);
    Ok(if deletes > data * 3 {
        HealthLevel::Critical
    } else if deletes > data {
        HealthLevel::Warning
    } else {
        HealthLevel::Ok
    })
}

/// `None` when a check that is made could not be: only one that nothing measures yet takes nothing off.
fn score(checks: &[HealthCheck]) -> Option<i64> {
    let mut score = 100;
    for check in checks {
        score -= match check.level {
            HealthLevel::Ok => 0,
            HealthLevel::Warning => 8,
            HealthLevel::Critical => 20,
            HealthLevel::Unknown if check.cause == Some(HealthUnknown::NotMeasured) => 0,
            HealthLevel::Unknown => return None,
        };
    }
    Some(score.max(0))
}

fn grade(score: i64) -> HealthGrade {
    match score {
        90.. => HealthGrade::A,
        75.. => HealthGrade::B,
        60.. => HealthGrade::C,
        40.. => HealthGrade::D,
        _ => HealthGrade::F,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use HealthCheckKind as Kind;
    use HealthLevel::{Critical, Ok as Fine, Unknown, Warning};

    const BIG: i64 = 1 << 50;

    fn figures(data: i64, deletes: i64, bytes: i64) -> Figures {
        Figures {
            data_files: Ok(data),
            delete_files: Ok(deletes),
            bytes: Ok(bytes),
            snapshots: Ok(1),
            manifests: Ok(1),
        }
    }

    fn level(figures: &Figures, kind: Kind) -> Option<HealthLevel> {
        checks(figures)
            .iter()
            .find(|c| c.check == kind)
            .map(|c| c.level)
    }

    fn row(snapshot_id: i64) -> LastCommit {
        LastCommit {
            at: 0,
            snapshot_id,
            total_bytes: Some(BIG),
            total_records: Some(10),
            total_data_files: Some(10),
            total_delete_files: Some(0),
            inconsistent: false,
        }
    }

    fn head(head: Option<i64>) -> Option<Stored> {
        Some(Stored {
            head,
            snapshots: Ok(3),
        })
    }

    #[test]
    fn small_files_need_a_low_average_and_many_files() {
        let mib = 1 << 20;
        for (data, deletes, bytes, want) in [
            (1_000, 0, 0, Fine),
            (1_001, 0, 1_001 * 16 * mib, Fine),
            (1_001, 0, 1_001 * 16 * mib - 1, Warning),
            // Delete files are files of the average too.
            (1_000, 1, 1_000 * 16 * mib, Warning),
            (10_000, 0, 0, Warning),
            (10_001, 0, 0, Critical),
            (i64::MAX, i64::MAX, i64::MAX, Critical),
        ] {
            let got = level(&figures(data, deletes, bytes), Kind::SmallFiles);
            assert_eq!(got, Some(want), "{data} {deletes} {bytes}");
        }
    }

    #[test]
    fn counts_and_shares_change_level_past_their_bounds() {
        for (data, want) in [
            (500_000, Fine),
            (500_001, Warning),
            (1_000_000, Warning),
            (1_000_001, Critical),
        ] {
            assert_eq!(
                level(&figures(data, 0, i64::MAX), Kind::ManyFiles),
                Some(want)
            );
        }
        for (data, deletes, want) in [
            (0, 0, Fine),
            (100, 10, Fine),
            (100, 11, Warning),
            (100, 30, Warning),
            (100, 31, Critical),
            (0, 1, Critical),
            (i64::MAX, i64::MAX, Critical),
        ] {
            let got = level(&figures(data, deletes, BIG), Kind::DeleteFiles);
            assert_eq!(got, Some(want), "{deletes} of {data}");
        }
        for (n, want) in [
            (1_000, Fine),
            (1_001, Warning),
            (10_000, Warning),
            (10_001, Critical),
        ] {
            let figures = Figures {
                snapshots: Ok(n),
                manifests: Ok(n),
                ..figures(1, 0, BIG)
            };
            assert_eq!(level(&figures, Kind::Snapshots), Some(want));
            assert_eq!(level(&figures, Kind::Manifests), Some(want));
        }
    }

    #[test]
    fn the_score_takes_off_8_and_20() {
        let of = |f: &Figures| score(&checks(f));
        assert_eq!(of(&figures(10, 0, BIG)), Some(100));
        assert_eq!(of(&figures(100, 11, BIG)), Some(92));
        assert_eq!(of(&figures(100, 31, BIG)), Some(80));
        let worst = Figures {
            snapshots: Ok(10_001),
            manifests: Ok(10_001),
            ..figures(1_000_001, 1_000_001, 0)
        };
        assert_eq!(of(&worst), Some(0));
        for (score, want) in [
            (100, HealthGrade::A),
            (90, HealthGrade::A),
            (89, HealthGrade::B),
            (75, HealthGrade::B),
            (74, HealthGrade::C),
            (60, HealthGrade::C),
            (59, HealthGrade::D),
            (40, HealthGrade::D),
            (39, HealthGrade::F),
            (0, HealthGrade::F),
        ] {
            assert_eq!(grade(score), want, "{score}");
        }
    }

    #[test]
    fn an_unknown_number_leaves_no_score() {
        let unknown = Err(HealthUnknown::NotRecorded);
        let base = figures(1_001, 0, BIG);
        for figures in [
            Figures {
                data_files: unknown,
                ..base
            },
            Figures {
                delete_files: unknown,
                ..base
            },
            Figures {
                bytes: unknown,
                ..base
            },
            Figures {
                snapshots: unknown,
                ..base
            },
            Figures {
                manifests: Err(HealthUnknown::Unreadable),
                ..base
            },
        ] {
            assert_eq!(score(&checks(&figures)), None);
        }
        // Too few files for their size to matter.
        let few = Figures {
            bytes: unknown,
            ..figures(1_000, 0, 0)
        };
        assert_eq!(score(&checks(&few)), Some(100));
        // The orphan files are not measured yet: shown as unknown, and nothing taken off.
        assert_eq!(score(&checks(&base)), Some(100));
        assert_eq!(level(&base, Kind::OrphanFiles), Some(Unknown));
    }

    #[test]
    fn a_row_counts_only_for_the_snapshot_it_is_of() -> Result<(), ApiError> {
        let got = answer(Some(&row(7)), head(Some(7)), Ok(2))?;
        assert_eq!((got.score, got.grade), (Some(100), Some(HealthGrade::A)));
        assert_eq!((got.data_files, got.snapshots), (Some(10), Some(3)));
        assert_eq!(got.snapshot_id.as_deref(), Some("7"));
        assert!(got.committed_at.is_some());

        for last in [None, Some(row(6))] {
            let got = answer(last.as_ref(), head(Some(7)), Ok(2))?;
            assert_eq!((got.score, got.grade, got.data_files), (None, None, None));
            assert_eq!(got.checks[0].cause, Some(HealthUnknown::NotRecorded));
            assert_eq!(got.snapshot_id.as_deref(), Some("7"));
            assert_eq!(got.committed_at, None);
        }
        Ok(())
    }

    #[test]
    fn a_contradiction_an_old_row_and_an_unread_file_are_told_apart() -> Result<(), ApiError> {
        let bad = LastCommit {
            inconsistent: true,
            ..row(7)
        };
        let got = answer(Some(&bad), head(Some(7)), Ok(2))?;
        assert_eq!((got.score, got.data_files), (None, None));
        assert_eq!(got.checks[0].cause, Some(HealthUnknown::Inconsistent));

        let old = LastCommit {
            total_data_files: None,
            total_delete_files: None,
            ..row(7)
        };
        let got = answer(Some(&old), head(Some(7)), Ok(2))?;
        assert_eq!((got.score, got.total_bytes), (None, Some(BIG)));
        assert_eq!(got.checks[0].cause, Some(HealthUnknown::NotRecorded));

        let got = answer(Some(&row(7)), None, Err(HealthUnknown::Unreadable))?;
        assert_eq!(
            (got.score, got.snapshots, got.manifests),
            (None, None, None)
        );
        assert_eq!((got.data_files, got.total_bytes), (Some(10), Some(BIG)));
        assert_eq!(got.snapshot_id.as_deref(), Some("7"));
        assert_eq!(got.checks[3].cause, Some(HealthUnknown::Unreadable));
        Ok(())
    }

    #[test]
    fn totals_that_cannot_all_be_true_leave_no_score() -> Result<(), ApiError> {
        for (records, data, deletes, bytes, contradicts) in [
            (0, 0, 0, 0, false),
            (5, 0, 0, 0, true),
            (5, 0, 3, 90, true),
            (0, 0, 0, 90, true),
            // The bytes are those of the delete files.
            (0, 0, 3, 90, false),
            // A data file may have no rows.
            (0, 1, 0, 90, false),
        ] {
            let last = LastCommit {
                total_records: Some(records),
                total_data_files: Some(data),
                total_delete_files: Some(deletes),
                total_bytes: Some(bytes),
                ..row(7)
            };
            let got = answer(Some(&last), head(Some(7)), Ok(2))?;
            let want = contradicts.then_some(HealthUnknown::Inconsistent);
            assert_eq!(got.checks[1].cause, want, "{last:?}");
            assert_eq!(got.score.is_none(), contradicts, "{last:?}");
        }
        Ok(())
    }

    #[test]
    fn a_table_is_empty_only_without_any_snapshot() -> Result<(), ApiError> {
        let none = Some(Stored {
            head: None,
            snapshots: Ok(0),
        });
        let got = answer(Some(&row(7)), none, Ok(0))?;
        assert_eq!((got.score, got.data_files), (Some(100), Some(0)));
        assert_eq!((got.snapshot_id, got.committed_at), (None, None));

        // Three snapshots, and `main` points at none of them.
        let got = answer(Some(&row(7)), head(None), Ok(0))?;
        assert_eq!((got.score, got.data_files), (None, None));
        assert_eq!(got.checks[0].cause, Some(HealthUnknown::NotRecorded));
        assert_eq!((got.snapshot_id, got.snapshots), (None, Some(3)));
        Ok(())
    }

    #[test]
    fn the_snapshots_are_counted_from_the_metadata() {
        let of = |snapshots| {
            let map = json!({"current-snapshot-id": 5, "snapshots": snapshots});
            TableMetadata::from_value(map).map(|m| {
                let stored = stored_of(&m);
                (stored.head, stored.snapshots)
            })
        };
        assert_eq!(of(json!([{}, {}])), Some((Some(5), Ok(2))));
        assert_eq!(of(json!(null)), Some((Some(5), Ok(0))));
        let bad = Err(HealthUnknown::Unreadable);
        assert_eq!(of(json!("x")), Some((Some(5), bad)));
    }
}
