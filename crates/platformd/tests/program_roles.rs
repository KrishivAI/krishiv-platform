// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Every program role a real route admits can get a certificate (KB1-d3): the install authority issues a program
//! leaf only for a role of `Program::bootstrap_roles`, so a route that names a role outside that list could be
//! called over the Unix socket and never over TCP. platformd is not a TCP caller of its own listener (its
//! `platform-mcp` calls arrive over the socket) and has no roles to bootstrap.

use krishiv_platform_api::internal::{CallerKind, Program};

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
