// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which values of a cost tag count under their own name in a month (`cost_tag_values`).
//!
//! A client chooses its tags' values freely, and every value makes rows in the sums of usage. So a key has at most
//! [`MAX_CLIENT_VALUES`] values a month that a client brought; what comes after them counts as [`OTHER`]. A value that
//! is set on a compute or a job is always admitted and takes none of those places: otherwise a client could push
//! everyone's real values out.
//!
//! **An admitted value stays admitted**, so an hour that is split again gets the same rows. A client's value that is set
//! on an object later keeps its place among the counted ones: if the place became free, a value that was [`OTHER`]
//! early in the month would count under its name later in it.
//!
//! **[`admissions`] tells when to look again:** it is raised by each value that is admitted for an object, the only way
//! in which a value that was [`OTHER`] gets a name.
//!
//! **Locks.** An admission holds an advisory lock on the (workspace, month, key) until its transaction ends, so that two
//! replicas never both take the last place. [`admit`] takes them in key order; a transaction that admits in two
//! months goes by month first.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::cost_tags::Tags;
use crate::{StoreError, TenantTx};

/// The most values of one key that clients bring in a month.
pub const MAX_CLIENT_VALUES: i64 = 1_000;
/// The value that stands for all that were not admitted. No tag has it: a value is never empty.
pub const OTHER: &str = "";

/// The workspace and month of an admission.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// The organization.
    pub org: Uuid,
    /// The workspace, whose transaction the caller has.
    pub workspace: Uuid,
    /// Any time in the UTC month, in microseconds since the epoch.
    pub at: i64,
}

/// A key and one of its values.
pub type Pair = (String, String);

/// The month of `$3`.
macro_rules! month {
    () => {
        "date_trunc('month', (timestamptz 'epoch' + $3 * interval '1 microsecond') AT TIME ZONE 'UTC')::date"
    };
}

const COUNTS: &str = concat!(
    "SELECT key, count(*) FILTER (WHERE source <> 'client'), count(*) FILTER (WHERE counted) FROM cost_tag_values \
     WHERE org_id = $1 AND workspace_id = $2 AND month = ",
    month!(),
    " AND key = ANY ($4) GROUP BY key"
);
const KNOWN: &str = concat!(
    "SELECT v.key, v.value, v.source <> 'client' \
     FROM unnest($4::text[], $5::text[]) AS a (key, value) JOIN cost_tag_values v USING (key, value) \
     WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.month = ",
    month!()
);
const LOCK: &str = concat!(
    "SELECT pg_advisory_xact_lock(hashtextextended(concat_ws(':', 'cost_tag_values', $1::uuid, $2::uuid, ",
    month!(),
    ", $4::text), 0))"
);
const ADMIT_OBJECT: &str = concat!(
    "INSERT INTO cost_tag_values AS v (org_id, workspace_id, month, key, value, source, counted) \
     VALUES ($1, $2, ",
    month!(),
    ", $4, $5, 'object', false) \
     ON CONFLICT (org_id, workspace_id, month, key, value) DO UPDATE SET source = 'object' WHERE v.source = 'client'"
);
/// `$5` the values in byte order as far as there are places, `$6` the number of places.
const ADMIT_CLIENT: &str = concat!(
    "INSERT INTO cost_tag_values (org_id, workspace_id, month, key, value, source, counted) \
     SELECT $1, $2, ",
    month!(),
    ", $4, a.value, 'client', true FROM unnest($5::text[]) AS a (value) \
     WHERE NOT EXISTS (SELECT FROM cost_tag_values v WHERE v.org_id = $1 AND v.workspace_id = $2 AND v.month = ",
    month!(),
    " AND v.key = $4 AND v.value = a.value) \
     ORDER BY a.value COLLATE \"C\" \
     LIMIT greatest(0, $6 - (SELECT count(*) FROM cost_tag_values v WHERE v.org_id = $1 AND v.workspace_id = $2 \
                               AND v.month = ",
    month!(),
    " AND v.key = $4 AND v.counted))"
);

/// How many values of each of `keys` are admitted for an object or a budget in the month. Read it **before** [`admit`]:
/// an admission in between is then seen by whoever compares the number later.
///
/// # Errors
/// The database's.
pub async fn admissions(
    tx: &mut TenantTx,
    place: Place,
    keys: &BTreeSet<String>,
) -> Result<BTreeMap<String, i64>, StoreError> {
    let counts = counts(tx, place, keys).await?;
    Ok(keys
        .iter()
        .map(|key| (key.clone(), counts.get(key).map_or(0, |c| c.0)))
        .collect())
}

/// The values of each key that are an object's or a budget's, and those that a client brought.
async fn counts(
    tx: &mut TenantTx,
    place: Place,
    keys: &BTreeSet<String>,
) -> Result<BTreeMap<String, (i64, i64)>, StoreError> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(COUNTS)
        .bind(place.org)
        .bind(place.workspace)
        .bind(place.at)
        .bind(keys)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.into_iter().map(|(k, o, c)| (k, (o, c))).collect())
}

/// Admits the tags of an object and, as far as there are places, the values that clients brought. Answers those of
/// `client` that count under their own name; the others count as [`OTHER`]. Of several new values the first in byte
/// order get the places that are left.
///
/// # Errors
/// The database's.
pub async fn admit(
    tx: &mut TenantTx,
    place: Place,
    object: &Tags,
    client: &BTreeSet<Pair>,
) -> Result<BTreeSet<Pair>, StoreError> {
    let of_object = object.iter().map(|(k, v)| (k.clone(), v.clone()));
    let asked: BTreeSet<Pair> = client.iter().cloned().chain(of_object).collect();
    let before = known(tx, place, &asked).await?;
    let mut missing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for pair in client.iter().filter(|p| !before.contains_key(*p)) {
        if object.get(&pair.0) != Some(&pair.1) {
            missing.entry(&pair.0).or_default().push(&pair.1);
        }
    }
    // The number of counted values only grows: a key that is full needs no lock to say so.
    let keys = missing.keys().map(|k| (*k).to_owned()).collect();
    for (key, (_, counted)) in counts(tx, place, &keys).await? {
        if counted >= MAX_CLIENT_VALUES {
            missing.remove(key.as_str());
        }
    }
    let mut objects: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, value) in object {
        if before.get(&(key.clone(), value.clone())) != Some(&true) {
            objects.insert(key, value);
        }
    }
    let keys: BTreeSet<&str> = objects.keys().chain(missing.keys()).copied().collect();
    for key in &keys {
        sqlx::query(LOCK)
            .bind(place.org)
            .bind(place.workspace)
            .bind(place.at)
            .bind(key)
            .execute(&mut **tx)
            .await?;
        if let Some(value) = objects.get(key) {
            sqlx::query(ADMIT_OBJECT)
                .bind(place.org)
                .bind(place.workspace)
                .bind(place.at)
                .bind(key)
                .bind(value)
                .execute(&mut **tx)
                .await?;
        }
        if let Some(values) = missing.get(key) {
            sqlx::query(ADMIT_CLIENT)
                .bind(place.org)
                .bind(place.workspace)
                .bind(place.at)
                .bind(key)
                .bind(values)
                .bind(MAX_CLIENT_VALUES)
                .execute(&mut **tx)
                .await?;
        }
    }
    let after = if keys.is_empty() {
        before
    } else {
        known(tx, place, client).await?
    };
    Ok(client
        .iter()
        .filter(|pair| after.contains_key(*pair))
        .cloned()
        .collect())
}

/// Any time in each month that a value may still count in: the current one and those with an hour that is not final.
const OPEN_MONTHS: &str = "SELECT (extract(epoch FROM m.month AT TIME ZONE 'UTC') * 1000000)::bigint \
     FROM (SELECT date_trunc('month', now() AT TIME ZONE 'UTC') AS month \
           UNION SELECT date_trunc('month', h.hour_start AT TIME ZONE 'UTC') FROM usage_hour_state h \
                 WHERE h.org_id = $1 AND h.workspace_id = $2 AND h.state = 'provisional') m \
     ORDER BY 1";

/// Admits the tags that are set on a compute or a job, in the current month and in every month with an hour that will
/// be split again.
///
/// # Errors
/// The database's.
pub async fn admit_object(
    tx: &mut TenantTx,
    org: Uuid,
    workspace: Uuid,
    tags: &Tags,
) -> Result<(), StoreError> {
    if tags.is_empty() {
        return Ok(());
    }
    let months: Vec<i64> = sqlx::query_scalar(OPEN_MONTHS)
        .bind(org)
        .bind(workspace)
        .fetch_all(&mut **tx)
        .await?;
    for at in months {
        let place = Place { org, workspace, at };
        admit(tx, place, tags, &BTreeSet::new()).await?;
    }
    Ok(())
}

/// Those of `pairs` that are admitted, and whether for an object or a budget.
async fn known(
    tx: &mut TenantTx,
    place: Place,
    pairs: &BTreeSet<Pair>,
) -> Result<BTreeMap<Pair, bool>, StoreError> {
    if pairs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (keys, values): (Vec<&str>, Vec<&str>) =
        pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).unzip();
    let rows: Vec<(String, String, bool)> = sqlx::query_as(KNOWN)
        .bind(place.org)
        .bind(place.workspace)
        .bind(place.at)
        .bind(keys)
        .bind(values)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.into_iter().map(|(k, v, o)| ((k, v), o)).collect())
}
