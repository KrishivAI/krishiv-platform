// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What `GET …/me/capabilities` asks about: each console page with the route it stands on, and each kind that can be
//! created directly in a workspace with its create route. The page is open, and the kind creatable, when that route admits the
//! caller. The pages of the workspace's Admin area are its admins' only: [`ADMIN`] says so for those whose own route admits
//! every member.

use krishiv_platform_access::capabilities::{AlsoNeeds, Create, Page};
use krishiv_platform_api::{Audit, Credential, Method, RouteEntry};

/// The console's workspace pages in menu order, the only list of them on the server.
///
/// A page with `None` is closed by phase. It opens when its routes are mounted **and** its console page is written:
/// the change that brings the second of the two names the page's list route here, and the test below fails until it
/// does. The comment at each closed page says what it waits for.
pub(crate) const PAGES: &[Page] = &[
    ("home", Some(&krishiv_platform_api::home::GET_HOME)),
    (
        "catalog",
        Some(&krishiv_platform_catalog::api::routes::CATALOGS),
    ),
    ("sql", Some(&krishiv_platform_computes::statement_api::RUN)),
    // The page lists volumes through the catalog's routes. The Files list route is one volume's, so it admits nobody
    // when asked without a volume.
    (
        "files",
        Some(&krishiv_platform_catalog::api::routes::CATALOGS),
    ),
    (
        "dashboards",
        Some(&krishiv_platform_dashboards::routes::dashboards::LIST),
    ),
    (
        "alerts",
        Some(&krishiv_platform_dashboards::alert_api::LIST_ALERTS),
    ),
    // `serve` mounts the job routes and the page is written, but the pinned engine (`engine-version.toml`) cannot run
    // a job's SQL task. CN-E1, which moves the pin, opens this entry and adds `job` to `CREATES`.
    ("jobs", None),
    // The routes and the pages are there, but the pinned engine cannot check or deploy a pipeline. The change that moves
    // the pin opens this entry and adds `pipeline` to `CREATES`.
    ("pipelines", None),
    (
        "computes",
        Some(&krishiv_platform_computes::compute_api::LIST),
    ),
    (
        "queries",
        Some(&krishiv_platform_records::queries::LIST_QUERIES),
    ),
    (
        "monitoring",
        Some(&krishiv_platform_api::health::GET_HEALTH),
    ),
    ("access", Some(&krishiv_platform_access::roles::BINDINGS)),
    (
        "approvals",
        Some(&krishiv_platform_catalog::proposals::routes::LIST_PROPOSALS),
    ),
    (
        "audit",
        Some(&krishiv_platform_records::audit::SEARCH_AUDIT),
    ),
    ("usage", Some(&krishiv_platform_api::usage::GET_USAGE)),
    (
        "settings",
        Some(&krishiv_platform_identity::tenancy::SETTING_PUT),
    ),
];

/// The Admin area's pages whose own route also answers a member (with the figures or records it may see): the page opens
/// to those who manage the workspace, by a route only they pass. It is a read, so a read token of an admin opens them too.
/// Approvals is not one of them: whoever manages an object answers its requests there.
pub(crate) const ADMIN: &[AlsoNeeds] = &[
    ("audit", &krishiv_platform_access::roles::BINDINGS),
    ("usage", &krishiv_platform_access::roles::BINDINGS),
];

/// What a branch of the whole workspace needs. `POST .../branches` admits every member, because a branch of one table
/// needs only `READ` on it; its handler asks this right for the others. Never mounted: only the report asks it.
static WORKSPACE_BRANCH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/branches",
    Credential::Needs {
        verb: "create",
        resource_kind: "branch",
    },
    Audit::Action("branch.create"),
);

/// The kinds created directly in a workspace.
pub(crate) const CREATES: &[Create] = &[
    ("compute", &krishiv_platform_computes::compute_api::CREATE),
    (
        "dashboard",
        &krishiv_platform_dashboards::routes::dashboards::CREATE,
    ),
    (
        "saved_query",
        &krishiv_platform_dashboards::routes::saved_queries::CREATE,
    ),
    ("branch", &WORKSPACE_BRANCH),
    (
        "alert",
        &krishiv_platform_dashboards::alert_api::CREATE_ALERT,
    ),
    // Edit and delete of a budget stand on the same right, so the console's Budgets page reads all three from this.
    ("budget", &krishiv_platform_cost::budgets::CREATE),
    // `POST /catalogs` admits every member and its handler decides `CREATE CATALOG`; the install of the sample catalog
    // asks for that same right at the gate, so it is the one that can answer here.
    (
        "catalog",
        &krishiv_platform_catalog::samples::route::SAMPLES_INSTALL,
    ),
];

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{ADMIN, PAGES};

    /// What the routes of a page closed by phase begin with, below `/api/v1/w/{ws}`.
    const CLOSED_ROUTES: &[(&str, &str)] = &[("jobs", "/jobs"), ("pipelines", "/pipelines")];

    /// Whether `path` is `/api/v1/w/{ws}` + `under`, or lies below it.
    fn is_under(path: &str, under: &str) -> bool {
        path.strip_prefix("/api/v1/w/{ws}")
            .and_then(|rest| rest.strip_prefix(under))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', ':']))
    }

    /// A name in [`ADMIN`] that is no page would leave the page it meant open to every member.
    #[test]
    fn an_admin_page_is_a_page() {
        for (page, _) in ADMIN {
            assert!(
                PAGES
                    .iter()
                    .any(|(id, route)| id == page && route.is_some()),
                "{page}"
            );
        }
    }

    #[test]
    fn a_route_is_matched_by_whole_segments() {
        assert!(is_under("/api/v1/w/{ws}/jobs", "/jobs"));
        assert!(is_under("/api/v1/w/{ws}/jobs/{job}:cancel", "/jobs"));
        assert!(!is_under("/api/v1/w/{ws}/jobs-archive", "/jobs"));
        assert!(!is_under("/api/v1/org/audit", "/audit"));
    }

    /// A page whose routes are served and whose console page exists is no longer closed by phase.
    #[test]
    fn no_finished_page_stays_closed_by_phase() {
        let console = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui/apps/console/src/routes/(app)/w/[ws]");
        assert!(
            console.join("computes/+page.svelte").is_file(),
            "{console:?}"
        );
        let served = crate::served_entries();
        // The check reads something: an open page's route is found the same way.
        assert!(served.iter().any(|e| is_under(e.path, "/computes")));

        let closed: Vec<&str> = PAGES
            .iter()
            .filter(|(_, route)| route.is_none())
            .map(|(page, _)| *page)
            .collect();
        let listed: Vec<&str> = CLOSED_ROUTES.iter().map(|(page, _)| *page).collect();
        assert_eq!(
            closed, listed,
            "CLOSED_ROUTES names the pages closed by phase"
        );

        for (page, under) in CLOSED_ROUTES {
            let mounted = served.iter().any(|e| is_under(e.path, under));
            let written = console.join(page).join("+page.svelte").is_file();
            // Jobs and pipelines have both and wait for the engine pin (CN-E1), which removes these exceptions.
            assert!(
                matches!(*page, "jobs" | "pipelines") || !(mounted && written),
                "the routes and the console page of `{page}` are both there: name its list route in PAGES"
            );
        }
    }
}
