// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The registry of audit actions (AU-R6; AU-T4b): the registered actions, each with the operations that make it,
//! whether it is an audited read, and the fields its `changes` may hold. Not yet every action a record can name: the
//! routes' actions are registered as their `changes` fields are listed, and until the writer refuses an unregistered
//! name, `GET /api/v1/audit/actions` says it lists the registered ones.
//!
//! An action is `<resource>.<verb>`: the resource singular, the verb the imperative of the operation, never a past
//! tense and never an outcome (a record's `outcome` carries it). A custom API action `POST .../{id}:{verb}` is
//! `<resource>.<verb>`.
//!
//! The registry is a public surface (`GET /api/v1/audit/actions`): actions are only added. A route that makes a
//! record adds its action here, in order of the name, in the PR that adds the route.

/// The longest action name the record tables take.
pub const AUDIT_ACTION_MAX: usize = 127;

/// One field of an action's `changes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditField {
    /// The field's name, as the API names it.
    pub name: &'static str,
    /// Whether it is a secret: the record says it changed, never from what to what.
    pub secret: bool,
}

/// One action of the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditAction {
    /// The name a record holds, `<resource>.<verb>`.
    pub action: &'static str,
    /// The ids of the API operations that make it.
    pub operations: &'static [&'static str],
    /// Whether it is an audited read (section 5.1 rule 2).
    pub audited_read: bool,
    /// The fields its `changes` may hold, and no others.
    pub changes: &'static [AuditField],
}

impl AuditAction {
    /// The resource: the name up to its last `.`.
    #[must_use]
    pub fn resource(&self) -> &'static str {
        self.action
            .rsplit_once('.')
            .map_or(self.action, |(resource, _)| resource)
    }

    /// The verb: the name after its last `.`.
    #[must_use]
    pub fn verb(&self) -> &'static str {
        self.action.rsplit_once('.').map_or("", |(_, verb)| verb)
    }
}

/// The change an operation's cancel makes.
const OPERATION_STATE: &[AuditField] = &[AuditField {
    name: "state",
    secret: false,
}];

/// The registry, in order of [`AuditAction::action`].
pub static AUDIT_ACTIONS: &[AuditAction] = &[
    AuditAction {
        action: "git.abort_merge",
        operations: &["abort_git_merge"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.checkout",
        operations: &["checkout_git_branch"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.clone",
        operations: &["create_git_copy"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.commit",
        operations: &["commit_git_copy"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.delete",
        operations: &["delete_git_copy"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.discard",
        operations: &["discard_git_changes"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.pull",
        operations: &["pull_git_copy"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.push",
        operations: &["push_git_copy"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "git.resolve",
        operations: &["resolve_git_conflict"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "kernel.stop",
        operations: &["stop_kernel", "delete_notebook_session"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "notebook_session.create",
        operations: &["create_notebook_session"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "notebook_session.delete",
        operations: &["delete_notebook_session"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "notebook_session.expire",
        operations: &["create_notebook_session"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "notebook_session.switch_compute",
        operations: &["switch_notebook_compute"],
        audited_read: false,
        changes: &[],
    },
    AuditAction {
        action: "operation.cancel",
        operations: &["cancel_operation"],
        audited_read: false,
        changes: OPERATION_STATE,
    },
    AuditAction {
        action: "org_operation.cancel",
        operations: &["cancel_org_operation"],
        audited_read: false,
        changes: OPERATION_STATE,
    },
    AuditAction {
        action: "project_deployment.download",
        operations: &["get_project_deployment_bundle"],
        audited_read: true,
        changes: &[],
    },
];

/// The registry's entry for `action`, if it has one.
#[must_use]
pub fn audit_action(action: &str) -> Option<&'static AuditAction> {
    AUDIT_ACTIONS
        .binary_search_by(|entry| entry.action.cmp(action))
        .ok()
        .and_then(|at| AUDIT_ACTIONS.get(at))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// A lower case word of letters, digits and `_`, as the record tables' check has it.
    fn is_word(word: &str) -> bool {
        word.starts_with(|c: char| c.is_ascii_lowercase())
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    #[test]
    fn names_are_in_order_unique_and_take_the_tables_form() {
        for pair in AUDIT_ACTIONS.windows(2) {
            assert!(
                pair[0].action < pair[1].action,
                "{} comes before {}",
                pair[1].action,
                pair[0].action
            );
        }
        for entry in AUDIT_ACTIONS {
            assert!(entry.action.len() <= AUDIT_ACTION_MAX, "{}", entry.action);
            let words: Vec<&str> = entry.action.split('.').collect();
            assert!(
                words.len() == 2 && words.iter().all(|w| is_word(w)),
                "{}: `<resource>.<verb>`",
                entry.action
            );
            assert_eq!(
                format!("{}.{}", entry.resource(), entry.verb()),
                entry.action
            );
        }
    }

    #[test]
    fn operations_and_fields_are_named_once_an_entry() {
        for entry in AUDIT_ACTIONS {
            let operations: BTreeSet<_> = entry.operations.iter().collect();
            assert_eq!(operations.len(), entry.operations.len(), "{}", entry.action);
            assert!(
                entry.operations.iter().all(|o| is_word(o)),
                "{}",
                entry.action
            );
            let fields: BTreeSet<_> = entry.changes.iter().map(|f| f.name).collect();
            assert_eq!(fields.len(), entry.changes.len(), "{}", entry.action);
            assert!(
                entry.changes.iter().all(|f| is_word(f.name)),
                "{}",
                entry.action
            );
            assert!(
                !entry.audited_read || entry.changes.is_empty(),
                "{}: a read changes nothing",
                entry.action
            );
        }
    }

    #[test]
    fn an_action_is_found_by_its_whole_name() {
        for entry in AUDIT_ACTIONS {
            assert_eq!(audit_action(entry.action), Some(entry));
        }
        for unknown in ["", "operation", "operation.", "operation.cancelled"] {
            assert_eq!(audit_action(unknown), None, "{unknown}");
        }
    }
}
