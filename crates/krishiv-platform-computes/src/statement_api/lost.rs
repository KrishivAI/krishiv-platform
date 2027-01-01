// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program's log lines for what no answer tells: a statement's state that could not be saved, and a call to a
//! member's engine that failed after the caller was answered, or that no caller waits for. Each line names the
//! statement and holds no text of the engine's or the database's ([`Cause`]).

use std::time::Duration;

use krishiv_platform_api::store_cause;
use krishiv_platform_store::StoreError;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use super::engine::{CANCEL_CALL, NoAnswer, RELEASE_CALL, StatementEngine, Target};

/// `statement <id>: ` and the cause.
fn of(statement: Uuid, cause: &Cause) -> Cause {
    Cause::new("statement ")
        .plain(&statement.to_string())
        .words(": ")
        .cause(cause)
}

/// Logs the write of a statement's state that failed. The row stays as it was: the housekeeping ends it later.
pub(super) fn unless_saved<T>(statement: Uuid, saved: Result<T, StoreError>) {
    if let Err(e) = saved {
        let cause = of(statement, &store_cause(&e));
        tracing::warn!(cause = %cause, "a statement's state was not saved");
    }
}

/// Logs why the housekeeping learned nothing of a statement from its member.
pub(super) fn no_progress(statement: Uuid, target: &Target, NoAnswer(cause): &NoAnswer) {
    let cause = Cause::new("member ")
        .plain(&target.member_id.to_string())
        .words(": ")
        .cause(cause);
    tracing::warn!(cause = %of(statement, &cause), "a statement's engine did not say where it is");
}

/// Cancels the operation within [`CANCEL_CALL`], and logs a cancel the engine did not take.
pub(super) async fn cancel(engine: &dyn StatementEngine, statement: Uuid, target: &Target) {
    let cause = match tokio::time::timeout(CANCEL_CALL, engine.cancel(target)).await {
        Ok(Ok(_)) => return,
        Ok(Err(NoAnswer(cause))) => cause,
        Err(_) => late(CANCEL_CALL),
    };
    tracing::warn!(cause = %of(statement, &cause), "a statement's engine did not take the cancel");
}

/// Frees what the engine holds within [`RELEASE_CALL`], and logs a call past it. The engine's client logs a release
/// that the engine refuses.
pub(super) async fn release(engine: &dyn StatementEngine, statement: Uuid, target: &Target) {
    if tokio::time::timeout(RELEASE_CALL, engine.release(target))
        .await
        .is_err()
    {
        let cause = of(statement, &late(RELEASE_CALL));
        tracing::warn!(cause = %cause, "a statement's engine did not free its session");
    }
}

fn late(limit: Duration) -> Cause {
    Cause::new("no answer within ").duration(limit)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What `log` writes to the program's log.
    fn logged(log: impl FnOnce()) -> String {
        let out = Buffer::default();
        let subscriber = tracing_subscriber::registry()
            .with(krishiv_platform_telemetry::JsonLines::new(out.clone()));
        tracing::subscriber::with_default(subscriber, log);
        let bytes = out.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn holds(line: &str, parts: &[&str]) {
        for part in parts {
            assert!(line.contains(part), "{part} in {line}");
        }
    }

    #[test]
    fn a_state_that_is_not_saved_is_logged_with_its_statement_and_a_saved_one_is_not() {
        let id = Uuid::from_u128(5);
        let line = logged(|| {
            unless_saved::<bool>(id, Err(StoreError::Database(sqlx::Error::PoolTimedOut)));
        });
        holds(
            &line,
            &[
                r#""level":"warn""#,
                "a statement's state was not saved",
                "statement 00000000-0000-0000-0000-000000000005: database: no connection in time",
            ],
        );
        assert_eq!(logged(|| unless_saved(id, Ok(false))), "");
    }

    #[test]
    fn no_progress_names_the_statement_the_member_and_the_cause() {
        let target = Target {
            member_id: Uuid::from_u128(7),
            address: "127.0.0.1:1".to_owned(),
            principal: Uuid::nil(),
            session_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            mode: krishiv_platform_engine_client::SessionMode::Read,
            engine_handle: None,
            act_as: None,
        };
        let cause =
            NoAnswer(Cause::new("gRPC status Internal, its message ").length_of("hunter2 !"));
        let line = logged(|| no_progress(Uuid::from_u128(5), &target, &cause));
        holds(
            &line,
            &[
                "statement 00000000-0000-0000-0000-000000000005: member 00000000-0000-0000-0000-000000000007: ",
                "gRPC status Internal, its message <text, 9 bytes>",
            ],
        );
    }
}
