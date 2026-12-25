// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The setup check: whether a source database can feed a change stream, and what its admin must change first.
//!
//! [`script`] is what the admin runs before; [`check_setup`] judges what the source then says of itself.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::time::Duration;

/// The first version with `max_slot_wal_keep_size`: before it no slot can be bounded.
const OLDEST_VERSION: u32 = 130_000;

/// The first version that sends a transaction before it ends, so a huge one does not have to be kept whole.
const STREAMING_VERSION: u32 = 140_000;

/// A table of the source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceTable {
    /// Its schema, as the source spells it.
    pub schema: String,
    /// Its name, as the source spells it.
    pub name: String,
}

impl SourceTable {
    /// The name as SQL, always quoted: a plain word can be a keyword in one version and not in another.
    #[must_use]
    pub fn sql(&self) -> String {
        format!("{}.{}", quoted(&self.schema), quoted(&self.name))
    }
}

/// How the source names the row that an update or a delete changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowIdentity {
    /// By the primary key, or a unique index chosen for it. A deferrable primary key does not count: the source does
    /// not use one for this.
    Key,
    /// By the whole old row (`REPLICA IDENTITY FULL`).
    Full,
    /// Not at all: no key, or `REPLICA IDENTITY NOTHING`.
    Missing,
}

/// What the source says of one chosen table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableFacts {
    /// Which table.
    pub table: SourceTable,
    /// Our role may read it: `USAGE` on the schema and `SELECT` on the table.
    pub readable: bool,
    /// How a changed row is named.
    pub identity: RowIdentity,
    /// The table has row-level security that applies to our role.
    pub row_security: bool,
}

/// The publication that the stream is to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// The tables under whose names it sends changes (`pg_publication_tables`). A partitioned table is one of them only
    /// with `publish_via_partition_root`; without it, its partitions are.
    pub tables: BTreeSet<SourceTable>,
    /// Those of them that it sends only some rows or some columns of.
    pub filtered: BTreeSet<SourceTable>,
    /// It sends inserts, updates, deletes and truncates, all four.
    pub every_change: bool,
}

/// A limit of the source, and how much of it is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// The setting.
    pub max: u32,
    /// Taken now, by anyone.
    pub used: u32,
}

impl Limit {
    /// What is left of it.
    #[must_use]
    pub const fn free(self) -> u32 {
        self.max.saturating_sub(self.used)
    }
}

/// What the source says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    /// `server_version_num`.
    pub version: u32,
    /// The server is a plain Postgres, the only kind that streams were tried on. False for a managed service, and when
    /// it is not clear what runs it.
    pub plain: bool,
    /// The server is a replica (`pg_is_in_recovery()`).
    pub replica: bool,
    /// `wal_level` is `logical`.
    pub logical: bool,
    /// The bytes of log kept for a slot at most (`max_slot_wal_keep_size`); none without a bound.
    pub bound: Option<u64>,
    /// After this long without a reader the source itself invalidates a slot; none when it does not.
    pub idle_limit: Option<Duration>,
    /// Our role may open a replication connection.
    pub replication: bool,
    /// `max_replication_slots`.
    pub slots: Limit,
    /// `max_wal_senders`.
    pub senders: Limit,
    /// The publication; none when there is none of that name.
    pub publication: Option<Publication>,
    /// The chosen tables that the source has.
    pub tables: Vec<TableFacts>,
}

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupRequest {
    /// The role that the stream signs in with.
    pub role: String,
    /// The publication to read.
    pub publication: String,
    /// The chosen tables.
    pub tables: BTreeSet<SourceTable>,
    /// How many tables are copied at the same time at the start.
    pub copies: NonZeroU32,
    /// Someone with the right to said that a slot without a bound is acceptable here.
    pub allow_unbounded: bool,
}

/// Something the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupFinding {
    /// No table was chosen.
    NoTables,
    /// The server is a replica. The stream reads from the primary only.
    Replica,
    /// A managed service, or something else that streams were not tried on.
    UnknownService,
    /// The server is older than any that can bound a slot.
    TooOld {
        /// Its `server_version_num`.
        version: u32,
    },
    /// The server sends a transaction only once it has ended, so a huge one is kept whole until then.
    NoStreaming {
        /// Its `server_version_num`.
        version: u32,
    },
    /// `wal_level` is not `logical`. Changing it restarts the database.
    NotLogical,
    /// Nothing bounds the log that a slot keeps, so a stopped stream can fill the source's disk.
    Unbounded {
        /// It was accepted for this source.
        accepted: bool,
    },
    /// The source removes a slot that nobody reads for this long, which bounds how long a stream can be paused.
    IdleLimit {
        /// How long.
        after: Duration,
    },
    /// The role may not replicate.
    NoReplication,
    /// The source has no room for the stream and its first copies: one slot and one sender each.
    Room {
        /// `max_replication_slots`.
        slots: Limit,
        /// `max_wal_senders`.
        senders: Limit,
        /// How many tables can be copied at the same time; with none, the stream cannot start.
        copies: u32,
    },
    /// There is no publication of that name.
    NoPublication,
    /// The publication leaves out some kinds of change, so the copy would drift from the source without an error.
    PartialPublication,
    /// The publication sends tables that were not chosen. They are read and thrown away.
    ExtraTables(Vec<SourceTable>),
    /// The source has no such table, or hides it from the role.
    NoTable(SourceTable),
    /// The role may not read the table.
    Unreadable(SourceTable),
    /// The table is not in the publication.
    Unpublished(SourceTable),
    /// The publication sends only some rows or columns of the table, so the copy would drift without an error.
    Filtered(SourceTable),
    /// The table has no key. Publishing it would make the source's own updates and deletes of it fail.
    NoIdentity(SourceTable),
    /// Row-level security applies to our role: the first copy would miss rows that the slot then sends.
    RowSecurity(SourceTable),
}

impl SetupFinding {
    /// The stream cannot be made while this holds. The others are warnings.
    #[must_use]
    pub const fn refuses(&self) -> bool {
        match self {
            Self::UnknownService
            | Self::NoStreaming { .. }
            | Self::IdleLimit { .. }
            | Self::ExtraTables(_) => false,
            Self::Unbounded { accepted } => !*accepted,
            Self::Room { copies, .. } => *copies == 0,
            Self::NoTables
            | Self::Replica
            | Self::TooOld { .. }
            | Self::NotLogical
            | Self::NoReplication
            | Self::NoPublication
            | Self::PartialPublication
            | Self::NoTable(_)
            | Self::Unreadable(_)
            | Self::Unpublished(_)
            | Self::Filtered(_)
            | Self::NoIdentity(_)
            | Self::RowSecurity(_) => true,
        }
    }

    /// What the source's admin runs to put it right, where one statement does. A managed service can want its own
    /// way for the server's settings and for the role.
    #[must_use]
    pub fn statement(&self, request: &SetupRequest) -> Option<String> {
        let role = quoted(&request.role);
        let publication = quoted(&request.publication);
        match self {
            Self::NotLogical => Some("ALTER SYSTEM SET wal_level = 'logical';".to_owned()),
            Self::NoReplication => Some(format!("ALTER ROLE {role} REPLICATION;")),
            Self::NoPublication => create_publication(request),
            Self::PartialPublication => Some(format!(
                "ALTER PUBLICATION {publication} SET (publish = 'insert, update, delete, truncate');"
            )),
            Self::Unreadable(table) => Some(format!(
                "GRANT USAGE ON SCHEMA {} TO {role};\nGRANT SELECT ON {} TO {role};",
                quoted(&table.schema),
                table.sql()
            )),
            Self::Unpublished(table) => Some(format!(
                "ALTER PUBLICATION {publication} ADD TABLE {};",
                table.sql()
            )),
            // `SET TABLE` would do it in one, but it also drops every table that it does not name.
            Self::Filtered(table) => Some(format!(
                "ALTER PUBLICATION {publication} DROP TABLE {0};\nALTER PUBLICATION {publication} ADD TABLE {0};",
                table.sql()
            )),
            // The way that works for every table. A primary key is better: this one logs the whole old row each time.
            Self::NoIdentity(table) => Some(format!(
                "ALTER TABLE {} REPLICA IDENTITY FULL;",
                table.sql()
            )),
            Self::NoTables
            | Self::Replica
            | Self::UnknownService
            | Self::TooOld { .. }
            | Self::NoStreaming { .. }
            | Self::Unbounded { .. }
            | Self::IdleLimit { .. }
            | Self::Room { .. }
            | Self::ExtraTables(_)
            | Self::NoTable(_)
            | Self::RowSecurity(_) => None,
        }
    }
}

/// What stands between the source and the stream that `request` asks for: the server first, then the publication, then
/// the tables by name. Empty when nothing does.
#[must_use]
pub fn check_setup(request: &SetupRequest, source: &SourceFacts) -> Vec<SetupFinding> {
    let mut found = server(request, source);
    if request.tables.is_empty() {
        found.push(SetupFinding::NoTables);
    }
    match &source.publication {
        None => found.push(SetupFinding::NoPublication),
        Some(publication) => {
            if !publication.every_change {
                found.push(SetupFinding::PartialPublication);
            }
            let extra: Vec<_> = publication
                .tables
                .difference(&request.tables)
                .cloned()
                .collect();
            if !extra.is_empty() {
                found.push(SetupFinding::ExtraTables(extra));
            }
        }
    }
    for table in &request.tables {
        let Some(facts) = source.tables.iter().find(|facts| facts.table == *table) else {
            found.push(SetupFinding::NoTable(table.clone()));
            continue;
        };
        if !facts.readable {
            found.push(SetupFinding::Unreadable(table.clone()));
        }
        if facts.identity == RowIdentity::Missing {
            found.push(SetupFinding::NoIdentity(table.clone()));
        }
        if facts.row_security {
            found.push(SetupFinding::RowSecurity(table.clone()));
        }
        if let Some(publication) = &source.publication {
            if !publication.tables.contains(table) {
                found.push(SetupFinding::Unpublished(table.clone()));
            } else if publication.filtered.contains(table) {
                found.push(SetupFinding::Filtered(table.clone()));
            }
        }
    }
    found
}

/// What is wrong with the server itself.
fn server(request: &SetupRequest, source: &SourceFacts) -> Vec<SetupFinding> {
    let mut found = Vec::new();
    let version = source.version;
    if source.replica {
        found.push(SetupFinding::Replica);
    }
    if !source.plain {
        found.push(SetupFinding::UnknownService);
    }
    if version < OLDEST_VERSION {
        found.push(SetupFinding::TooOld { version });
    } else if version < STREAMING_VERSION {
        found.push(SetupFinding::NoStreaming { version });
    }
    if !source.logical {
        found.push(SetupFinding::NotLogical);
    }
    if source.bound.is_none() {
        found.push(SetupFinding::Unbounded {
            accepted: request.allow_unbounded,
        });
    }
    if let Some(after) = source.idle_limit {
        found.push(SetupFinding::IdleLimit { after });
    }
    if !source.replication {
        found.push(SetupFinding::NoReplication);
    }
    // One of each is the stream's own.
    let copies = source
        .slots
        .free()
        .min(source.senders.free())
        .saturating_sub(1);
    if copies < request.copies.get() {
        found.push(SetupFinding::Room {
            slots: source.slots,
            senders: source.senders,
            copies,
        });
    }
    found
}

/// What the source's admin runs before the check: the role with the least it needs, and the publication. It sets no
/// password, so the role cannot sign in with one until the admin has: a stand-in would be a password that anyone can
/// guess. None when no table was chosen.
#[must_use]
pub fn script(request: &SetupRequest) -> Option<String> {
    let publication = create_publication(request)?;
    let role = quoted(&request.role);
    let schemas: BTreeSet<_> = request.tables.iter().map(|table| &table.schema).collect();
    let mut sql = format!(
        "-- The role has no password yet. Set one after this, for example with \\password in psql.\n\
         CREATE ROLE {role} LOGIN REPLICATION;\n"
    );
    for schema in schemas {
        let _ = writeln!(sql, "GRANT USAGE ON SCHEMA {} TO {role};", quoted(schema));
    }
    let _ = writeln!(sql, "GRANT SELECT ON {} TO {role};", list(&request.tables));
    let _ = writeln!(sql, "{publication}");
    Some(sql)
}

/// The statement that makes the publication for exactly the chosen tables; none without a table.
fn create_publication(request: &SetupRequest) -> Option<String> {
    (!request.tables.is_empty()).then(|| {
        format!(
            "CREATE PUBLICATION {} FOR TABLE {};",
            quoted(&request.publication),
            list(&request.tables)
        )
    })
}

fn list(tables: &BTreeSet<SourceTable>) -> String {
    let names: Vec<_> = tables.iter().map(SourceTable::sql).collect();
    names.join(", ")
}

/// `name` as a quoted SQL identifier.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str) -> SourceTable {
        SourceTable {
            schema: "public".to_owned(),
            name: name.to_owned(),
        }
    }

    fn request() -> SetupRequest {
        SetupRequest {
            role: "krishiv_cdc".to_owned(),
            publication: "krishiv_shop".to_owned(),
            tables: BTreeSet::from([table("orders"), table("customers")]),
            copies: NonZeroU32::MIN.saturating_add(3),
            allow_unbounded: false,
        }
    }

    fn facts(name: &str) -> TableFacts {
        TableFacts {
            table: table(name),
            readable: true,
            identity: RowIdentity::Key,
            row_security: false,
        }
    }

    /// A source that is ready for [`request`], with exactly the room it needs.
    fn source() -> SourceFacts {
        SourceFacts {
            version: 160_016,
            plain: true,
            replica: false,
            logical: true,
            bound: Some(100 << 30),
            idle_limit: None,
            replication: true,
            slots: Limit { max: 10, used: 5 },
            senders: Limit { max: 10, used: 5 },
            publication: Some(Publication {
                tables: request().tables,
                filtered: BTreeSet::new(),
                every_change: true,
            }),
            tables: vec![facts("orders"), facts("customers")],
        }
    }

    /// What the check finds after `change`, and whether it refuses.
    fn found(change: impl FnOnce(&mut SourceFacts)) -> (Vec<SetupFinding>, bool) {
        let mut source = source();
        change(&mut source);
        let found = check_setup(&request(), &source);
        let refused = found.iter().any(SetupFinding::refuses);
        (found, refused)
    }

    #[test]
    fn a_ready_source_has_no_findings() {
        assert_eq!(found(|_| {}), (vec![], false));
    }

    #[test]
    fn the_server_is_refused_for_what_a_stream_cannot_do_without() {
        assert_eq!(
            found(|s| s.replica = true),
            (vec![SetupFinding::Replica], true)
        );
        assert_eq!(
            found(|s| s.logical = false),
            (vec![SetupFinding::NotLogical], true)
        );
        assert_eq!(
            found(|s| s.replication = false),
            (vec![SetupFinding::NoReplication], true)
        );
    }

    #[test]
    fn an_unknown_service_is_warned_of() {
        assert_eq!(
            found(|s| s.plain = false),
            (vec![SetupFinding::UnknownService], false)
        );
    }

    #[test]
    fn a_table_without_a_key_can_be_named_by_its_whole_row() {
        assert_eq!(
            SetupFinding::NoIdentity(table("orders"))
                .statement(&request())
                .as_deref(),
            Some("ALTER TABLE \"public\".\"orders\" REPLICA IDENTITY FULL;")
        );
    }

    #[test]
    fn a_version_before_13_is_refused_and_13_is_warned_of() {
        let at = |version| found(|s| s.version = version);
        assert_eq!(
            at(129_999),
            (vec![SetupFinding::TooOld { version: 129_999 }], true)
        );
        let version = 130_000;
        assert_eq!(
            at(version),
            (vec![SetupFinding::NoStreaming { version }], false)
        );
        assert_eq!(at(140_000), (vec![], false));
    }

    #[test]
    fn a_source_without_a_bound_is_refused_until_it_is_accepted() {
        let refused = SetupFinding::Unbounded { accepted: false };
        assert_eq!(found(|s| s.bound = None), (vec![refused], true));

        let accepting = SetupRequest {
            allow_unbounded: true,
            ..request()
        };
        let unbounded = SourceFacts {
            bound: None,
            ..source()
        };
        let warned = check_setup(&accepting, &unbounded);
        assert_eq!(warned, [SetupFinding::Unbounded { accepted: true }]);
        assert!(!warned[0].refuses());
    }

    #[test]
    fn a_source_that_drops_idle_slots_is_warned_of() {
        let after = Duration::from_hours(40);
        assert_eq!(
            found(|s| s.idle_limit = Some(after)),
            (vec![SetupFinding::IdleLimit { after }], false)
        );
    }

    #[test]
    fn room_counts_the_scarcer_limit_and_keeps_one_for_the_stream() {
        let of = |slots, senders| {
            let (found, refused) = found(|s| {
                s.slots.used = slots;
                s.senders.used = senders;
            });
            let copies: Vec<_> = found
                .iter()
                .filter_map(|finding| match finding {
                    SetupFinding::Room { copies, .. } => Some(*copies),
                    _ => None,
                })
                .collect();
            assert_eq!(copies.len(), found.len(), "only room: {found:?}");
            let copies = copies.first().copied();
            (copies, refused)
        };
        assert_eq!(of(5, 5), (None, false));
        assert_eq!(of(6, 0), (Some(3), false));
        assert_eq!(of(0, 8), (Some(1), false));
        assert_eq!(of(9, 0), (Some(0), true));
        // More taken than the setting allows, as after it was lowered.
        assert_eq!(of(0, 12), (Some(0), true));
    }

    #[test]
    fn a_missing_publication_is_one_finding_and_not_one_for_each_table() {
        let (found, refused) = found(|s| s.publication = None);
        assert_eq!(found, [SetupFinding::NoPublication]);
        assert!(refused);
        assert_eq!(
            found[0].statement(&request()).as_deref(),
            Some(
                "CREATE PUBLICATION \"krishiv_shop\" FOR TABLE \"public\".\"customers\", \"public\".\"orders\";"
            )
        );
    }

    #[test]
    fn a_publication_must_send_the_chosen_tables_and_every_change() {
        let publication = |names: &[&str], every_change| {
            found(|s| {
                s.publication = Some(Publication {
                    tables: names.iter().map(|name| table(name)).collect(),
                    filtered: BTreeSet::new(),
                    every_change,
                });
            })
        };
        let missing = SetupFinding::Unpublished(table("orders"));
        assert_eq!(
            publication(&["customers"], true),
            (vec![missing.clone()], true)
        );
        assert_eq!(
            missing.statement(&request()).as_deref(),
            Some("ALTER PUBLICATION \"krishiv_shop\" ADD TABLE \"public\".\"orders\";")
        );
        assert_eq!(
            publication(&["customers", "orders"], false),
            (vec![SetupFinding::PartialPublication], true)
        );
        assert_eq!(
            publication(&["customers", "orders", "staff"], true),
            (vec![SetupFinding::ExtraTables(vec![table("staff")])], false)
        );
    }

    #[test]
    fn a_publication_that_filters_a_chosen_table_is_refused() {
        let filtering = |name: &str| {
            found(|s| {
                if let Some(publication) = &mut s.publication {
                    publication.tables.insert(table(name));
                    publication.filtered.insert(table(name));
                }
            })
        };
        let filtered = SetupFinding::Filtered(table("orders"));
        assert_eq!(filtering("orders"), (vec![filtered.clone()], true));
        assert_eq!(
            filtered.statement(&request()).as_deref(),
            Some(
                "ALTER PUBLICATION \"krishiv_shop\" DROP TABLE \"public\".\"orders\";\n\
                 ALTER PUBLICATION \"krishiv_shop\" ADD TABLE \"public\".\"orders\";"
            )
        );
        // One that was not chosen is thrown away whole.
        assert_eq!(
            filtering("staff"),
            (vec![SetupFinding::ExtraTables(vec![table("staff")])], false)
        );
    }

    #[test]
    fn a_table_is_refused_for_each_reason_of_its_own() {
        let (found, refused) = found(|s| {
            s.tables = vec![TableFacts {
                readable: false,
                identity: RowIdentity::Missing,
                row_security: true,
                ..facts("orders")
            }];
        });
        assert_eq!(
            found,
            [
                SetupFinding::NoTable(table("customers")),
                SetupFinding::Unreadable(table("orders")),
                SetupFinding::NoIdentity(table("orders")),
                SetupFinding::RowSecurity(table("orders")),
            ]
        );
        assert!(refused && found.iter().all(SetupFinding::refuses));
    }

    #[test]
    fn the_whole_row_is_an_identity() {
        assert_eq!(
            found(|s| s.tables[0].identity = RowIdentity::Full),
            (vec![], false)
        );
    }

    #[test]
    fn the_script_grants_the_least_and_names_each_schema_once() {
        assert_eq!(
            script(&request()).as_deref(),
            Some(
                "-- The role has no password yet. Set one after this, for example with \\password in psql.\n\
                 CREATE ROLE \"krishiv_cdc\" LOGIN REPLICATION;\n\
                 GRANT USAGE ON SCHEMA \"public\" TO \"krishiv_cdc\";\n\
                 GRANT SELECT ON \"public\".\"customers\", \"public\".\"orders\" TO \"krishiv_cdc\";\n\
                 CREATE PUBLICATION \"krishiv_shop\" FOR TABLE \"public\".\"customers\", \"public\".\"orders\";\n"
            )
        );
    }

    #[test]
    fn without_a_table_there_is_no_script_and_the_check_refuses() {
        let empty = SetupRequest {
            tables: BTreeSet::new(),
            ..request()
        };
        assert_eq!(script(&empty), None);
        assert_eq!(SetupFinding::NoPublication.statement(&empty), None);
        assert!(check_setup(&empty, &source()).contains(&SetupFinding::NoTables));
    }

    #[test]
    fn a_quote_in_a_name_cannot_end_it() {
        assert_eq!(
            table("x\"; DROP TABLE y; --").sql(),
            "\"public\".\"x\"\"; DROP TABLE y; --\""
        );
    }
}
