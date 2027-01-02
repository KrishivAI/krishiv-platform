// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Every program role a real route admits can get a certificate (KB1-d3): the install authority issues a program
//! leaf only for a role of `Program::bootstrap_roles`, so a route that names a role outside that list could be
//! called over the Unix socket and never over TCP. platformd is not a TCP caller of its own listener (its
//! `platform-mcp` calls arrive over the socket) and has no roles to bootstrap.

use krishiv_platform_api::internal::{CallerKind, InternalCaller, Program, every_caller};
use uuid::Uuid;

#[test]
fn every_program_role_a_route_admits_can_be_bootstrapped() -> Result<(), String> {
    let table = platformd::route_table().map_err(|p| format!("{p:?}"))?;
    let mut seen = 0;
    for entry in table.entries() {
        for kind in entry.callers {
            let CallerKind::Program { program, role } = *kind else {
                continue;
            };
            if program == Program::Platformd {
                continue;
            }
            seen += 1;
            let roles = program.bootstrap_roles();
            match role {
                Some(role) => assert!(
                    roles.contains(&role),
                    "{} {} admits {program}/{role}, which no certificate can name",
                    entry.method.as_str(),
                    entry.path
                ),
                None => assert!(
                    !roles.is_empty(),
                    "{} {} admits any role of {program}, which has none to bootstrap",
                    entry.method.as_str(),
                    entry.path
                ),
            }
        }
    }
    assert!(seen > 0, "no route admits a program other than platformd");
    Ok(())
}

/// The relay is the part of the data plane that browsers talk to: its role reads the ticket keys, reads and saves a notebook
/// and starts its kernel for the person whose ticket it holds, and nothing else.
#[test]
fn the_relay_role_reaches_its_notebook_routes_only() -> Result<(), String> {
    let table = platformd::route_table().map_err(|p| format!("{p:?}"))?;
    let relay = every_caller(Uuid::nil(), Uuid::nil(), Uuid::nil(), Uuid::nil())
        .into_iter()
        .find(|c| {
            matches!(c, InternalCaller::Program(p) if p.program == Program::Dataplane && p.role == "relay")
        })
        .ok_or("no relay caller")?;
    let admitted: Vec<&str> = table
        .entries()
        .iter()
        .filter(|e| e.callers.iter().any(|kind| kind.admits(&relay)))
        .map(|e| e.path)
        .collect();
    assert_eq!(
        admitted,
        [
            "/internal/v1/notebook-ticket-keys",
            "/internal/v1/notebook-files:authorize",
            "/internal/v1/notebook-files:commit",
            "/internal/v1/kernels:start"
        ]
    );
    Ok(())
}

/// The role `external` holds connections open to customers' databases: it takes a connection's tasks, and nothing else.
/// No other caller takes one, for the answer holds a password.
#[test]
fn the_external_role_alone_takes_the_tasks_of_connections() -> Result<(), String> {
    let table = platformd::route_table().map_err(|p| format!("{p:?}"))?;
    let tasks = [
        "/internal/v1/external/tasks:claim",
        "/internal/v1/external/tasks/{op}:resolve",
        "/internal/v1/external/tasks/{op}:finish",
        "/internal/v1/external/tasks/{op}:listing",
    ];
    let mut seen = 0;
    for caller in every_caller(Uuid::nil(), Uuid::nil(), Uuid::nil(), Uuid::nil()) {
        let external = matches!(&caller, InternalCaller::Program(p) if p.program == Program::Dataplane && p.role == "external");
        seen += usize::from(external);
        let admitted = |path: &str| {
            let mut entries = table.entries().iter().filter(|e| e.path == path);
            entries.any(|e| e.callers.iter().any(|kind| kind.admits(&caller)))
        };
        for path in tasks {
            assert_eq!(admitted(path), external, "{path} for {caller:?}");
        }
        if external {
            let all = table.entries().iter();
            let all = all.filter(|e| e.callers.iter().any(|kind| kind.admits(&caller)));
            assert_eq!(all.map(|e| e.path).collect::<Vec<_>>(), tasks);
        }
    }
    assert_eq!(seen, 1);
    Ok(())
}

#[test]
fn platformd_bootstraps_no_role() {
    assert!(Program::Platformd.bootstrap_roles().is_empty());
    for program in Program::ALL {
        let roles = program.bootstrap_roles();
        if *program != Program::Platformd {
            assert!(roles.contains(&"default"), "{program} has no default role");
        }
    }
}
