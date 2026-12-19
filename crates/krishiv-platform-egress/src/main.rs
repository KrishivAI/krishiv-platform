// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `krishiv-egress-proxy`: see [`krishiv_platform_egress::program`].

use std::process::ExitCode;

fn main() -> ExitCode {
    // The command line names one directory; no security decision reads it (argv[0] is skipped).
    // nosemgrep: rust.lang.security.args-os.args-os
    krishiv_platform_egress::program::main(std::env::args_os().skip(1))
}
