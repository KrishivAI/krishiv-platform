// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd upgrade-check`: what an admin has to look at around an upgrade. It prints the computes with limits that
//! 0.1 stored and that had no effect there (`computes.md` section 8.2, T8 K2.1): each waits until an admin confirms it.
//!
//! It only reads, over the database files `serve` uses, and answers the same before and after `platformd migrate`.
//! It is a command of its own because `migrate` connects as the migration owner, which row security keeps from every
//! compute: the list would always be empty there.

use krishiv_platform_computes::stored_limits::{Unconfirmed, unconfirmed};
use krishiv_platform_store::Store;

use crate::serve::ServeError;

/// The line when no limit waits.
pub const NOTHING: &str = "no stored compute limit waits for confirmation";

/// The list as text: [`NOTHING`], or one line a compute and what to do.
///
/// # Errors
/// [`ServeError::Store`] when the store refused the read.
pub async fn list(store: &Store) -> Result<String, ServeError> {
    Ok(report(&unconfirmed(store).await?))
}

/// The text of the list. A name is a person's text, so it is printed quoted and escaped: it cannot start a line of
/// its own or send the terminal a control sequence. So is a limit's field, which a row written past the API may hold;
/// JSON escapes a value's line breaks and ESC, not its other controls, so a value that is not a number is escaped too.
fn report(found: &[Unconfirmed]) -> String {
    if found.is_empty() {
        return format!("{NOTHING}\n");
    }
    let mut lines = vec![format!(
        "computes with stored limits that wait for confirmation: {}",
        found.len()
    )];
    lines.extend(found.iter().map(|c| {
        let limits: Vec<String> = c.limits.iter().map(|(f, v)| limit(f, v)).collect();
        format!(
            "workspace {} compute {} {:?}: {}",
            c.workspace_id,
            c.compute_id,
            c.name,
            limits.join(" ")
        )
    }));
    lines.push(
        "0.1 stored these limits and did not apply them. To confirm one, send a PATCH of the compute that names it in \
         `limits`, with the same value or a new one; `null` removes it."
            .to_owned(),
    );
    lines.join("\n") + "\n"
}

/// `field=value`, as they are only when neither can hold a control character.
fn limit(field: &str, value: &serde_json::Value) -> String {
    let plain = field
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if plain && value.is_number() {
        format!("{field}={value}")
    } else {
        format!("{field:?}={:?}", value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_on_its_line() {
        let text = report(&[Unconfirmed {
            workspace_id: uuid::Uuid::nil(),
            compute_id: uuid::Uuid::nil(),
            name: "a\n\u{1b}[2Jb".to_owned(),
            limits: vec![
                ("concurrency".to_owned(), 4.into()),
                ("time_limit_seconds".to_owned(), 60.into()),
                ("x\n".to_owned(), "\u{9b}2J".into()),
            ],
        }]);
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(!text.contains(['\u{1b}', '\u{9b}']), "{text:?}");
        assert!(text.contains(r#" "x\n"="\"\u{9b}2J\"""#), "{text}");
        assert!(
            text.contains(r#""a\n\u{1b}[2Jb": concurrency=4 time_limit_seconds=60"#),
            "{text}"
        );
    }
}
