// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the source's facts mean for a stream.

use serde::Serialize;

use crate::facts::{Facts, PublicationFacts, TableFacts};
use crate::{Ownership, Service, Setup, TableName, UnboundedWal, script};

/// The oldest major version that can limit what an unread slot keeps.
const OLDEST: u32 = 13;

/// The major versions that change data capture is made for. Another one from [`OLDEST`] on gets a warning.
const VERSIONS: std::ops::RangeInclusive<u32> = 14..=18;

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The stream does not start.
    Refuse,
    /// The stream starts; the user should know.
    Warn,
    /// How change data capture works on every source.
    Note,
}

/// What was found. The names are stable: pages and tests key on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// The server is older than the reader supports.
    VersionTooOld,
    /// The server is older or newer than the versions change data capture is made for.
    VersionNotTested,
    /// The server is a replica.
    IsReplica,
    /// `wal_level` is not `logical`.
    WalLevel,
    /// An unread slot could fill the source's disk.
    WalUnbounded,
    /// The role may not replicate.
    RoleCannotReplicate,
    /// No replication slot, or no WAL sender, is left for the stream and one copy.
    NoRoom,
    /// Fewer are left than the copies that would run at once.
    LittleRoom,
    /// The source runs on a service that was not tested.
    ServiceNotTested,
    /// The publication does not exist.
    PublicationMissing,
    /// The publication leaves out inserts, updates or deletes.
    PublicationPartial,
    /// The publication leaves out truncates.
    PublicationNoTruncate,
    /// The engine's role may not create a publication.
    CannotCreatePublication,
    /// The table does not exist.
    TableMissing,
    /// It is not a permanent table: a view, a foreign, temporary or unlogged table, or a system table.
    NotATable,
    /// Publishing the table would make the customer's own changes fail.
    NoReplicaIdentity,
    /// The role may not read the table.
    NotReadable,
    /// Row-level security applies to the role.
    RowSecurity,
    /// The engine's role does not own the table.
    NotOwned,
    /// The table is not in the publication.
    NotPublished,
    /// The publication sends only some rows or columns of the table.
    PartlyPublished,
    /// The publication sends a partitioned table's changes under the partitions' names.
    PartitionNames,
    /// The source keeps its log while a copy runs.
    LogKeptDuringCopy,
}

/// One thing the check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// What it is.
    pub code: Code,
    /// How much it matters.
    pub severity: Severity,
    /// The table it is about; `None` for the server, the role or the publication.
    pub table: Option<TableName>,
    /// What is wrong, and what it would lead to.
    pub message: String,
    /// What to do about it.
    pub fix: Option<String>,
}

/// Everything the check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The findings: the server's, the publication's, then each table's in the user's order.
    pub findings: Vec<Finding>,
    /// The statements that add the missing tables to the admin's publication, when that is needed.
    pub add_tables: Option<String>,
}

impl Report {
    /// Whether the stream may start.
    #[must_use]
    pub fn passes(&self) -> bool {
        self.findings.iter().all(|f| f.severity != Severity::Refuse)
    }

    fn add(&mut self, severity: Severity, code: Code, message: impl Into<String>, fix: &str) {
        self.push(severity, code, None, message.into(), fix);
    }

    fn push(
        &mut self,
        severity: Severity,
        code: Code,
        table: Option<&TableName>,
        message: String,
        fix: &str,
    ) {
        self.findings.push(Finding {
            code,
            severity,
            table: table.cloned(),
            message,
            fix: (!fix.is_empty()).then(|| fix.to_owned()),
        });
    }
}

/// Judges a source for a stream. It finds everything at once, so the admin fixes it in one round.
#[must_use]
pub fn check(setup: &Setup, facts: &Facts) -> Report {
    let mut report = Report {
        findings: Vec::new(),
        add_tables: None,
    };
    server(&mut report, setup, facts);
    room(&mut report, setup, facts);
    // A managed publication is made later and under a name of ours. One of the given name is somebody else's.
    let published = facts
        .publication
        .filter(|_| setup.ownership == Ownership::Provided);
    publication(&mut report, setup, published, facts.can_create);
    let mut unpublished = Vec::new();
    for (name, found) in setup.tables().iter().zip(&facts.tables) {
        table(
            &mut report,
            setup,
            published,
            name,
            *found,
            &mut unpublished,
        );
    }
    // A table that must not be published never gets into a statement of ours.
    if !unpublished.is_empty() {
        report.add_tables = Some(script::add_tables(setup, &unpublished));
    }
    report.add(
        Severity::Note,
        Code::LogKeptDuringCopy,
        "The source keeps its write-ahead log while a table is copied, so its disk use grows until the copy ends.",
        "",
    );
    report
}

fn server(report: &mut Report, setup: &Setup, facts: &Facts) {
    let major = facts.version / 10_000;
    if major < OLDEST {
        report.add(
            Severity::Refuse,
            Code::VersionTooOld,
            format!(
                "The server is PostgreSQL {major}; change data capture needs {OLDEST} or later, and {} or later is \
                 better.",
                VERSIONS.start()
            ),
            "Upgrade the server.",
        );
    } else if !VERSIONS.contains(&major) {
        report.add(
            Severity::Warn,
            Code::VersionNotTested,
            format!(
                "The server is PostgreSQL {major}; change data capture is made for {} to {}.",
                VERSIONS.start(),
                VERSIONS.end()
            ),
            "",
        );
    }
    if facts.replica {
        report.add(
            Severity::Refuse,
            Code::IsReplica,
            "The server is a replica.",
            "Connect to the primary server.",
        );
    }
    if !facts.logical {
        report.add(
            Severity::Refuse,
            Code::WalLevel,
            "wal_level is not logical, so the server cannot send row changes.",
            "Set wal_level to logical and restart the server. A managed service has its own setting for it.",
        );
    }
    // A server without the setting is older than `OLDEST`, and refused above.
    if facts.slot_wal_mb.is_none_or(|mb| mb < 0) {
        let (severity, more) = match setup.unbounded_wal {
            UnboundedWal::Refuse => (Severity::Refuse, ""),
            UnboundedWal::Accepted => (Severity::Warn, " This was accepted for the connection."),
        };
        report.add(
            severity,
            Code::WalUnbounded,
            format!(
                "max_slot_wal_keep_size is -1: while the stream does not read, the server keeps its log without a \
                 limit, until its disk is full and it stops.{more}"
            ),
            "Set max_slot_wal_keep_size to a size the disk can hold, and reload the server's configuration.",
        );
    }
    if !facts.can_replicate {
        report.add(
            Severity::Refuse,
            Code::RoleCannotReplicate,
            "The role may not replicate.",
            match setup.service {
                Service::AmazonRds => "Grant rds_replication to the role.",
                Service::SelfManaged => "Give the role the REPLICATION attribute.",
                Service::Other => {
                    "Give the role the REPLICATION attribute, or the right that the service has in its place."
                }
            },
        );
    }
    if facts.managed_service || setup.service != Service::SelfManaged {
        report.add(
            Severity::Warn,
            Code::ServiceNotTested,
            "The source runs on a service that change data capture was not tested on.",
            "Read how the service treats a replication slot on a failover and when nobody reads it.",
        );
    }
}

/// Each copy uses a slot and a WAL sender of its own for a moment, besides the stream's.
fn room(report: &mut Report, setup: &Setup, facts: &Facts) {
    let copies = u64::from(setup.parallel_copies.get());
    let stream = u64::from(!setup.has_slot);
    let slots = facts.slots.saturating_sub(facts.slots_used);
    let senders = facts.senders.saturating_sub(facts.senders_used);
    let free = slots.min(senders);
    let numbers = format!(
        "max_replication_slots has {slots} free of {}, max_wal_senders has {senders} free of {}",
        facts.slots, facts.senders
    );
    if free < stream + 1 {
        report.add(
            Severity::Refuse,
            Code::NoRoom,
            format!("{numbers}. The first copy needs {} of each.", stream + 1),
            "Raise the setting that is too low and restart the server, or drop a slot that nothing uses.",
        );
    } else if free < stream + copies {
        report.add(
            Severity::Warn,
            Code::LittleRoom,
            format!(
                "{numbers}. {copies} copies at once need {} of each.",
                stream + copies
            ),
            &format!(
                "Copy at most {} tables at once, or raise the setting that is too low.",
                free - stream
            ),
        );
    }
}

fn publication(
    report: &mut Report,
    setup: &Setup,
    published: Option<PublicationFacts>,
    can_create: bool,
) {
    let provided = setup.ownership == Ownership::Provided;
    let Some(found) = published else {
        if provided {
            report.add(
                Severity::Refuse,
                Code::PublicationMissing,
                format!(
                    "The publication {} does not exist.",
                    setup.publication.quoted()
                ),
                "Run the setup script.",
            );
        } else if !can_create {
            report.add(
                Severity::Refuse,
                Code::CannotCreatePublication,
                "The role may not create a publication in this database.",
                "Grant the role CREATE on the database.",
            );
        }
        return;
    };
    if !(found.insert && found.update && found.delete) {
        report.add(
            Severity::Refuse,
            Code::PublicationPartial,
            "The publication leaves out inserts, updates or deletes, so the copy would drift from the source.",
            "Set the publication's publish option to 'insert, update, delete, truncate'.",
        );
    } else if !found.truncate {
        report.add(
            Severity::Warn,
            Code::PublicationNoTruncate,
            "The publication leaves out truncates: rows removed by TRUNCATE stay in the copy.",
            "Set the publication's publish option to 'insert, update, delete, truncate'.",
        );
    }
}

fn table(
    report: &mut Report,
    setup: &Setup,
    publication: Option<PublicationFacts>,
    name: &TableName,
    found: Option<TableFacts>,
    unpublished: &mut Vec<TableName>,
) {
    let mut refuse = |code, what: &str, fix: &str| {
        report.push(
            Severity::Refuse,
            code,
            Some(name),
            format!("{name} {what}"),
            fix,
        );
    };
    let Some(found) = found else {
        refuse(Code::TableMissing, "does not exist.", "");
        return;
    };
    if !found.ordinary {
        refuse(
            Code::NotATable,
            "is not a permanent table, or has a partition that is not one; its changes are not in the log.",
            "",
        );
        return;
    }
    // Its changes would come under names the stream does not know.
    let partition_names = found.partitioned && publication.is_some_and(|p| !p.via_root);
    if found.no_identity {
        refuse(
            Code::NoReplicaIdentity,
            "has no primary key or replica identity, or a partition of it has none. While it is in a publication, \
             UPDATE and DELETE on it fail for everyone.",
            "Add a primary key that is not deferrable, or set a replica identity. If the table is in a publication \
             already, take it out first.",
        );
    }
    if !found.readable {
        refuse(
            Code::NotReadable,
            "cannot be read by the role.",
            "Grant the role USAGE on the schema and SELECT on the table.",
        );
    }
    if found.row_security {
        refuse(
            Code::RowSecurity,
            "has row-level security that applies to the role. The first copy would miss rows, and the changes would \
             ignore the policies.",
            "Leave the table out.",
        );
    }
    if partition_names {
        refuse(
            Code::PartitionNames,
            "is partitioned, and the publication sends its changes under the partitions' names.",
            "Set publish_via_partition_root = true on the publication.",
        );
    }
    match (&setup.ownership, publication) {
        (Ownership::Managed { .. }, _) if !found.owned => refuse(
            Code::NotOwned,
            "is not owned by the role, so the engine cannot publish it.",
            "Make the publication yourself, or let the role own the table.",
        ),
        // Without `publish_via_partition_root` the source lists the partitions, never the table: said above.
        (Ownership::Provided, Some(_)) if !found.published && !partition_names => {
            refuse(
                Code::NotPublished,
                "is not in the publication.",
                "Add it to the publication.",
            );
            if !(found.no_identity || found.row_security) {
                unpublished.push(name.clone());
            }
        }
        _ => {}
    }
    if found.partly && publication.is_some() {
        refuse(
            Code::PartlyPublished,
            "has a row filter or a column list in the publication, so its changes would not match the first copy.",
            "Put the table into the publication whole.",
        );
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::num::NonZeroU16;

    use super::*;
    use crate::Identifier;

    /// A change to good facts, and the finding it must give.
    type Case = (fn(&mut Facts), Code, Severity);

    fn setup() -> Result<Setup, Box<dyn Error>> {
        Ok(Setup::new(
            Identifier::new("cdc")?,
            Identifier::new("sales")?,
            vec![TableName::new("public", "orders")?],
        )?)
    }

    fn managed() -> Result<Setup, Box<dyn Error>> {
        let mut setup = setup()?;
        setup.ownership = Ownership::Managed {
            database: Identifier::new("shop")?,
        };
        Ok(setup)
    }

    const TABLE: TableFacts = TableFacts {
        ordinary: true,
        partitioned: false,
        no_identity: false,
        readable: true,
        row_security: false,
        owned: false,
        published: true,
        partly: false,
    };
    const PUBLICATION: PublicationFacts = PublicationFacts {
        insert: true,
        update: true,
        delete: true,
        truncate: true,
        via_root: true,
    };

    fn good() -> Facts {
        Facts {
            version: 160_016,
            replica: false,
            logical: true,
            slot_wal_mb: Some(1024),
            slots: 10,
            slots_used: 0,
            senders: 10,
            senders_used: 0,
            managed_service: false,
            can_replicate: true,
            can_create: false,
            publication: Some(PUBLICATION),
            tables: vec![Some(TABLE)],
        }
    }

    /// What was found besides the note that every source gets.
    fn found(report: &Report) -> Vec<(Code, Severity)> {
        let mut found: Vec<_> = report
            .findings
            .iter()
            .map(|f| (f.code, f.severity))
            .collect();
        assert_eq!(found.pop(), Some((Code::LogKeptDuringCopy, Severity::Note)));
        found
    }

    #[test]
    fn a_good_source_passes() -> Result<(), Box<dyn Error>> {
        let report = check(&setup()?, &good());
        assert_eq!(found(&report), []);
        assert!(report.passes());
        assert_eq!(report.add_tables, None);
        Ok(())
    }

    #[test]
    fn each_fact_of_the_server_has_its_verdict() -> Result<(), Box<dyn Error>> {
        use Severity::{Refuse, Warn};
        let cases: [Case; 14] = [
            (|f| f.version = 120_022, Code::VersionTooOld, Refuse),
            (|f| f.version = 130_020, Code::VersionNotTested, Warn),
            (|f| f.version = 190_001, Code::VersionNotTested, Warn),
            (|f| f.replica = true, Code::IsReplica, Refuse),
            (|f| f.logical = false, Code::WalLevel, Refuse),
            (|f| f.slot_wal_mb = Some(-1), Code::WalUnbounded, Refuse),
            (|f| f.slot_wal_mb = None, Code::WalUnbounded, Refuse),
            (
                |f| f.can_replicate = false,
                Code::RoleCannotReplicate,
                Refuse,
            ),
            (|f| f.managed_service = true, Code::ServiceNotTested, Warn),
            (|f| f.slots_used = 9, Code::NoRoom, Refuse),
            // More in use than allowed: the setting was lowered while they ran.
            (|f| f.senders_used = 11, Code::NoRoom, Refuse),
            (|f| f.publication = None, Code::PublicationMissing, Refuse),
            (
                |f| {
                    f.publication = Some(PublicationFacts {
                        delete: false,
                        ..PUBLICATION
                    })
                },
                Code::PublicationPartial,
                Refuse,
            ),
            (
                |f| {
                    f.publication = Some(PublicationFacts {
                        truncate: false,
                        ..PUBLICATION
                    })
                },
                Code::PublicationNoTruncate,
                Warn,
            ),
        ];
        for (change, code, severity) in cases {
            let mut facts = good();
            change(&mut facts);
            let report = check(&setup()?, &facts);
            assert_eq!(found(&report), [(code, severity)]);
            assert_eq!(report.passes(), severity == Warn, "{code:?}");
        }
        Ok(())
    }

    #[test]
    fn the_right_to_replicate_is_named_as_the_service_names_it() -> Result<(), Box<dyn Error>> {
        let cannot = (Code::RoleCannotReplicate, Severity::Refuse);
        let not_tested = (Code::ServiceNotTested, Severity::Warn);
        for (service, right, findings) in [
            (Service::SelfManaged, "REPLICATION attribute", vec![cannot]),
            (
                Service::AmazonRds,
                "rds_replication",
                vec![cannot, not_tested],
            ),
            (
                Service::Other,
                "the right that the service has in its place",
                vec![cannot, not_tested],
            ),
        ] {
            let mut setup = setup()?;
            setup.service = service;
            let mut facts = good();
            facts.can_replicate = false;
            let report = check(&setup, &facts);
            assert_eq!(found(&report), findings, "{service:?}");
            let fix = report.findings.first().and_then(|f| f.fix.as_deref());
            assert!(fix.is_some_and(|f| f.contains(right)), "{fix:?}");

            facts.can_replicate = true;
            assert!(check(&setup, &facts).passes(), "{service:?}");
        }
        Ok(())
    }

    #[test]
    fn each_fact_of_a_table_has_its_verdict() -> Result<(), Box<dyn Error>> {
        let cases: [(TableFacts, Code, bool); 6] = [
            (
                TableFacts {
                    ordinary: false,
                    ..TABLE
                },
                Code::NotATable,
                false,
            ),
            (
                TableFacts {
                    no_identity: true,
                    ..TABLE
                },
                Code::NoReplicaIdentity,
                false,
            ),
            (
                TableFacts {
                    readable: false,
                    ..TABLE
                },
                Code::NotReadable,
                false,
            ),
            (
                TableFacts {
                    row_security: true,
                    ..TABLE
                },
                Code::RowSecurity,
                false,
            ),
            (
                TableFacts {
                    partly: true,
                    ..TABLE
                },
                Code::PartlyPublished,
                false,
            ),
            (
                TableFacts {
                    published: false,
                    ..TABLE
                },
                Code::NotPublished,
                true,
            ),
        ];
        for (table, code, adds) in cases {
            let mut facts = good();
            facts.tables = vec![Some(table)];
            let report = check(&setup()?, &facts);
            assert_eq!(found(&report), [(code, Severity::Refuse)]);
            assert_eq!(report.add_tables.is_some(), adds, "{code:?}");
            assert!(report.findings.iter().any(|f| f.table.is_some()));
        }
        let mut facts = good();
        facts.tables = vec![None];
        assert_eq!(
            found(&check(&setup()?, &facts)),
            [(Code::TableMissing, Severity::Refuse)]
        );
        Ok(())
    }

    #[test]
    fn a_table_that_must_not_be_published_is_in_no_statement() -> Result<(), Box<dyn Error>> {
        for table in [
            TableFacts {
                published: false,
                no_identity: true,
                ..TABLE
            },
            TableFacts {
                published: false,
                row_security: true,
                ..TABLE
            },
        ] {
            let mut facts = good();
            facts.tables = vec![Some(table)];
            assert_eq!(check(&setup()?, &facts).add_tables, None);
        }
        Ok(())
    }

    #[test]
    fn a_partitioned_table_needs_its_own_name_in_the_log() -> Result<(), Box<dyn Error>> {
        let mut facts = good();
        facts.publication = Some(PublicationFacts {
            via_root: false,
            ..PUBLICATION
        });
        facts.tables = vec![Some(TableFacts {
            partitioned: true,
            published: false,
            ..TABLE
        })];
        let report = check(&setup()?, &facts);
        assert_eq!(found(&report), [(Code::PartitionNames, Severity::Refuse)]);
        assert_eq!(report.add_tables, None);
        facts.publication = Some(PUBLICATION);
        let report = check(&setup()?, &facts);
        assert_eq!(found(&report), [(Code::NotPublished, Severity::Refuse)]);
        assert!(report.add_tables.is_some());
        Ok(())
    }

    #[test]
    fn a_managed_publication_needs_an_owner_who_may_create() -> Result<(), Box<dyn Error>> {
        let mut facts = good();
        facts.publication = None;
        assert_eq!(
            found(&check(&managed()?, &facts)),
            [
                (Code::CannotCreatePublication, Severity::Refuse),
                (Code::NotOwned, Severity::Refuse)
            ]
        );
        facts.can_create = true;
        facts.tables = vec![Some(TableFacts {
            owned: true,
            published: false,
            ..TABLE
        })];
        assert!(check(&managed()?, &facts).passes());
        Ok(())
    }

    #[test]
    fn a_managed_publication_is_not_judged_by_another_of_that_name() -> Result<(), Box<dyn Error>> {
        let mut facts = good();
        facts.publication = Some(PublicationFacts {
            insert: false,
            via_root: false,
            ..PUBLICATION
        });
        facts.tables = vec![Some(TableFacts {
            owned: true,
            partitioned: true,
            partly: true,
            ..TABLE
        })];
        facts.can_create = false;
        assert_eq!(
            found(&check(&managed()?, &facts)),
            [(Code::CannotCreatePublication, Severity::Refuse)]
        );
        facts.can_create = true;
        assert!(check(&managed()?, &facts).passes());
        Ok(())
    }

    #[test]
    fn an_accepted_unbounded_log_is_a_warning() -> Result<(), Box<dyn Error>> {
        let mut setup = setup()?;
        setup.unbounded_wal = UnboundedWal::Accepted;
        let mut facts = good();
        facts.slot_wal_mb = Some(-1);
        assert_eq!(
            found(&check(&setup, &facts)),
            [(Code::WalUnbounded, Severity::Warn)]
        );
        Ok(())
    }

    #[test]
    fn room_counts_the_streams_own_slot_once() -> Result<(), Box<dyn Error>> {
        let mut setup = setup()?;
        setup.parallel_copies = NonZeroU16::try_from(4)?;
        let mut facts = good();
        facts.slots_used = 6;
        let report = check(&setup, &facts);
        assert_eq!(found(&report), [(Code::LittleRoom, Severity::Warn)]);
        let fix = report.findings.first().and_then(|f| f.fix.as_deref());
        assert!(
            fix.is_some_and(|f| f.starts_with("Copy at most 3 tables")),
            "{fix:?}"
        );
        setup.has_slot = true;
        assert_eq!(found(&check(&setup, &facts)), []);
        Ok(())
    }

    #[test]
    fn an_answer_that_is_not_ours_is_refused_without_repeating_it() -> Result<(), Box<dyn Error>> {
        let setup = setup()?;
        for answer in ["", "secret", "{\"version\": \"secret\"}"] {
            let said = Facts::parse(&setup, answer).err().map(|e| e.to_string());
            assert_eq!(
                said.as_deref(),
                Some("the source gave an answer that is not the check's")
            );
        }
        Ok(())
    }
}
