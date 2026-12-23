// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The API operations that take proposals, and what an approver must hold for each.
//!
//! Only the context items take proposals today. The rule of an operation is the credential of its route: an approver
//! must hold what the route asks of a caller, so accepting a proposal grants nothing that the person did not have.
//! The other operations come with the appliers (AM-T7b).

use krishiv_platform_agent::prepare::{OperationRule, Operations};

/// An operation that takes proposals, by its OpenAPI operation id.
const TAKING_PROPOSALS: &[(&str, OperationRule)] = &[
    ("update_context_item", WORKSPACE_MANAGE),
    ("delete_context_item", WORKSPACE_MANAGE),
];

/// The context routes ask for `manage` on the workspace, which the path parameter `ws` names.
const WORKSPACE_MANAGE: OperationRule = OperationRule {
    object_type: "workspace",
    verb: "manage",
    id_param: "ws",
};

/// The operations that take proposals today.
#[derive(Debug, Clone, Copy, Default)]
pub struct Registry;

impl Operations for Registry {
    fn rule(&self, operation: &str) -> Option<OperationRule> {
        TAKING_PROPOSALS
            .iter()
            .find(|(id, _)| *id == operation)
            .map(|(_, rule)| *rule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_updates_and_deletes_take_proposals() {
        assert!(Registry.rule("update_context_item").is_some());
        assert!(Registry.rule("delete_context_item").is_some());
    }

    #[test]
    fn nothing_else_does_yet() {
        assert!(Registry.rule("create_context_item").is_none());
        assert!(Registry.rule("delete_workspace").is_none());
    }
}
