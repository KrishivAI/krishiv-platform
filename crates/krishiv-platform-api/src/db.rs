// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! How the store's refusals become answers, and how times and JSON cross to the database.
//!
//! The workspace's `sqlx` has neither a time nor a JSON feature, so a time crosses as microseconds since the
//! epoch (`to_timestamp($n::bigint::float8 / 1000000)` in, `extract(epoch ...)` out) and a JSON value as text
//! cast to and from `jsonb`.
//!
//! **No internals in an answer**: the answer carries a fixed sentence, and what went wrong is the error's cause
//! ([`ApiError::with_cause`]), which the frame logs beside the support id.
//!
//! **No value in a cause**: the store's, the driver's and a parser's own text can quote a value of a row or a
//! parameter, so a cause is built from what cannot: the kind of failure, a SQLSTATE, the names of a constraint and
//! a table, a position.

use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};

/// The message of a `500 internal` the server made.
pub(crate) const INTERNAL_MESSAGE: &str =
    "This did not finish. Try again. If it keeps happening, send the support id to your admin.";

/// The message of a `503 unavailable` for a store that cannot be reached.
pub(crate) const UNAVAILABLE_MESSAGE: &str =
    "Krishiv is not available right now. Try again in a minute.";

/// A refusal of the store: `503 unavailable` when the database cannot be reached (the pool, the connection),
/// else `500 internal`; [`store_cause`] is the cause (never the store's text, never the message). Module crates map their store refusals
/// with it too, so the rule is one.
pub fn store_error(error: StoreError) -> ApiError {
    let unreachable = matches!(
        &error,
        StoreError::Database(
            sqlx::Error::PoolTimedOut
                | sqlx::Error::PoolClosed
                | sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
                | sqlx::Error::WorkerCrashed
        )
    );
    let api = if unreachable {
        ApiError::new(ErrorCode::Unavailable, UNAVAILABLE_MESSAGE)
    } else {
        ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
    };
    api.with_cause(store_cause(&error))
}

/// The cause of a `404` for a path segment that is not a workspace id: fixed text with the segment's length only.
/// A segment that is no id can still have an id's form (`customer-demo`), so its text is never logged.
#[must_use]
pub fn not_a_workspace_id(text: &str) -> Cause {
    Cause::new("a path segment of ")
        .number(text.len())
        .words(" bytes is not a workspace id")
}

/// What a store's failure was, without its text: the cause [`store_error`] keeps, for a crate that answers a
/// store refusal its own way.
#[must_use]
pub fn store_cause(error: &StoreError) -> Cause {
    match error {
        StoreError::Database(error) => database_cause(error),
        StoreError::Migrate(_) => Cause::new("migration: failed"),
        StoreError::Schema(_) => Cause::new("schema: refused"),
        StoreError::Refused(_) => Cause::new("the store refused an input"),
        StoreError::Release(_) => Cause::new("release: not <major>.<minor>"),
    }
}

/// What the driver's failure was, without its text (`database: ` and the kind, SQLSTATE and names).
#[must_use]
pub fn database_cause(error: &sqlx::Error) -> Cause {
    let database = Cause::new("database: ");
    match error {
        sqlx::Error::Database(refusal) => {
            let mut cause = database
                .words("SQLSTATE ")
                .sqlstate(refusal.code().as_deref());
            for (what, name) in [
                (", constraint ", refusal.constraint()),
                (", table ", refusal.table()),
            ] {
                if let Some(name) = name {
                    cause = cause.words(what).identifier(name);
                }
            }
            cause
        }
        sqlx::Error::Io(e) => database.words("i/o: ").io_kind(e.kind()),
        sqlx::Error::PoolTimedOut => database.words("no connection in time"),
        sqlx::Error::PoolClosed => database.words("the pool is closed"),
        sqlx::Error::Tls(_) => database.words("TLS failed"),
        sqlx::Error::Protocol(_) => database.words("protocol error"),
        sqlx::Error::WorkerCrashed => database.words("a driver task crashed"),
        sqlx::Error::RowNotFound => database.words("no row where one was expected"),
        sqlx::Error::ColumnNotFound(_) => database.words("a column is missing"),
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_) => {
            database.words("a value did not decode")
        }
        sqlx::Error::Encode(_) => database.words("a value did not encode"),
        _ => database.words("the driver failed"),
    }
}

/// What a JSON failure was and where, without the parser's text, which can quote a value (`JSON: ` and the kind). A
/// value read from a tree has no place in a text, so its cause names none.
#[must_use]
pub fn json_cause(error: &serde_json::Error) -> Cause {
    let cause = Cause::new("JSON: ").words(match error.classify() {
        serde_json::error::Category::Io => "i/o",
        serde_json::error::Category::Syntax => "a syntax error",
        serde_json::error::Category::Data => "a value of the wrong shape",
        serde_json::error::Category::Eof => "the text ends early",
    });
    if error.line() == 0 {
        return cause;
    }
    cause
        .words(" at line ")
        .number(error.line())
        .words(" column ")
        .number(error.column())
}

/// A refusal of a statement.
pub(crate) fn sql_error(error: sqlx::Error) -> ApiError {
    store_error(StoreError::from(error))
}

/// Reads a stored JSON text.
pub(crate) fn json(text: Option<&str>) -> Result<Option<serde_json::Value>, ApiError> {
    text.map(serde_json::from_str)
        .transpose()
        .map_err(|e: serde_json::Error| {
            ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE).with_cause(
                Cause::new("a stored JSON value does not parse at line ")
                    .number(e.line())
                    .words(" column ")
                    .number(e.column()),
            )
        })
}

/// RFC 3339 text of a stored time in microseconds.
///
/// # Errors
/// `500 internal` for a time outside jiff's range (the cause names it).
pub fn time_text(micros: i64) -> Result<String, ApiError> {
    jiff::Timestamp::from_microsecond(micros)
        .map(|t| t.to_string())
        .map_err(|_| {
            ApiError::new(ErrorCode::Internal, INTERNAL_MESSAGE)
                .with_cause("a stored time is out of range")
        })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::*;

    #[test]
    fn a_json_cause_says_the_kind_and_the_place_and_no_value() {
        let of = |text: &str| {
            serde_json::from_str::<u32>(text)
                .err()
                .map(|e| json_cause(&e).as_str().to_owned())
        };
        assert_eq!(
            of("\"hunter2\"").as_deref(),
            Some("JSON: a value of the wrong shape at line 1 column 9")
        );
        assert_eq!(
            of("\n[").as_deref(),
            Some("JSON: a value of the wrong shape at line 2 column 0")
        );
        assert_eq!(
            of("").as_deref(),
            Some("JSON: the text ends early at line 1 column 0")
        );
        let tree = serde_json::from_value::<u32>(serde_json::Value::from("hunter2"));
        assert_eq!(
            tree.err().map(|e| json_cause(&e).as_str().to_owned()),
            Some("JSON: a value of the wrong shape".to_owned())
        );
    }

    /// A refusal whose message quotes a value, as the database's own do.
    #[derive(Debug)]
    struct Refusal {
        named: bool,
    }

    impl fmt::Display for Refusal {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("key (name)=(hunter2) already exists")
        }
    }

    impl Error for Refusal {}

    impl DatabaseError for Refusal {
        fn message(&self) -> &str {
            "key (name)=(hunter2) already exists"
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            self.named.then_some(Cow::Borrowed("23505"))
        }

        fn constraint(&self) -> Option<&str> {
            self.named.then_some("things_name_key")
        }

        fn table(&self) -> Option<&str> {
            self.named.then_some("things")
        }

        fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::UniqueViolation
        }
    }

    #[test]
    fn a_database_refusal_keeps_its_code_and_names_never_its_text() {
        let cause = |named| {
            sql_error(sqlx::Error::Database(Box::new(Refusal { named })))
                .cause()
                .map(|c| c.as_str().to_owned())
        };
        assert_eq!(
            cause(true).as_deref(),
            Some("database: SQLSTATE 23505, constraint things_name_key, table things")
        );
        assert_eq!(cause(false).as_deref(), Some("database: SQLSTATE unknown"));
    }

    #[test]
    fn a_store_refusal_names_nothing_inside() {
        let refused = store_error(StoreError::Refused("a label may not be 'hunter2'".into()));
        assert_eq!(refused.code(), ErrorCode::Internal);
        assert_eq!(refused.message(), INTERNAL_MESSAGE);
        assert_eq!(
            refused.cause().map(Cause::as_str),
            Some("the store refused an input")
        );
        let schema = store_error(StoreError::Schema("hunter2".into()));
        assert_eq!(schema.cause().map(Cause::as_str), Some("schema: refused"));
        let release = store_error(StoreError::Release("hunter2".into()));
        assert_eq!(
            release.cause().map(Cause::as_str),
            Some("release: not <major>.<minor>")
        );
        let protocol = sql_error(sqlx::Error::Protocol("hunter2".into()));
        assert_eq!(
            protocol.cause().map(Cause::as_str),
            Some("database: protocol error")
        );
        let io = sql_error(sqlx::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "hunter2",
        )));
        assert_eq!(io.code(), ErrorCode::Unavailable);
        assert_eq!(
            io.cause().map(Cause::as_str),
            Some("database: i/o: connection reset")
        );
        for (error, cause) in [
            (sqlx::Error::PoolClosed, "the pool is closed"),
            (sqlx::Error::Tls("hunter2".into()), "TLS failed"),
            (sqlx::Error::WorkerCrashed, "a driver task crashed"),
            (sqlx::Error::RowNotFound, "no row where one was expected"),
            (
                sqlx::Error::ColumnNotFound("hunter2".into()),
                "a column is missing",
            ),
            (
                sqlx::Error::Decode("hunter2".into()),
                "a value did not decode",
            ),
            (
                sqlx::Error::Encode("hunter2".into()),
                "a value did not encode",
            ),
            (
                sqlx::Error::InvalidArgument("hunter2".into()),
                "the driver failed",
            ),
        ] {
            assert_eq!(
                sql_error(error).cause().map(Cause::as_str),
                Some(format!("database: {cause}").as_str())
            );
        }
        let pool = sql_error(sqlx::Error::PoolTimedOut);
        assert_eq!(pool.code(), ErrorCode::Unavailable);
        assert_eq!(pool.message(), UNAVAILABLE_MESSAGE);
        let parsed = json(Some("[")).err().map(|e| e.message().to_owned());
        assert_eq!(parsed.as_deref(), Some(INTERNAL_MESSAGE));
        let time = time_text(i64::MAX).err().map(|e| e.message().to_owned());
        assert_eq!(time.as_deref(), Some(INTERNAL_MESSAGE));
    }
}
