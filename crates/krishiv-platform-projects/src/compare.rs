// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a plan changes: what was last applied, what is there now and what the project declares, compared. Pure; the
//! caller has read every object, and has checked every declared resource, its kind included.
//!
//! The identity that jobs run as is not a field here. A plan lists its changes on their own.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The managed fields of an object, in the one form that its kind gives both a declared and a stored object.
pub type Fields = BTreeMap<String, Value>;

/// The version of an object that is not there, so that one which appears between plan and deploy is a conflict.
pub const ABSENT: &str = "absent";

/// The order in which a deployment makes and changes objects. It deletes in reverse, last.
const ORDER: [&str; 5] = ["secret", "schema", "table", "compute", "job"];

/// The kinds that hold something a deployment cannot make again. A rollback keeps them.
const KEPT_BY_ROLLBACK: [&str; 3] = ["secret", "schema", "table"];

/// A resource of the project.
#[derive(Debug, Clone, PartialEq)]
pub struct Declared {
    /// Its address, which names its kind too: no two kinds share one.
    pub address: String,
    /// Its kind.
    pub kind: String,
    /// Its managed fields.
    pub fields: Fields,
}

/// An object as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct Current {
    /// Its managed version: it moves when a managed field does.
    pub version: String,
    /// Its managed fields.
    pub fields: Fields,
}

/// An object that the target manages.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    /// Its address.
    pub address: String,
    /// Its kind.
    pub kind: String,
    /// Its id.
    pub id: Uuid,
    /// Whether the last deployment declared it. Otherwise a rollback left it, and every field can be edited.
    pub declared: bool,
    /// The managed fields as last applied.
    pub applied: Fields,
    /// The object, found by its id; `None` if someone dropped it.
    pub now: Option<Current>,
}

/// What a deployment does to an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Makes it.
    Create,
    /// Changes the fields that differ.
    Update,
    /// Removes it, or only lets go of it if it is gone already.
    Delete,
}

/// One change of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// The object's address.
    pub address: String,
    /// Its kind.
    pub kind: String,
    /// What happens to it.
    pub action: Action,
    /// The object. `None` for a create: its id is chosen later, before the first try.
    pub object_id: Option<Uuid>,
    /// The managed version that this plan saw, or [`ABSENT`].
    pub seen: String,
    /// For an update, the fields that change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// A difference that no deployment made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    /// The object's address.
    pub address: String,
    /// The field; `None` if the object is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Whether the deployment leaves it as it is.
    #[serde(default)]
    pub kept: bool,
}

/// An object that the plan does not change. A deployment compares its version again and records who deployed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Same {
    /// Its address.
    pub address: String,
    /// Its kind.
    pub kind: String,
    /// Its id.
    pub id: Uuid,
    /// The managed version that this plan saw.
    pub seen: String,
}

/// What a plan does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compared {
    /// The changes, in the order in which a deployment makes them.
    pub changes: Vec<Change>,
    /// What changed since the last deployment, by address and field.
    pub drift: Vec<Drift>,
    /// The declared objects that do not change, by address.
    pub same: Vec<Same>,
    /// What this rollback leaves although its version does not declare it, by address.
    pub kept: Vec<String>,
    /// What an earlier rollback left and the project declares again, by address. Each is in `changes` or `same` too.
    pub taken_again: Vec<String>,
    /// The declared addresses whose name an object has that this target does not manage. A plan with one is refused:
    /// nothing is adopted.
    pub occupied: Vec<String>,
}

/// Compares the project with what is there.
///
/// `declared` holds each address once. `occupied` has the addresses whose name belongs to an object that this target
/// does not manage, also where the managed one is gone or has another name now. `rollback` says that `declared` is an
/// earlier deployment's: then nothing that holds data is deleted.
#[must_use]
pub fn compare(
    declared: &[Declared],
    held: &[Held],
    occupied: &BTreeSet<String>,
    rollback: bool,
) -> Compared {
    let mut out = Compared::default();
    let by_address: BTreeMap<&str, &Held> = held.iter().map(|h| (h.address.as_str(), h)).collect();
    let wanted: BTreeSet<&str> = declared.iter().map(|d| d.address.as_str()).collect();

    for d in declared {
        if occupied.contains(&d.address) {
            out.occupied.push(d.address.clone());
        } else {
            out.declared(d, by_address.get(d.address.as_str()).copied());
        }
    }
    for h in held {
        // What a rollback left stays until someone drops it by hand.
        if h.declared && !wanted.contains(h.address.as_str()) {
            out.undeclared(h, rollback);
        }
    }

    out.changes.sort_by(turns);
    out.drift
        .sort_by(|a, b| (&a.address, &a.field).cmp(&(&b.address, &b.field)));
    out.same.sort_by(|a, b| a.address.cmp(&b.address));
    out.kept.sort();
    out.taken_again.sort();
    out.occupied.sort();
    out
}

/// Which of two changes is made first.
fn turns(a: &Change, b: &Change) -> Ordering {
    let kind = |c: &Change| {
        let place = ORDER.iter().position(|k| *k == c.kind);
        place.unwrap_or(ORDER.len())
    };
    let forward = (kind(a), &a.address).cmp(&(kind(b), &b.address));
    match (a.action == Action::Delete, b.action == Action::Delete) {
        (false, false) => forward,
        (true, true) => forward.reverse(),
        (a_deletes, b_deletes) => a_deletes.cmp(&b_deletes),
    }
}

/// The fields in which `a` and `b` differ. One that only one of them has differs.
fn differing<'a>(a: &'a Fields, b: &'a Fields) -> BTreeSet<&'a str> {
    a.keys()
        .chain(b.keys())
        .filter(|name| a.get(*name) != b.get(*name))
        .map(String::as_str)
        .collect()
}

impl Compared {
    /// Whether a deployment would record nothing about the objects. The caller adds what else it records: another
    /// deployer, other files, a last deployment that did not end well.
    #[must_use]
    pub fn unchanged(&self) -> bool {
        self.changes.is_empty()
            && self.drift.is_empty()
            && self.kept.is_empty()
            && self.taken_again.is_empty()
    }

    fn declared(&mut self, d: &Declared, held: Option<&Held>) {
        if let Some(h) = held
            && !h.declared
        {
            self.taken_again.push(d.address.clone());
        }
        let Some((h, now)) = held.and_then(|h| Some((h, h.now.as_ref()?))) else {
            if held.is_some() {
                self.gone(&d.address);
            }
            self.changes.push(Change {
                address: d.address.clone(),
                kind: d.kind.clone(),
                action: Action::Create,
                object_id: None,
                seen: ABSENT.to_owned(),
                fields: Vec::new(),
            });
            return;
        };
        let fields = differing(&d.fields, &now.fields);
        // What a rollback left is taken as it is: its edits were allowed, so they are no drift.
        if h.declared {
            self.drifted(h, now, |field| !fields.contains(field));
        }
        if fields.is_empty() {
            self.same.push(Same {
                address: d.address.clone(),
                kind: d.kind.clone(),
                id: h.id,
                seen: now.version.clone(),
            });
        } else {
            self.changes.push(Change {
                address: d.address.clone(),
                kind: d.kind.clone(),
                action: Action::Update,
                object_id: Some(h.id),
                seen: now.version.clone(),
                fields: fields.into_iter().map(str::to_owned).collect(),
            });
        }
    }

    fn undeclared(&mut self, h: &Held, rollback: bool) {
        let seen = if let Some(now) = &h.now {
            let keep = rollback && KEPT_BY_ROLLBACK.contains(&h.kind.as_str());
            self.drifted(h, now, |_| keep);
            if keep {
                self.kept.push(h.address.clone());
                return;
            }
            now.version.clone()
        } else {
            self.gone(&h.address);
            ABSENT.to_owned()
        };
        self.changes.push(Change {
            address: h.address.clone(),
            kind: h.kind.clone(),
            action: Action::Delete,
            object_id: Some(h.id),
            seen,
            fields: Vec::new(),
        });
    }

    fn gone(&mut self, address: &str) {
        self.drift.push(Drift {
            address: address.to_owned(),
            field: None,
            kept: false,
        });
    }

    fn drifted(&mut self, h: &Held, now: &Current, kept: impl Fn(&str) -> bool) {
        for field in differing(&h.applied, &now.fields) {
            self.drift.push(Drift {
                address: h.address.clone(),
                field: Some(field.to_owned()),
                kept: kept(field),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, i64)]) -> Fields {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Value::from(*value)))
            .collect()
    }

    fn kind(address: &str) -> String {
        address.split('.').next().unwrap_or_default().to_owned()
    }

    fn want(address: &str, pairs: &[(&str, i64)]) -> Declared {
        Declared {
            address: address.to_owned(),
            kind: kind(address),
            fields: fields(pairs),
        }
    }

    /// A managed object that was applied as `applied` and is `now`, at the version `v`.
    fn have(address: &str, applied: &[(&str, i64)], now: Option<&[(&str, i64)]>) -> Held {
        Held {
            address: address.to_owned(),
            kind: kind(address),
            id: Uuid::from_u128(7),
            declared: true,
            applied: fields(applied),
            now: now.map(|pairs| Current {
                version: "v".to_owned(),
                fields: fields(pairs),
            }),
        }
    }

    /// The same, after a rollback left it.
    fn left(held: Held) -> Held {
        Held {
            declared: false,
            ..held
        }
    }

    fn plan(declared: &[Declared], held: &[Held]) -> Compared {
        compare(declared, held, &BTreeSet::new(), false)
    }

    fn back(declared: &[Declared], held: &[Held]) -> Compared {
        compare(declared, held, &BTreeSet::new(), true)
    }

    fn actions(plan: &Compared) -> Vec<(Action, &str)> {
        plan.changes
            .iter()
            .map(|c| (c.action, c.address.as_str()))
            .collect()
    }

    fn drift(address: &str, field: Option<&str>, kept: bool) -> Drift {
        Drift {
            address: address.to_owned(),
            field: field.map(str::to_owned),
            kept,
        }
    }

    #[test]
    fn an_object_deployed_unchanged_plans_as_no_change() {
        let p = plan(
            &[want("job.a", &[("x", 1)])],
            &[have("job.a", &[("x", 1)], Some(&[("x", 1)]))],
        );
        assert!(p.unchanged(), "{p:?}");
        assert_eq!(p.same.len(), 1);
        assert_eq!(p.same[0].seen, "v");
    }

    #[test]
    fn a_new_resource_is_created_and_saw_nothing_there() {
        let p = plan(&[want("job.a", &[("x", 1)])], &[]);
        assert_eq!(actions(&p), [(Action::Create, "job.a")]);
        assert_eq!(p.changes[0].object_id, None);
        assert_eq!(p.changes[0].seen, ABSENT);
        assert!(p.drift.is_empty());
    }

    #[test]
    fn an_update_names_each_field_that_differs_also_one_added_or_removed() {
        let before = [("gone", 1), ("moved", 1), ("still", 1)];
        let p = plan(
            &[want("job.a", &[("moved", 2), ("new", 1), ("still", 1)])],
            &[have("job.a", &before, Some(&before))],
        );
        assert_eq!(actions(&p), [(Action::Update, "job.a")]);
        assert_eq!(p.changes[0].fields, ["gone", "moved", "new"]);
        assert_eq!(p.changes[0].object_id, Some(Uuid::from_u128(7)));
        assert_eq!(p.changes[0].seen, "v");
        assert!(p.drift.is_empty());
    }

    #[test]
    fn an_edit_by_hand_is_drift_and_is_put_back() {
        let p = plan(
            &[want("job.a", &[("x", 1)])],
            &[have("job.a", &[("x", 1)], Some(&[("x", 5)]))],
        );
        assert_eq!(p.drift, [drift("job.a", Some("x"), false)]);
        assert_eq!(p.changes[0].fields, ["x"]);
    }

    #[test]
    fn an_edit_that_the_project_now_declares_is_drift_that_stays() {
        let p = plan(
            &[want("job.a", &[("x", 5)])],
            &[have("job.a", &[("x", 1)], Some(&[("x", 5)]))],
        );
        assert_eq!(p.drift, [drift("job.a", Some("x"), true)]);
        assert!(p.changes.is_empty());
        // A deployment records what is applied now.
        assert!(!p.unchanged());
    }

    #[test]
    fn a_managed_object_that_someone_dropped_is_made_again() {
        let p = plan(
            &[want("table.t", &[("x", 1)])],
            &[have("table.t", &[("x", 1)], None)],
        );
        assert_eq!(p.drift, [drift("table.t", None, false)]);
        assert_eq!(actions(&p), [(Action::Create, "table.t")]);
        assert_eq!(p.changes[0].object_id, None);
        assert_eq!(p.changes[0].seen, ABSENT);
    }

    #[test]
    fn what_the_project_no_longer_declares_is_deleted_and_its_drift_shown() {
        let held = [
            have("job.a", &[("x", 1)], Some(&[("x", 2)])),
            have("job.b", &[], None),
        ];
        let p = plan(&[], &held);
        assert_eq!(
            actions(&p),
            [(Action::Delete, "job.b"), (Action::Delete, "job.a")]
        );
        assert_eq!(p.changes[0].seen, ABSENT);
        assert_eq!(p.changes[1].seen, "v");
        assert_eq!(
            p.drift,
            [
                drift("job.a", Some("x"), false),
                drift("job.b", None, false)
            ]
        );
    }

    #[test]
    fn a_rollback_keeps_what_holds_data_and_deletes_jobs_and_computes() {
        let held: Vec<Held> = ["compute.c", "job.j", "schema.s", "secret.k", "table.t"]
            .iter()
            .map(|a| have(a, &[], Some(&[])))
            .collect();
        let p = back(&[], &held);
        assert_eq!(p.kept, ["schema.s", "secret.k", "table.t"]);
        assert_eq!(
            actions(&p),
            [(Action::Delete, "job.j"), (Action::Delete, "compute.c")]
        );
        let p = plan(&[], &held);
        assert!(p.kept.is_empty());
        assert_eq!(p.changes.len(), 5);
    }

    #[test]
    fn a_rollback_that_only_keeps_something_is_a_change() {
        let p = back(&[], &[have("table.t", &[], Some(&[]))]);
        assert!(p.changes.is_empty());
        assert!(!p.unchanged());
    }

    #[test]
    fn a_rollback_does_not_keep_a_table_that_is_gone() {
        let p = back(&[], &[have("table.t", &[], None)]);
        assert!(p.kept.is_empty());
        assert_eq!(actions(&p), [(Action::Delete, "table.t")]);
    }

    #[test]
    fn what_a_rollback_left_is_not_deleted_later_and_its_edits_are_no_drift() {
        let held = [left(have("table.t", &[("x", 1)], Some(&[("x", 2)])))];
        assert!(plan(&[], &held).unchanged());
        assert!(back(&[], &held).unchanged());
    }

    #[test]
    fn what_a_rollback_left_is_taken_as_it_is_when_declared_again() {
        let held = [left(have("table.t", &[("x", 1)], Some(&[("x", 2)])))];
        let p = plan(&[want("table.t", &[("x", 2)])], &held);
        assert_eq!(p.taken_again, ["table.t"]);
        assert!(p.drift.is_empty() && p.changes.is_empty());
        assert!(!p.unchanged());

        let p = plan(&[want("table.t", &[("x", 1)])], &held);
        assert_eq!(actions(&p), [(Action::Update, "table.t")]);
        assert!(p.drift.is_empty());
    }

    #[test]
    fn a_name_that_another_object_has_is_refused_and_not_adopted() {
        let occupied: BTreeSet<String> = ["job.a", "job.b"].map(String::from).into();
        // Someone dropped `job.b` and made a new one under its name.
        let p = compare(
            &[want("job.a", &[]), want("job.b", &[]), want("job.c", &[])],
            &[have("job.b", &[], None)],
            &occupied,
            false,
        );
        assert_eq!(p.occupied, ["job.a", "job.b"]);
        assert_eq!(actions(&p), [(Action::Create, "job.c")]);
    }

    #[test]
    fn objects_are_made_in_order_and_deleted_last_in_reverse() {
        let declared: Vec<Declared> = ["job.n", "compute.n", "table.n", "schema.n", "secret.n"]
            .iter()
            .map(|a| want(a, &[]))
            .collect();
        let held: Vec<Held> = ["secret.o", "table.o", "job.o", "job.p"]
            .iter()
            .map(|a| have(a, &[], Some(&[])))
            .collect();
        let p = plan(&declared, &held);
        let order: Vec<&str> = p.changes.iter().map(|c| c.address.as_str()).collect();
        assert_eq!(
            order,
            [
                "secret.n",
                "schema.n",
                "table.n",
                "compute.n",
                "job.n",
                "job.p",
                "job.o",
                "table.o",
                "secret.o"
            ]
        );
    }

    #[test]
    fn a_stored_plan_reads_back() -> Result<(), serde_json::Error> {
        let p = plan(
            &[want("job.a", &[("x", 1)])],
            &[have("job.a", &[("x", 1)], Some(&[("x", 5)]))],
        );
        let text = serde_json::to_string(&(&p.changes, &p.drift))?;
        let read: (Vec<Change>, Vec<Drift>) = serde_json::from_str(&text)?;
        assert_eq!(read, (p.changes, p.drift));
        Ok(())
    }
}
