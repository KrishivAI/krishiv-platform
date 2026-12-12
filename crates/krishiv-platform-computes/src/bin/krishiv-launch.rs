// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `krishiv-launch`: the launch step of `compute.local_users`. `platformd` execs it to run a `local` member as
//! the member's own operating-system user; see `krishiv_platform_computes::local::launch`.

fn main() {
    std::process::exit(krishiv_platform_computes::local::launch::main(
        // The arguments after the program name are data the parser checks; the program name (the first,
        // caller-chosen element) is skipped and decides nothing.
        // nosemgrep: rust.lang.security.args-os.args-os
        std::env::args_os().skip(1),
    ));
}
