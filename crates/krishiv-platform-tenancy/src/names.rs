// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A workspace's name (`tenancy.md` section 3): the rules of every resource name
//! ([`krishiv_platform_types::names::resource_name_key`]), and the names the catalog reserves, because a workspace's
//! default catalog takes its name (rule 6). Checked on create, rename and a restore with a `name`, before any row is
//! written. What the store says about a name (another workspace's, or one held for a renamed workspace) is the
//! handlers' part.

use krishiv_platform_api::catalog_names::CatalogNames;
use krishiv_platform_types::ApiError;
use krishiv_platform_types::names::{ResourceNameError, resource_name_key};

/// Checks `name` for a workspace and answers its `name_key`.
///
/// # Errors
/// `400 invalid_request` with the field `name` for a name that breaks rule 1 or 2; with the class
/// `KRISHIV_NAME_RESERVED` for a reserved one.
pub fn workspace_name_key(name: &str, catalog: &dyn CatalogNames) -> Result<String, ApiError> {
    resource_name_key(name)
        .and_then(|key| {
            if catalog.reserved(&key) {
                Err(ResourceNameError::Reserved)
            } else {
                Ok(key)
            }
        })
        .map_err(|e| e.into_api_error("workspace", "name", name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_api::catalog_names::{NamedFuture, WorkspaceMade, WorkspaceNamed};
    use krishiv_platform_types::SupportId;
    use krishiv_platform_types::names::NAME_RESERVED;

    /// A catalog that reserves one name.
    struct Catalog;

    impl CatalogNames for Catalog {
        fn reserved(&self, name_key: &str) -> bool {
            name_key == "workspace"
        }

        fn named<'a>(
            &'a self,
            _conn: &'a mut sqlx::PgConnection,
            _named: WorkspaceNamed<'a>,
        ) -> NamedFuture<'a> {
            Box::pin(async { Ok(()) })
        }

        fn made<'a>(
            &'a self,
            _conn: &'a mut sqlx::PgConnection,
            _made: WorkspaceMade<'a>,
        ) -> NamedFuture<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    fn refusal(name: &str) -> Option<serde_json::Value> {
        let error = workspace_name_key(name, &Catalog).err()?;
        serde_json::to_value(error.into_envelope(SupportId::from_bytes([1; 16]).ok()?)).ok()
    }

    #[test]
    fn a_name_answers_its_key() {
        assert_eq!(
            workspace_name_key("Sales-EU", &Catalog).ok().as_deref(),
            Some("sales-eu")
        );
    }

    #[test]
    fn a_malformed_name_is_refused_without_a_class() {
        for bad in ["", "2a", "a b", "ws_0123456789abcdefghjkmnpqrs"] {
            let refusal = refusal(bad).unwrap_or_default();
            assert_eq!(refusal["error"]["code"], "invalid_request", "{bad}");
            assert!(refusal["error"]["class"].is_null(), "{bad}");
        }
    }

    #[test]
    fn the_shared_list_and_the_catalogs_are_reserved_in_any_case() {
        for name in ["System", "default", "Workspace"] {
            let refusal = refusal(name).unwrap_or_default();
            assert_eq!(refusal["error"]["class"], NAME_RESERVED, "{name}");
        }
        assert!(refusal("workspaces").is_none());
    }
}
