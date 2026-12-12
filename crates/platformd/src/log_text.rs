// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! An error's text for [`crate::serve::log`], the free-text lines of `serve`, without the database's own words.
//!
//! Postgres can quote a row's value in an error's message (`invalid input syntax for type uuid: "..."`), and the
//! driver can in its own. So the part of an error that comes from the driver is written as [`database_cause`]
//! writes it: the kind of failure, a SQLSTATE, the names of a constraint and a table. The rest of the text, which
//! this repository's error types made, is kept.

use std::error::Error;

use krishiv_platform_api::database_cause;

use crate::serve::log;

/// Writes the line of an error: every error that can hold the database's words is logged through this, not by
/// [`log`] with its text. `context` goes before the text.
pub(crate) fn log_error(event: &str, context: Option<&str>, error: &(dyn Error + 'static)) {
    log(event, &detail(context, error));
}

/// The `detail` of [`log_error`]'s line.
fn detail(context: Option<&str>, error: &(dyn Error + 'static)) -> String {
    let text = error_text(error);
    context.map_or_else(|| text.clone(), |context| format!("{context}: {text}"))
}

/// `error`'s text with the driver's words replaced (see the module doc).
///
/// It finds the driver's error as a [`source`](Error::source): an error type that shows a `sqlx::Error` without
/// naming it as its source (`#[error(transparent)]` over it, or its text put in a `String`) is not covered. None of
/// the types `serve` logs does that ([`StoreError`](krishiv_platform_store::StoreError),
/// [`ServeError`](crate::serve::ServeError)).
pub(crate) fn error_text(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut next = Some(error);
    while let Some(at) = next {
        if let Some(driver) = at.downcast_ref::<sqlx::Error>() {
            let cause = database_cause(driver);
            let cause = cause.as_str();
            // `StoreError` writes `database: ` itself.
            let said = cause.strip_prefix("database: ").unwrap_or(cause);
            text = text.replace(&driver.to_string(), said);
            break;
        }
        next = at.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use krishiv_platform_catalog::samples::sweep::SweepError;
    use krishiv_platform_store::StoreError;

    use super::*;
    use crate::serve::ServeError;

    fn driver() -> sqlx::Error {
        sqlx::Error::Protocol("value hunter2".into())
    }

    #[test]
    fn the_drivers_words_are_replaced_at_any_depth() {
        assert!(driver().to_string().contains("hunter2"));
        let store = || StoreError::Database(driver());
        for (error, text) in [
            (Box::new(driver()) as Box<dyn Error>, "protocol error"),
            (Box::new(store()), "database: protocol error"),
            (
                Box::new(ServeError::Store(store())),
                "the store: database: protocol error",
            ),
            (
                Box::new(ServeError::Sweep(SweepError::Store(driver()))),
                "the samples sweep: sample sweep: protocol error",
            ),
            (
                Box::new(ServeError::Sweep(SweepError::Transaction(store()))),
                "the samples sweep: sample sweep: database: protocol error",
            ),
        ] {
            assert_eq!(error_text(error.as_ref()), text);
        }
    }

    #[test]
    fn a_logged_error_is_the_replaced_text_after_its_context() {
        let error = StoreError::Database(driver());
        assert_eq!(detail(None, &error), "database: protocol error");
        assert_eq!(
            detail(Some("samples"), &error),
            "samples: database: protocol error"
        );
    }

    #[test]
    fn an_error_without_the_driver_keeps_its_text() {
        let error = ServeError::Store(StoreError::Refused("a bad label".to_owned()));
        assert_eq!(error_text(&error), "the store: a bad label");
    }

    /// The database's own refusal, whose message quotes the value.
    #[tokio::test]
    async fn a_refusal_of_postgres_is_its_sqlstate() -> Result<(), Box<dyn Error>> {
        let db = krishiv_platform_testkit::TestDb::new().await?;
        let mut tx = db.store.organization(uuid::Uuid::new_v4()).await?;
        let refused = sqlx::query("SELECT $1::text::uuid")
            .bind("hunter2")
            .execute(&mut *tx)
            .await;
        let Err(refused) = refused else {
            return Err("Postgres took a malformed uuid".into());
        };
        let error = StoreError::Database(refused);
        assert!(error.to_string().contains("hunter2"), "{error}");
        assert_eq!(error_text(&error), "database: SQLSTATE 22P02");
        Ok(())
    }
}
