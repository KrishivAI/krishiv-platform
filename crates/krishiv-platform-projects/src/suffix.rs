// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! A person's suffix: what the names of their objects end in on a target with a row for each person. It is made at
//! the first request, is the same in every project of the workspace and never changes, so nobody can take another's.

use std::collections::BTreeSet;

use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// The longest suffix, as the table checks it.
const LENGTH: usize = 16;

/// The suffix of `principal` in the workspace of `tx`, made if there is none. `None` if it can have none: it is not
/// there, or it is an agent or a team, which may not have a row of a target.
///
/// # Errors
/// The database refused.
pub async fn suffix(
    tx: &mut TenantTx,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Option<String>, StoreError> {
    let named: Option<String> = sqlx::query_scalar(
        "SELECT coalesce(email, name) FROM principals \
         WHERE org_id = $1 AND id = $2 AND kind IN ('person', 'service')",
    )
    .bind(org)
    .bind(principal)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(named) = named else {
        return Ok(None);
    };
    let base = base(&named);
    // Each turn after the first means that another request made a suffix meanwhile, so it ends.
    loop {
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT person_id, suffix FROM project_suffixes")
                .fetch_all(&mut **tx)
                .await?;
        if let Some((_, own)) = rows.iter().find(|(person, _)| *person == principal) {
            return Ok(Some(own.clone()));
        }
        let taken = rows.into_iter().map(|(_, suffix)| suffix).collect();
        let free = first_free(&base, &taken);
        let made = sqlx::query(
            "INSERT INTO project_suffixes (org_id, workspace_id, person_id, suffix) VALUES ($1, $2, $3, $4) \
             ON CONFLICT DO NOTHING",
        )
        .bind(org)
        .bind(workspace)
        .bind(principal)
        .bind(&free)
        .execute(&mut **tx)
        .await?;
        if made.rows_affected() > 0 {
            return Ok(Some(free));
        }
    }
}

/// What `named`, an e-mail address or a service principal's name, gives before anything is taken: the part before
/// `@` and before any `+`, in lower case, of `a-z` and `0-9` only. `u` stands in front if a letter does not.
fn base(named: &str) -> String {
    let local = named.split(['@', '+']).next().unwrap_or_default();
    let mut base: String = local
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();
    if !base.starts_with(|c: char| c.is_ascii_lowercase()) {
        base.insert(0, 'u');
    }
    base.truncate(LENGTH);
    base
}

/// `base`, or `base` with the first number from 2 that makes it free. The number counts within [`LENGTH`].
fn first_free(base: &str, taken: &BTreeSet<String>) -> String {
    let mut candidate = base.to_owned();
    let mut number = 2_u64;
    while taken.contains(&candidate) {
        let digits = number.to_string();
        candidate = base
            .chars()
            .take(LENGTH - digits.len().min(LENGTH - 1))
            .collect();
        candidate.push_str(&digits);
        number += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_is_the_local_part_in_letters_and_digits() {
        for (named, expected) in [
            ("First.Last+x@example.com", "firstlast"),
            ("123@example.com", "u123"),
            ("ж.-_@example.com", "u"),
            ("+x@example.com", "u"),
            ("averyveryverylongname@example.com", "averyveryverylon"),
            ("1234567890123456@example.com", "u123456789012345"),
            ("nightly deploy", "nightlydeploy"),
        ] {
            assert_eq!(base(named), expected, "{named}");
        }
    }

    #[test]
    fn a_taken_one_gets_the_next_number_within_the_length() {
        let mut taken = BTreeSet::new();
        for expected in ["firstlast", "firstlast2", "firstlast3"] {
            assert_eq!(first_free("firstlast", &taken), expected);
            taken.insert(expected.to_owned());
        }
        let long = "averyveryverylon";
        taken.insert(long.to_owned());
        for n in 2..10 {
            taken.insert(format!("averyveryverylo{n}"));
        }
        assert_eq!(first_free(long, &taken), "averyveryveryl10");
    }
}
