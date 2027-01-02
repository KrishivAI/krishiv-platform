// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The access module's routes on the public listener, with the kinds of object their grants and tags resolve.

use std::sync::Arc;

use krishiv_platform_access::access_request_routes::mount_access_requests;
use krishiv_platform_access::capabilities::{Capabilities, mount_capabilities};
use krishiv_platform_access::certification_routes::{CertificationRoutes, mount_certifications};
use krishiv_platform_access::decision::Kind;
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::org_grant_routes::{OrgGrantRoutes, mount_org_grants};
use krishiv_platform_access::policy_block_routes::{PolicyBlockRoutes, mount_policy_blocks};
use krishiv_platform_access::policy_routes::{TagPolicyRoutes, mount_tag_policies};
use krishiv_platform_access::role_routes::{RoleRoutes, mount_roles};
use krishiv_platform_access::shared::mount_shared;
use krishiv_platform_access::tag_assignment_routes::{TagAssignmentRoutes, mount_tag_assignments};
use krishiv_platform_access::tag_routes::{TagObject, TagRoutes, mount_tags};
use krishiv_platform_api::ApiRouter;
use krishiv_platform_api::access::AccessCheck;
use krishiv_platform_store::Store;

use crate::capability_lists::{ADMIN, CREATES, PAGES};
use crate::catalog_objects::with_catalog_objects;
use crate::compute_grants::ComputeObject;
use crate::connection_access::with_connections;
use crate::job_grants::JobObject;
use crate::mounts;
use crate::serve::ServeError;
use crate::storage_access::with_storage;

/// Mounts the access module's routes: grants, roles, governed tags and the caller's capabilities by `access`.
pub(crate) fn access_routes(
    router: ApiRouter<mounts::PublicState>,
    store: &Store,
    access: Arc<dyn AccessCheck>,
) -> Result<ApiRouter<mounts::PublicState>, ServeError> {
    // Grants, `access:explain`, shared-with, role bindings and organization grants (ID1-6, ID1-7). `GrantRoutes::new`
    // resolves the `workspace` kind only: governed tags (ID2-3a), jobs, computes, the catalog's securables,
    // connections, storage credentials and external locations are added here, and grants on any other kind answer `404`.
    let grants = with_storage(with_connections(with_catalog_objects(
        GrantRoutes::new(store.clone())
            .with(Kind::Tag, Arc::new(TagObject))
            .with(Kind::Job, Arc::new(JobObject))
            .with(Kind::Compute, Arc::new(ComputeObject)),
    )));
    let router = mount_shared(
        mount_explain(mount_grants(router, &grants)?, &grants)?,
        &grants,
    )?;
    let router = mount_access_requests(router, &grants)?;
    let router = mount_roles(router, &RoleRoutes::new(store.clone()))?;
    let router = mount_tags(router, &TagRoutes::new(store.clone()))?;
    // Tag assignments resolve their objects with the grants' resolvers.
    let assignments = TagAssignmentRoutes::new(TagRoutes::new(store.clone()), grants.clone());
    let router = mount_tag_assignments(router, &assignments)?;
    // Which views a policy would block, and the release of a block.
    let router = mount_policy_blocks(router, &PolicyBlockRoutes::new(assignments))?;
    let router = mount_tag_policies(router, &TagPolicyRoutes::new(TagRoutes::new(store.clone())))?;
    let router = mount_certifications(
        router,
        &CertificationRoutes::new(TagRoutes::new(store.clone()), grants.clone()),
    )?;
    let router = mount_capabilities(
        router,
        &Capabilities::new(access, PAGES, CREATES).also_needs(ADMIN),
    )?;
    let router = mount_org_grants(router, &OrgGrantRoutes::new(store.clone()))?;
    Ok(router)
}
